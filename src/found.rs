use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FoundDelta {
    pub added: usize,
    pub removed: usize,
    pub changed: bool,
}

impl FoundDelta {
    pub fn is_empty(&self) -> bool {
        self.added == 0 && self.removed == 0 && !self.changed
    }
}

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

    pub fn toggle_manual(&mut self, key: &str, record_undo: bool) -> FoundDelta {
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
        FoundDelta {
            added: usize::from(!prior_found),
            removed: usize::from(prior_found),
            changed: true,
        }
    }

    pub fn undo(&mut self) -> Option<FoundDelta> {
        let prior = self.undo.take()?;
        let current_found = self.collected.contains(&prior.key);
        let current_save = self.save_synced.contains(&prior.key);
        self.collected.remove(&prior.key);
        self.save_synced.remove(&prior.key);
        if prior.found {
            self.collected.insert(prior.key.clone());
        }
        if prior.save_owned {
            self.save_synced.insert(prior.key.clone());
        }
        let changed = current_found != prior.found || current_save != prior.save_owned;
        Some(FoundDelta {
            added: usize::from(!current_found && prior.found),
            removed: usize::from(current_found && !prior.found),
            changed,
        })
    }

    pub fn clear_undo(&mut self) {
        self.undo = None;
    }

    pub fn apply_save_snapshot(&mut self, matched: &HashSet<String>) -> FoundDelta {
        let mut delta = FoundDelta::default();
        let mut auto = HashSet::new();
        for key in matched {
            if self.save_synced.contains(key) || !self.collected.contains(key) {
                if self.collected.insert(key.clone()) {
                    delta.added += 1;
                    delta.changed = true;
                }
                auto.insert(key.clone());
            }
        }
        let stale: Vec<String> = self.save_synced.difference(matched).cloned().collect();
        for key in stale {
            if self.collected.remove(&key) {
                delta.removed += 1;
                delta.changed = true;
            }
        }
        self.save_synced = auto;
        delta
    }

    pub fn add_mod_done<I>(&mut self, keys: I) -> FoundDelta
    where
        I: IntoIterator<Item = String>,
    {
        let mut delta = FoundDelta::default();
        for key in keys {
            if self.collected.insert(key.clone()) {
                delta.added += 1;
                delta.changed = true;
            }
        }
        delta
    }

    pub fn add_live_found(&mut self, key: &str) -> FoundDelta {
        if self.collected.insert(key.to_string()) {
            FoundDelta {
                added: 1,
                removed: 0,
                changed: true,
            }
        } else {
            FoundDelta::default()
        }
    }

    pub fn migrate_aliases(&mut self, aliases: &HashMap<String, String>) -> FoundDelta {
        let mut delta = FoundDelta::default();
        for (old, new) in aliases {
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
                if !new_was_found {
                    delta.added += 1;
                }
                delta.removed += 1;
            }
            if old_save && old_found && !new_was_found {
                self.save_synced.insert(new.clone());
            }
            delta.changed = true;
        }
        delta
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

        let d = ledger.toggle_manual("saved", true);
        assert_eq!(d.removed, 1);
        assert!(!ledger.contains("saved") && !ledger.is_save_owned("saved"));
        let d = ledger.undo().expect("undo saved pin");
        assert_eq!(d.added, 1);
        assert!(ledger.contains("saved") && ledger.is_save_owned("saved"));

        ledger.toggle_manual("app", true);
        assert!(!ledger.contains("app"));
        ledger.undo().expect("undo app pin");
        assert!(ledger.contains("app") && !ledger.is_save_owned("app"));

        ledger.toggle_manual("new", true);
        assert!(ledger.contains("new") && !ledger.is_save_owned("new"));
        ledger.undo().expect("undo new pin");
        assert!(!ledger.contains("new"));
        assert!(ledger.undo().is_none());
    }

    #[test]
    fn manual_toggle_without_undo_clears_pending_undo() {
        let mut ledger = ledger(&[], &[]);
        ledger.toggle_manual("a", true);
        ledger.toggle_manual("b", false);
        assert!(ledger.undo().is_none());
        assert_eq!(ledger.collected(), &set(&["a", "b"]));
        ledger.toggle_manual("a", true);
        ledger.clear_undo();
        assert!(ledger.undo().is_none());
    }

    #[test]
    fn manual_off_clears_save_ownership_and_later_sync_can_readd() {
        let mut ledger = ledger(&["pin"], &["pin"]);
        ledger.toggle_manual("pin", false);
        assert!(!ledger.contains("pin") && !ledger.is_save_owned("pin"));
        let d = ledger.apply_save_snapshot(&set(&["pin"]));
        assert_eq!(d.added, 1);
        assert!(ledger.contains("pin") && ledger.is_save_owned("pin"));
    }

    #[test]
    fn manual_mark_is_not_adopted_by_save_and_survives_save_removal() {
        let mut ledger = ledger(&["other"], &["other"]);
        ledger.toggle_manual("manual", false);
        let d = ledger.apply_save_snapshot(&set(&["other", "manual"]));
        assert_eq!(d.added, 0);
        assert!(ledger.contains("manual") && !ledger.is_save_owned("manual"));
        let d = ledger.apply_save_snapshot(&set(&[]));
        assert_eq!(d.removed, 1);
        assert!(!ledger.contains("other"));
        assert!(ledger.contains("manual") && !ledger.is_save_owned("manual"));
    }

    #[test]
    fn mod_and_live_marks_survive_save_removal() {
        let mut ledger = ledger(&["savepin"], &["savepin"]);
        assert_eq!(ledger.add_mod_done(set(&["mod", "mod"]).into_iter()).added, 1);
        assert_eq!(ledger.add_live_found("live").added, 1);
        assert_eq!(ledger.add_live_found("live").added, 0);
        let d = ledger.apply_save_snapshot(&set(&[]));
        assert_eq!(d.removed, 1);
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
        let d = ledger.migrate_aliases(&aliases);
        assert!(!d.is_empty());
        assert!(!ledger.contains("old") && !ledger.is_save_owned("old"));
        assert!(ledger.contains("new") && ledger.is_save_owned("new"));
        assert!(ledger.contains("app-new") && !ledger.is_save_owned("app-new"));

        let d = ledger.apply_save_snapshot(&set(&[]));
        assert_eq!(d.removed, 1);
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
        // "new" was already manually collected, so it must stay app-owned.
        assert!(ledger.contains("new") && !ledger.is_save_owned("new"));
        assert!(!ledger.contains("ghost-new") && !ledger.is_save_owned("ghost-new"));
        assert!(ledger.undo().is_none(), "stale undo for migrated key must be cleared");
        let d = ledger.apply_save_snapshot(&set(&[]));
        assert_eq!(d.removed, 0);
        assert!(ledger.contains("new"));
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
        assert!(copied.undo().is_none());
    }
}
