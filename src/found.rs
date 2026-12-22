//! Found-pin ledger owning `collected`, `save_synced` provenance, and double-click undo.

use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};

#[derive(Debug, Clone)]
struct UndoState {
    key: String,
    found: bool,
    save_owned: bool,
}

/// Owns found pins and whether each found pin came from the active save.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct FoundLedger {
    collected: HashSet<String>,
    #[serde(default, skip_serializing_if = "HashSet::is_empty")]
    save_synced: HashSet<String>,
    #[serde(skip)]
    undo: Option<UndoState>,
}

impl FoundLedger {
    pub fn collected(&self) -> &HashSet<String> {
        &self.collected
    }

    #[cfg(test)]
    pub fn save_synced(&self) -> &HashSet<String> {
        &self.save_synced
    }

    pub fn contains(&self, key: &str) -> bool {
        self.collected.contains(key)
    }

    #[cfg(test)]
    pub fn is_save_owned(&self, key: &str) -> bool {
        self.save_synced.contains(key)
    }

    pub fn toggle_manual(&mut self, key: &str, record_undo: bool) {
        let prior_found = self.collected.contains(key);
        let prior_save = self.save_synced.contains(key);
        self.save_synced.remove(key);
        if !self.collected.remove(key) {
            self.collected.insert(key.to_string());
        }
        self.undo = record_undo.then(|| UndoState {
            key: key.to_string(),
            found: prior_found,
            save_owned: prior_save,
        });
    }

    pub fn undo(&mut self) -> bool {
        let Some(prior) = self.undo.take() else {
            return false;
        };
        self.collected.remove(&prior.key);
        self.save_synced.remove(&prior.key);
        if prior.found {
            self.collected.insert(prior.key.clone());
        }
        if prior.save_owned {
            self.save_synced.insert(prior.key);
        }
        true
    }

    pub fn clear_undo(&mut self) {
        self.undo = None;
    }

    /// Reconcile save-owned pins against `matched`, returning `(added, removed)`.
    pub fn apply_save_snapshot(&mut self, matched: &HashSet<String>) -> (usize, usize) {
        let mut added = 0usize;
        let mut removed = 0usize;
        let mut auto = HashSet::new();
        for key in matched {
            if self.save_synced.contains(key) || !self.collected.contains(key) {
                if self.collected.insert(key.clone()) {
                    added += 1;
                }
                auto.insert(key.clone());
            }
        }
        let stale: Vec<String> = self.save_synced.difference(matched).cloned().collect();
        for key in stale {
            if self.collected.remove(&key) {
                removed += 1;
            }
        }
        self.save_synced = auto;
        (added, removed)
    }

    pub fn mark_found(&mut self, key: &str) -> bool {
        self.collected.insert(key.to_string())
    }

    pub fn extend_found<I: IntoIterator<Item = String>>(&mut self, keys: I) -> usize {
        let mut added = 0usize;
        for key in keys {
            if self.collected.insert(key) {
                added += 1;
            }
        }
        added
    }

