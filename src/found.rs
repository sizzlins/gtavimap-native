use std::collections::{HashMap, HashSet};

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FoundDelta {
    pub added: usize,
    pub removed: usize,
    pub changed: Vec<String>,
}

impl FoundDelta {
    pub fn is_empty(&self) -> bool {
        self.added == 0 && self.removed == 0 && self.changed.is_empty()
    }
}

#[derive(Debug, Clone, Default)]
pub struct FoundSnapshot {
    pub collected: HashSet<String>,
    pub save_synced: HashSet<String>,
}

struct UndoState {
    key: String,
    found: bool,
    save_owned: bool,
}

/// Owns found pins and whether each found pin came from the active save.
pub struct FoundLedger {
    collected: HashSet<String>,
    save_synced: HashSet<String>,
    undo: Option<UndoState>,
}

impl FoundLedger {
    pub fn from_snapshot(snapshot: FoundSnapshot) -> Self {
        Self {
            collected: snapshot.collected,
            save_synced: snapshot.save_synced,
            undo: None,
        }
    }

    pub fn snapshot(&self) -> FoundSnapshot {
        FoundSnapshot {
            collected: self.collected.clone(),
            save_synced: self.save_synced.clone(),
        }
    }

    pub fn collected(&self) -> &HashSet<String> {
        &self.collected
    }

    pub fn save_synced(&self) -> &HashSet<String> {
        &self.save_synced
    }

    pub fn contains(&self, key: &str) -> bool {
        self.collected.contains(key)
    }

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
            changed: vec![key.to_string()],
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
            changed: if changed { vec![prior.key] } else { Vec::new() },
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
                    delta.changed.push(key.clone());
                }
                auto.insert(key.clone());
            }
        }
        let stale: Vec<String> = self.save_synced.difference(matched).cloned().collect();
        for key in stale {
            if self.collected.remove(&key) {
                delta.removed += 1;
                delta.changed.push(key);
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
                delta.changed.push(key);
            }
        }
        delta
    }

    pub fn add_live_found(&mut self, key: &str) -> FoundDelta {
        if self.collected.insert(key.to_string()) {
            FoundDelta {
                added: 1,
                removed: 0,
                changed: vec![key.to_string()],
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
            let new_was_found = self.collected.contains(new);
            if old_found || old_save {
                self.collected.insert(new.clone());
            }
            if old_save {
                self.save_synced.insert(new.clone());
            }
            if !new_was_found {
                delta.added += 1;
            }
            if old_found {
                delta.removed += 1;
            }
            delta.changed.push(old.clone());
            if !new_was_found || old_save {
                delta.changed.push(new.clone());
            }
        }
        delta
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn snapshot(collected: &[&str], save_synced: &[&str]) -> FoundSnapshot {
        FoundSnapshot {
            collected: collected.iter().map(|s| s.to_string()).collect(),
            save_synced: save_synced.iter().map(|s| s.to_string()).collect(),
        }
    }

    fn set(keys: &[&str]) -> HashSet<String> {
        keys.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn manual_toggle_and_undo_restore_exact_state() {
        let mut ledger = FoundLedger::from_snapshot(snapshot(&["saved", "app"], &["saved"]));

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
        let mut ledger = FoundLedger::from_snapshot(snapshot(&[], &[]));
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
        let mut ledger = FoundLedger::from_snapshot(snapshot(&["pin"], &["pin"]));
        ledger.toggle_manual("pin", false);
        assert!(!ledger.contains("pin") && !ledger.is_save_owned("pin"));
        let d = ledger.apply_save_snapshot(&set(&["pin"]));
        assert_eq!(d.added, 1);
        assert!(ledger.contains("pin") && ledger.is_save_owned("pin"));
    }

    #[test]
    fn manual_mark_is_not_adopted_by_save_and_survives_save_removal() {
        let mut ledger = FoundLedger::from_snapshot(snapshot(&["other"], &["other"]));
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
        let mut ledger = FoundLedger::from_snapshot(snapshot(&["savepin"], &["savepin"]));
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
        let mut ledger = FoundLedger::from_snapshot(snapshot(&["old", "app-old"], &["old"]));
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
    fn snapshot_round_trips_sets_without_undo() {
        let mut ledger = FoundLedger::from_snapshot(snapshot(&["a", "b"], &["b"]));
        ledger.toggle_manual("a", true);
        let copied = FoundLedger::from_snapshot(ledger.snapshot());
        assert_eq!(copied.collected(), &set(&["b"]));
        assert_eq!(copied.save_synced(), &set(&["b"]));
    }
}
