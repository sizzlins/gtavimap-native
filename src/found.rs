//! Found-pin ledger owning `collected`, auto-sync provenance (`save_synced`,
//! `mod_synced`, `live_synced`), and double-click undo.

use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};

#[derive(Debug, Clone, Copy)]
enum Provenance {
    Save,
    Mod,
    Live,
}

#[derive(Debug, Clone)]
struct UndoState {
    key: String,
    found: bool,
    save_owned: bool,
    mod_owned: bool,
    live_owned: bool,
}

/// Owns found pins and whether each found pin came from save sync, the VISE
/// sync mod, or a live RAM proximity pickup (versus a manual click).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct FoundLedger {
    collected: HashSet<String>,
    #[serde(default, skip_serializing_if = "HashSet::is_empty")]
    save_synced: HashSet<String>,
    #[serde(default, skip_serializing_if = "HashSet::is_empty")]
    mod_synced: HashSet<String>,
    #[serde(default, skip_serializing_if = "HashSet::is_empty")]
    live_synced: HashSet<String>,
    #[serde(skip)]
    undo: Option<UndoState>,
}

impl FoundLedger {
    pub fn collected(&self) -> &HashSet<String> {
        &self.collected
    }

    pub fn save_synced(&self) -> &HashSet<String> {
        &self.save_synced
    }

    pub fn contains(&self, key: &str) -> bool {
        self.collected.contains(key)
    }

    fn is_auto_owned(&self, key: &str) -> bool {
        self.save_synced.contains(key)
            || self.mod_synced.contains(key)
            || self.live_synced.contains(key)
    }

    #[cfg(test)]
    pub fn is_save_owned(&self, key: &str) -> bool {
        self.save_synced.contains(key)
    }

    #[cfg(test)]
    pub fn is_mod_owned(&self, key: &str) -> bool {
        self.mod_synced.contains(key)
    }

    #[cfg(test)]
    pub fn is_live_owned(&self, key: &str) -> bool {
        self.live_synced.contains(key)
    }

    pub fn toggle_manual(&mut self, key: &str, record_undo: bool) {
        let prior_found = self.collected.contains(key);
        let prior_save = self.save_synced.remove(key);
        let prior_mod = self.mod_synced.remove(key);
        let prior_live = self.live_synced.remove(key);
        if !self.collected.remove(key) {
            self.collected.insert(key.to_string());
        }
        self.undo = record_undo.then(|| UndoState {
            key: key.to_string(),
            found: prior_found,
            save_owned: prior_save,
            mod_owned: prior_mod,
            live_owned: prior_live,
        });
    }

    pub fn undo(&mut self) -> bool {
        let Some(prior) = self.undo.take() else {
            return false;
        };
        self.collected.remove(&prior.key);
        self.save_synced.remove(&prior.key);
        self.mod_synced.remove(&prior.key);
        self.live_synced.remove(&prior.key);
        if prior.found {
            self.collected.insert(prior.key.clone());
        }
        if prior.save_owned {
            self.save_synced.insert(prior.key.clone());
        }
        if prior.mod_owned {
            self.mod_synced.insert(prior.key.clone());
        }
        if prior.live_owned {
            self.live_synced.insert(prior.key);
        }
        true
    }

    pub fn clear_undo(&mut self) {
        self.undo = None;
    }

    /// Reconcile save-owned pins against `matched`, returning `(added, removed)`.
    pub fn apply_save_snapshot(&mut self, matched: &HashSet<String>) -> (usize, usize) {
        self.reconcile_source(matched, Provenance::Save)
    }

    /// Reconcile VISE-mod-owned pins against `matched`, returning `(added, removed)`.
    pub fn apply_mod_snapshot(&mut self, matched: &HashSet<String>) -> (usize, usize) {
        self.reconcile_source(matched, Provenance::Mod)
    }

    fn reconcile_source(&mut self, matched: &HashSet<String>, src: Provenance) -> (usize, usize) {
        let mut added = 0usize;
        let mut auto = HashSet::new();
        for key in matched {
            if !self.collected.contains(key) {
                self.collected.insert(key.clone());
                added += 1;
                auto.insert(key.clone());
            } else if self.is_auto_owned(key) {
                auto.insert(key.clone());
            }
        }
        let prev = match src {
            Provenance::Save => std::mem::replace(&mut self.save_synced, auto),
            Provenance::Mod => std::mem::replace(&mut self.mod_synced, auto),
            Provenance::Live => std::mem::replace(&mut self.live_synced, auto),
        };
        let mut removed = 0usize;
        for key in prev.difference(matched) {
            if !self.is_auto_owned(key) && self.collected.remove(key) {
                removed += 1;
            }
        }
        (added, removed)
    }