    pub fn migrate_aliases(&mut self, aliases: &HashMap<String, String>) -> bool {
        let mut changed = false;
        for (old, new) in aliases {
            if old == new {
                continue;
            }
            let old_found = self.collected.remove(old);
            let old_save = self.save_synced.remove(old);
            if !old_found && !old_save {
                continue;
            }
            if self.undo.as_ref().is_some_and(|u| u.key == *old) {
                self.undo = None;
            }
            let new_was_found = self.collected.contains(new);
            if old_found {
                self.collected.insert(new.clone());
                if !old_save {
                    self.save_synced.remove(new);
                } else if !new_was_found {
                    self.save_synced.insert(new.clone());
                }
            }
            changed = true;
        }
        changed
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ledger(collected: &[&str], save_synced: &[&str]) -> FoundLedger {
        FoundLedger {
            collected: collected.iter().map(|s| s.to_string()).collect(),
            save_synced: save_synced.iter().map(|s| s.to_string()).collect(),
            undo: None,
        }
    }

    fn set(keys: &[&str]) -> HashSet<String> {
        keys.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn manual_toggle_and_undo_restore_exact_state() {
        let mut ledger = ledger(&["saved", "app"], &["saved"]);

        ledger.toggle_manual("saved", true);
        assert!(!ledger.contains("saved") && !ledger.is_save_owned("saved"));
        assert!(ledger.undo());
        assert!(ledger.contains("saved") && ledger.is_save_owned("saved"));

        ledger.toggle_manual("app", true);
        assert!(!ledger.contains("app"));
        assert!(ledger.undo());
        assert!(ledger.contains("app") && !ledger.is_save_owned("app"));

        ledger.toggle_manual("new", true);
        assert!(ledger.contains("new") && !ledger.is_save_owned("new"));
        assert!(ledger.undo());
        assert!(!ledger.contains("new"));
        assert!(!ledger.undo());
    }

    #[test]
    fn manual_toggle_without_undo_clears_pending_undo() {
        let mut ledger = ledger(&[], &[]);
        ledger.toggle_manual("a", true);
        ledger.toggle_manual("b", false);
        assert!(!ledger.undo());
        assert_eq!(ledger.collected(), &set(&["a", "b"]));
        ledger.toggle_manual("a", true);
        ledger.clear_undo();
        assert!(!ledger.undo());
    }

    #[test]
    fn manual_off_clears_save_ownership_and_later_sync_can_readd() {
        let mut ledger = ledger(&["pin"], &["pin"]);
        ledger.toggle_manual("pin", false);
        assert!(!ledger.contains("pin") && !ledger.is_save_owned("pin"));
        assert_eq!(ledger.apply_save_snapshot(&set(&["pin"])), (1, 0));
        assert!(ledger.contains("pin") && ledger.is_save_owned("pin"));
    }

    #[test]
    fn manual_mark_is_not_adopted_by_save_and_survives_save_removal() {
        let mut ledger = ledger(&["other"], &["other"]);
        ledger.toggle_manual("manual", false);
        assert_eq!(ledger.apply_save_snapshot(&set(&["other", "manual"])), (0, 0));
        assert!(ledger.contains("manual") && !ledger.is_save_owned("manual"));
        assert_eq!(ledger.apply_save_snapshot(&set(&[])), (0, 1));
        assert!(!ledger.contains("other"));
        assert!(ledger.contains("manual") && !ledger.is_save_owned("manual"));
    }

    #[test]
    fn mod_and_live_marks_survive_save_removal() {
        let mut ledger = ledger(&["savepin"], &["savepin"]);
        assert_eq!(ledger.extend_found(set(&["mod", "mod"])), 1);
        assert!(ledger.mark_found("live"));
        assert!(!ledger.mark_found("live"));
        assert_eq!(ledger.apply_save_snapshot(&set(&[])), (0, 1));
        assert!(!ledger.contains("savepin"));
        assert!(ledger.contains("mod") && !ledger.is_save_owned("mod"));
        assert!(ledger.contains("live") && !ledger.is_save_owned("live"));
    }

    #[test]
    fn alias_migration_moves_both_sets_together() {
        let mut ledger = ledger(&["old", "app-old"], &["old"]);
        let aliases = HashMap::from([
            ("old".to_string(), "new".to_string()),
            ("app-old".to_string(), "app-new".to_string()),
        ]);
        assert!(ledger.migrate_aliases(&aliases));
        assert!(!ledger.contains("old") && !ledger.is_save_owned("old"));
        assert!(ledger.contains("new") && ledger.is_save_owned("new"));
        assert!(ledger.contains("app-new") && !ledger.is_save_owned("app-new"));

        assert_eq!(ledger.apply_save_snapshot(&set(&[])), (0, 1));
        assert!(!ledger.contains("new"));
        assert!(ledger.contains("app-new"));
    }

    #[test]
    fn alias_migration_keeps_manual_provenance_skips_orphan_save_and_clears_stale_undo() {
        let mut ledger = ledger(&["old", "new"], &["old"]);
        ledger.toggle_manual("old", true);
        ledger.toggle_manual("old", true); // undo now points to "old"
        ledger.save_synced.insert("old".into());
        ledger.save_synced.insert("ghost-old".into()); // not in collected
        let aliases = HashMap::from([
            ("old".to_string(), "new".to_string()),
            ("ghost-old".to_string(), "ghost-new".to_string()),
        ]);
        ledger.migrate_aliases(&aliases);
        assert!(ledger.contains("new") && !ledger.is_save_owned("new"));
        assert!(!ledger.contains("ghost-new") && !ledger.is_save_owned("ghost-new"));
        assert!(!ledger.undo(), "stale undo for migrated key must be cleared");
        assert_eq!(ledger.apply_save_snapshot(&set(&[])), (0, 0));
        assert!(ledger.contains("new"));
    }

    #[test]
    fn alias_migration_preserves_manual_ownership_on_merge_and_ignores_self_alias() {
        // Manual old merging into save-owned new keeps manual ownership.
        let mut merged = ledger(&["old", "new"], &["new"]);
        let aliases = HashMap::from([("old".to_string(), "new".to_string())]);
        assert!(merged.migrate_aliases(&aliases));
        assert!(merged.contains("new") && !merged.is_save_owned("new"));
        assert_eq!(merged.apply_save_snapshot(&set(&[])), (0, 0));
        assert!(merged.contains("new"));

        // Many-to-one merge with one manual and one save-owned alias keeps manual ownership.
        let mut multi = ledger(&["m_old", "s_old"], &["s_old"]);
        let multi_aliases = HashMap::from([
            ("m_old".to_string(), "merged".to_string()),
            ("s_old".to_string(), "merged".to_string()),
        ]);
        assert!(multi.migrate_aliases(&multi_aliases));
        assert!(multi.contains("merged") && !multi.is_save_owned("merged"));
        assert_eq!(multi.apply_save_snapshot(&set(&[])), (0, 0));
        assert!(multi.contains("merged"));

        // Self-alias is a no-op.
        let self_alias = HashMap::from([("merged".to_string(), "merged".to_string())]);
        assert!(!multi.migrate_aliases(&self_alias));
    }

    #[test]
    fn serde_round_trip_keeps_sets_and_skips_undo() {
        let mut ledger = ledger(&["a", "b"], &["b"]);
        ledger.toggle_manual("a", true);
        let json = serde_json::to_value(&ledger).unwrap();
        assert!(json.get("undo").is_none());
        let mut copied: FoundLedger = serde_json::from_value(json).unwrap();
        assert_eq!(copied.collected(), &set(&["b"]));
        assert_eq!(copied.save_synced(), &set(&["b"]));
        assert!(!copied.undo());
    }
}