    /// Mark an exact RAM collectible hash match as save-owned without adopting manual pins.
    pub fn mark_save_synced(&mut self, key: &str) -> bool {
        self.mark_auto(key, Provenance::Save)
    }

    /// Mark a live proximity pickup (not in SaveBridge) without adopting manual pins.
    pub fn mark_live_synced(&mut self, key: &str) -> bool {
        self.mark_auto(key, Provenance::Live)
    }

    fn mark_auto(&mut self, key: &str, src: Provenance) -> bool {
        let newly_added = !self.collected.contains(key);
        if newly_added {
            self.collected.insert(key.to_string());
        } else if !self.is_auto_owned(key) {
            return false;
        }
        match src {
            Provenance::Save => &mut self.save_synced,
            Provenance::Mod => &mut self.mod_synced,
            Provenance::Live => &mut self.live_synced,
        }
        .insert(key.to_string());
        newly_added
    }

    /// Drop live proximity-only pins on a save rollback / new playthrough.
    pub fn clear_live_synced(&mut self) -> usize {
        self.reconcile_source(&HashSet::new(), Provenance::Live).1
    }

    /// Drop VISE-mod-owned pins on an offline playthrough rollback.
    pub fn clear_mod_synced(&mut self) -> usize {
        self.reconcile_source(&HashSet::new(), Provenance::Mod).1
    }

    #[cfg(test)]
    pub fn mark_found(&mut self, key: &str) -> bool {
        self.collected.insert(key.to_string())
    }

    pub fn migrate_aliases(&mut self, aliases: &HashMap<String, String>) -> bool {
        let mut changed = false;
        for (old, new) in aliases {
            if old == new {
                continue;
            }
            let old_found = self.collected.remove(old);
            let old_save = self.save_synced.remove(old);
            let old_mod = self.mod_synced.remove(old);
            let old_live = self.live_synced.remove(old);
            if !old_found && !old_save && !old_mod && !old_live {
                continue;
            }
            if self.undo.as_ref().is_some_and(|u| u.key == *old) {
                self.undo = None;
            }
            let new_was_found = self.collected.contains(new);
            let new_was_manual = new_was_found && !self.is_auto_owned(new);
            let old_was_manual = old_found && !(old_save || old_mod || old_live);
            if old_found {
                self.collected.insert(new.clone());
                if old_was_manual || new_was_manual {
                    self.save_synced.remove(new);
                    self.mod_synced.remove(new);
                    self.live_synced.remove(new);
                } else {
                    if old_save {
                        self.save_synced.insert(new.clone());
                    }
                    if old_mod {
                        self.mod_synced.insert(new.clone());
                    }
                    if old_live {
                        self.live_synced.insert(new.clone());
                    }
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
            mod_synced: HashSet::new(),
            live_synced: HashSet::new(),
            undo: None,
        }
    }

    fn set(keys: &[&str]) -> HashSet<String> {
        keys.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn manual_toggle_and_undo_restore_exact_state() {
        let mut ledger = ledger(&["saved", "app"], &["saved"]);
        ledger.mark_live_synced("prox");
        ledger.apply_mod_snapshot(&set(&["modpin"]));

        ledger.toggle_manual("saved", true);
        assert!(!ledger.contains("saved") && !ledger.is_save_owned("saved"));
        assert!(ledger.undo());
        assert!(ledger.contains("saved") && ledger.is_save_owned("saved"));

        ledger.toggle_manual("modpin", true);
        assert!(!ledger.contains("modpin") && !ledger.is_mod_owned("modpin"));
        assert!(ledger.undo());
        assert!(ledger.contains("modpin") && ledger.is_mod_owned("modpin"));

        ledger.toggle_manual("prox", true);
        assert!(!ledger.contains("prox") && !ledger.is_live_owned("prox"));
        assert!(ledger.undo());
        assert!(ledger.contains("prox") && ledger.is_live_owned("prox"));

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
    fn manual_mark_is_not_adopted_by_save_mod_or_live_and_survives_reset() {
        let mut ledger = ledger(&["other"], &["other"]);
        ledger.toggle_manual("manual", false);
        assert_eq!(ledger.apply_save_snapshot(&set(&["other", "manual"])), (0, 0));
        assert_eq!(ledger.apply_mod_snapshot(&set(&["manual"])), (0, 0));
        assert!(!ledger.mark_save_synced("manual"));
        assert!(!ledger.mark_live_synced("manual"));
        assert!(ledger.contains("manual") && !ledger.is_auto_owned("manual"));
        assert_eq!(ledger.apply_save_snapshot(&set(&[])), (0, 1));
        assert_eq!(ledger.apply_mod_snapshot(&set(&[])), (0, 0));
        assert_eq!(ledger.clear_live_synced(), 0);
        assert!(!ledger.contains("other"));
        assert!(ledger.contains("manual"));
    }

    #[test]
    fn live_ram_and_mod_marks_clear_on_new_playthrough_without_fighting_each_other() {
        let mut ledger = FoundLedger::default();
        // Live RAM pickup arrives before the game autosaves: becomes save-owned.
        assert!(ledger.mark_save_synced("card"));
        assert!(!ledger.mark_save_synced("card"));
        assert!(ledger.is_save_owned("card"));
        // Proximity pickup stays across same-playthrough save syncs.
        assert!(ledger.mark_live_synced("mag"));
        assert!(ledger.is_live_owned("mag"));
        // VISE mod marks robbery + shared stunt.
        assert_eq!(ledger.apply_mod_snapshot(&set(&["bank", "stunt"])), (2, 0));
        assert!(ledger.is_mod_owned("bank") && ledger.is_mod_owned("stunt"));

        // Same-playthrough save includes card and stunt (not bank or proximity mag).
        assert_eq!(ledger.apply_save_snapshot(&set(&["card", "stunt"])), (0, 0));
        assert_eq!(ledger.collected(), &set(&["card", "mag", "bank", "stunt"]));
        assert!(ledger.is_save_owned("stunt") && ledger.is_mod_owned("stunt"));

        // Playthrough 2 save is empty: card disappears, stunt waits for mod sweep, mag clears on rollback.
        assert_eq!(ledger.apply_save_snapshot(&set(&[])), (0, 1));
        assert!(!ledger.contains("card"));
        assert!(ledger.contains("stunt") && ledger.contains("bank") && ledger.contains("mag"));
        assert_eq!(ledger.clear_live_synced(), 1);
        assert!(!ledger.contains("mag"));

        // Playthrough 2 mod sweep is empty: bank and stunt both clear.
        assert_eq!(ledger.apply_mod_snapshot(&set(&[])), (0, 2));
        assert!(ledger.collected().is_empty());
    }

    #[test]
    fn alias_migration_moves_all_provenance_sets_together() {
        let mut ledger = ledger(&["old", "app-old"], &["old"]);
        ledger.apply_mod_snapshot(&set(&["mod-old"]));
        ledger.mark_live_synced("live-old");
        let aliases = HashMap::from([
            ("old".to_string(), "new".to_string()),
            ("app-old".to_string(), "app-new".to_string()),
            ("mod-old".to_string(), "mod-new".to_string()),
            ("live-old".to_string(), "live-new".to_string()),
        ]);
        assert!(ledger.migrate_aliases(&aliases));
        assert!(ledger.contains("new") && ledger.is_save_owned("new"));
        assert!(ledger.contains("mod-new") && ledger.is_mod_owned("mod-new"));
        assert!(ledger.contains("live-new") && ledger.is_live_owned("live-new"));
        assert!(ledger.contains("app-new") && !ledger.is_auto_owned("app-new"));

        assert_eq!(ledger.apply_save_snapshot(&set(&[])), (0, 1));
        assert_eq!(ledger.apply_mod_snapshot(&set(&[])), (0, 1));
        assert_eq!(ledger.clear_live_synced(), 1);
        assert_eq!(ledger.collected(), &set(&["app-new"]));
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
        ledger.apply_mod_snapshot(&set(&["c"]));
        ledger.mark_live_synced("d");
        ledger.toggle_manual("a", true);
        let json = serde_json::to_value(&ledger).unwrap();
        assert!(json.get("undo").is_none());
        let mut copied: FoundLedger = serde_json::from_value(json).unwrap();
        assert_eq!(copied.collected(), &set(&["b", "c", "d"]));
        assert_eq!(copied.save_synced(), &set(&["b"]));
        assert!(copied.is_mod_owned("c"));
        assert!(copied.is_live_owned("d"));
        assert!(!copied.undo());
    }
}
