//! Folding one store's judgment into another's (DESIGN.md Plan W).
//!
//! Judgment is what no re-index can reproduce: ledger entries, feedback
//! verdicts and rebind records. Folding copies it from a source tree into a
//! target tree record by record. Where both hold a record, the newer revision
//! stands and a tie goes to the target, the same rule `conclusions import`
//! applies: a fold never replaces a newer copy, and never deletes.
//!
//! The functions here change JSON maps in memory. The caller reads the
//! subtrees, folds, and writes back the ones that changed.

use std::collections::HashMap;

use chrono::{DateTime, Utc};
use serde_json::{Map, Value};

use crate::conclusions_export::revised_at;
use crate::schema::{FeedbackEntry, LedgerEntry, Rebind};

/// One store's judgment subtrees, as JSON maps keyed the way the tree is.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct JudgmentTrees {
    /// `<symbol_id>/<entry_id>` → ledger entry.
    pub ledger: Map<String, Value>,
    /// `<entry_id>` → the symbol id the entry is filed under.
    pub ledger_idx: Map<String, Value>,
    /// `<symbol_id>/<entry_id>` → feedback entry.
    pub feedback: Map<String, Value>,
    /// `<from_symbol_id>` → rebind record.
    pub rebinds: Map<String, Value>,
}

/// What a fold changed.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, serde::Serialize)]
pub struct FoldCounts {
    pub ledger_added: usize,
    /// Replaced by a newer revision of the same entry.
    pub ledger_updated: usize,
    /// Of `ledger_updated`: the newer revision is filed under another symbol.
    pub ledger_moved: usize,
    pub feedback_added: usize,
    pub feedback_updated: usize,
    pub rebinds_added: usize,
    pub rebinds_updated: usize,
}

impl FoldCounts {
    pub fn changed(&self) -> bool {
        self.ledger_added
            + self.ledger_updated
            + self.feedback_added
            + self.feedback_updated
            + self.rebinds_added
            + self.rebinds_updated
            > 0
    }

    pub fn add(&mut self, other: &FoldCounts) {
        self.ledger_added += other.ledger_added;
        self.ledger_updated += other.ledger_updated;
        self.ledger_moved += other.ledger_moved;
        self.feedback_added += other.feedback_added;
        self.feedback_updated += other.feedback_updated;
        self.rebinds_added += other.rebinds_added;
        self.rebinds_updated += other.rebinds_updated;
    }
}

/// Which of the target's subtrees a fold changed, so the caller writes back
/// only those.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Touched {
    pub ledger: bool,
    pub ledger_idx: bool,
    pub feedback: bool,
    pub rebinds: bool,
}

/// Fold `source` into `target`. See the module docs for the rule.
pub fn fold(target: &mut JudgmentTrees, source: &JudgmentTrees) -> (FoldCounts, Touched) {
    let mut counts = FoldCounts::default();
    let mut touched = Touched::default();
    fold_ledger(target, &source.ledger, &mut counts, &mut touched);
    fold_feedback(
        &mut target.feedback,
        &source.feedback,
        &mut counts,
        &mut touched,
    );
    fold_rebinds(
        &mut target.rebinds,
        &source.rebinds,
        &mut counts,
        &mut touched,
    );
    (counts, touched)
}

/// Every parseable record of a two-level `<symbol>/<id>` map, with where it
/// is filed.
fn two_level<'a>(
    map: &'a Map<String, Value>,
) -> impl Iterator<Item = (&'a str, &'a str, &'a Value)> {
    map.iter()
        .filter_map(|(sid, per)| per.as_object().map(|per| (sid, per)))
        .flat_map(|(sid, per)| {
            per.iter()
                .map(move |(id, v)| (sid.as_str(), id.as_str(), v))
        })
}

fn insert_two_level(map: &mut Map<String, Value>, sid: &str, id: &str, value: Value) {
    let node = map
        .entry(sid.to_string())
        .or_insert_with(|| Value::Object(Map::new()));
    if !node.is_object() {
        *node = Value::Object(Map::new());
    }
    if let Value::Object(per) = node {
        per.insert(id.to_string(), value);
    }
}

fn remove_two_level(map: &mut Map<String, Value>, sid: &str, id: &str) {
    let now_empty = match map.get_mut(sid) {
        Some(Value::Object(per)) => {
            per.remove(id);
            per.is_empty()
        }
        _ => false,
    };
    if now_empty {
        map.remove(sid);
    }
}

fn fold_ledger(
    target: &mut JudgmentTrees,
    source: &Map<String, Value>,
    counts: &mut FoldCounts,
    touched: &mut Touched,
) {
    // Where the target files each entry, and how recent its copy is. An id
    // stored twice keeps the later revision, as `conclusions import` does.
    let mut held: HashMap<String, (String, DateTime<Utc>)> = HashMap::new();
    for (sid, id, v) in two_level(&target.ledger) {
        let Ok(entry) = serde_json::from_value::<LedgerEntry>(v.clone()) else {
            continue;
        };
        let at = revised_at(&entry);
        match held.get(id) {
            Some((_, kept)) if *kept >= at => {}
            _ => {
                held.insert(id.to_string(), (sid.to_string(), at));
            }
        }
    }

    for (sid, id, v) in two_level(source) {
        let Ok(entry) = serde_json::from_value::<LedgerEntry>(v.clone()) else {
            continue;
        };
        let at = revised_at(&entry);
        match held.get(id) {
            Some((_, kept)) if *kept >= at => continue,
            Some((old_sid, _)) => {
                let old_sid = old_sid.clone();
                if old_sid != sid {
                    remove_two_level(&mut target.ledger, &old_sid, id);
                    counts.ledger_moved += 1;
                }
                counts.ledger_updated += 1;
            }
            None => counts.ledger_added += 1,
        }
        insert_two_level(&mut target.ledger, sid, id, v.clone());
        held.insert(id.to_string(), (sid.to_string(), at));
        touched.ledger = true;
        if target.ledger_idx.get(id).and_then(Value::as_str) != Some(sid) {
            target
                .ledger_idx
                .insert(id.to_string(), Value::String(sid.to_string()));
            touched.ledger_idx = true;
        }
    }
}

/// When a feedback verdict was last changed: recorded, or withdrawn.
fn feedback_revised_at(entry: &FeedbackEntry) -> DateTime<Utc> {
    entry
        .withdrawn_at
        .map_or(entry.created_at, |w| w.max(entry.created_at))
}

fn fold_feedback(
    target: &mut Map<String, Value>,
    source: &Map<String, Value>,
    counts: &mut FoldCounts,
    touched: &mut Touched,
) {
    let parse = |v: &Value| serde_json::from_value::<FeedbackEntry>(v.clone()).ok();
    let mut changes = Vec::new();
    for (sid, id, v) in two_level(source) {
        let Some(incoming) = parse(v) else {
            continue;
        };
        let current = target.get(sid).and_then(|per| per.get(id)).and_then(parse);
        match current {
            Some(c) if feedback_revised_at(&c) >= feedback_revised_at(&incoming) => continue,
            Some(_) => counts.feedback_updated += 1,
            None => counts.feedback_added += 1,
        }
        changes.push((sid.to_string(), id.to_string(), v.clone()));
    }
    touched.feedback |= !changes.is_empty();
    for (sid, id, v) in changes {
        insert_two_level(target, &sid, &id, v);
    }
}

fn fold_rebinds(
    target: &mut Map<String, Value>,
    source: &Map<String, Value>,
    counts: &mut FoldCounts,
    touched: &mut Touched,
) {
    let at = |v: &Value| {
        serde_json::from_value::<Rebind>(v.clone())
            .ok()
            .map(|r| r.at)
    };
    for (from, v) in source {
        let Some(incoming) = at(v) else {
            continue;
        };
        match target.get(from).and_then(at) {
            Some(current) if current >= incoming => continue,
            Some(_) => counts.rebinds_updated += 1,
            None => counts.rebinds_added += 1,
        }
        target.insert(from.clone(), v.clone());
        touched.rebinds = true;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn entry(id: &str, sid: &str, at: &str, tags: &[&str]) -> Value {
        json!({
            "entry_id": id,
            "symbol_id": sid,
            "kind": "decision",
            "summary": format!("{id} at {at}"),
            "author": { "id": "alice", "kind": "human" },
            "created_at": at,
            "tags": tags,
        })
    }

    fn ledger(entries: &[(&str, &str, Value)]) -> Map<String, Value> {
        let mut map = Map::new();
        for (sid, id, v) in entries {
            insert_two_level(&mut map, sid, id, v.clone());
        }
        map
    }

    fn trees(ledger: Map<String, Value>) -> JudgmentTrees {
        JudgmentTrees {
            ledger,
            ..Default::default()
        }
    }

    #[test]
    fn adds_entries_the_target_lacks_and_indexes_them() {
        let mut target = trees(ledger(&[(
            "s1",
            "e1",
            entry("e1", "s1", "2026-01-01T00:00:00Z", &[]),
        )]));
        let source = trees(ledger(&[
            ("s1", "e1", entry("e1", "s1", "2026-01-01T00:00:00Z", &[])),
            ("s2", "e2", entry("e2", "s2", "2026-01-02T00:00:00Z", &[])),
        ]));
        let (counts, touched) = fold(&mut target, &source);
        assert_eq!(counts.ledger_added, 1);
        assert_eq!(counts.ledger_updated, 0);
        assert!(touched.ledger && touched.ledger_idx);
        assert!(target.ledger["s2"]["e2"].is_object());
        assert_eq!(target.ledger_idx["e2"], "s2");
    }

    #[test]
    fn a_newer_revision_wins_and_a_tie_keeps_the_target() {
        let mut target = trees(ledger(&[
            ("s1", "old", entry("old", "s1", "2026-01-01T00:00:00Z", &[])),
            ("s1", "tie", entry("tie", "s1", "2026-01-01T00:00:00Z", &[])),
            (
                "s1",
                "newer",
                entry("newer", "s1", "2026-03-01T00:00:00Z", &[]),
            ),
        ]));
        let mut tie = entry("tie", "s1", "2026-01-01T00:00:00Z", &[]);
        tie["summary"] = json!("from source");
        let source = trees(ledger(&[
            (
                "s1",
                "old",
                // Revised in place: approved later than it was written.
                entry(
                    "old",
                    "s1",
                    "2026-01-01T00:00:00Z",
                    &["approved-at:2026-02-01T00:00:00Z"],
                ),
            ),
            ("s1", "tie", tie),
            (
                "s1",
                "newer",
                entry("newer", "s1", "2026-02-01T00:00:00Z", &[]),
            ),
        ]));
        let (counts, _) = fold(&mut target, &source);
        assert_eq!(counts.ledger_updated, 1);
        assert_eq!(
            target.ledger["s1"]["old"]["tags"][0],
            "approved-at:2026-02-01T00:00:00Z"
        );
        assert_eq!(
            target.ledger["s1"]["tie"]["summary"],
            "tie at 2026-01-01T00:00:00Z"
        );
        assert_eq!(
            target.ledger["s1"]["newer"]["created_at"],
            "2026-03-01T00:00:00Z"
        );
    }

    #[test]
    fn a_rebound_entry_moves_instead_of_being_stored_twice() {
        let mut target = trees(ledger(&[(
            "s1",
            "e1",
            entry("e1", "s1", "2026-01-01T00:00:00Z", &[]),
        )]));
        target.ledger_idx.insert("e1".into(), json!("s1"));
        let source = trees(ledger(&[(
            "s2",
            "e1",
            entry(
                "e1",
                "s2",
                "2026-01-01T00:00:00Z",
                &["rebound-at:2026-01-05T00:00:00Z"],
            ),
        )]));
        let (counts, _) = fold(&mut target, &source);
        assert_eq!((counts.ledger_updated, counts.ledger_moved), (1, 1));
        assert!(!target.ledger.contains_key("s1"), "the old copy must go");
        assert_eq!(target.ledger["s2"]["e1"]["symbol_id"], "s2");
        assert_eq!(target.ledger_idx["e1"], "s2");

        // Folding the older location back in never resurrects it.
        let stale = trees(ledger(&[(
            "s1",
            "e1",
            entry("e1", "s1", "2026-01-01T00:00:00Z", &[]),
        )]));
        let (counts, touched) = fold(&mut target, &stale);
        assert!(!counts.changed() && !touched.ledger);
        assert!(!target.ledger.contains_key("s1"));
    }

    #[test]
    fn folding_twice_changes_nothing_the_second_time() {
        let source = JudgmentTrees {
            ledger: ledger(&[("s1", "e1", entry("e1", "s1", "2026-01-01T00:00:00Z", &[]))]),
            ledger_idx: Map::new(),
            feedback: ledger(&[(
                "s1",
                "f1",
                json!({
                    "entry_id": "f1", "symbol_id": "s1", "symbol_qname": "a::b",
                    "query": "q", "verdict": "useful", "author": "alice",
                    "created_at": "2026-01-01T00:00:00Z",
                }),
            )]),
            rebinds: {
                let mut m = Map::new();
                m.insert(
                    "s0".into(),
                    json!({
                        "from_symbol_id": "s0", "to_symbol_id": "s1", "to_qname": "a::b",
                        "at": "2026-01-01T00:00:00Z", "by": "alice",
                    }),
                );
                m
            },
        };
        let mut target = JudgmentTrees::default();
        let (first, _) = fold(&mut target, &source);
        assert_eq!(
            (
                first.ledger_added,
                first.feedback_added,
                first.rebinds_added
            ),
            (1, 1, 1)
        );
        let before = target.clone();
        let (second, touched) = fold(&mut target, &source);
        assert!(!second.changed());
        assert_eq!(touched, Touched::default());
        assert_eq!(target, before);
    }

    #[test]
    fn a_withdrawal_counts_as_a_newer_feedback_revision() {
        let verdict = |withdrawn: Option<&str>| {
            let mut v = json!({
                "entry_id": "f1", "symbol_id": "s1", "symbol_qname": "a::b",
                "query": "q", "verdict": "noisy", "author": "alice",
                "created_at": "2026-01-01T00:00:00Z",
            });
            if let Some(at) = withdrawn {
                v["withdrawn_at"] = json!(at);
                v["withdrawn_by"] = json!("bob");
            }
            v
        };
        let mut target = JudgmentTrees {
            feedback: ledger(&[("s1", "f1", verdict(None))]),
            ..Default::default()
        };
        let source = JudgmentTrees {
            feedback: ledger(&[("s1", "f1", verdict(Some("2026-02-01T00:00:00Z")))]),
            ..Default::default()
        };
        let (counts, _) = fold(&mut target, &source);
        assert_eq!(counts.feedback_updated, 1);
        assert_eq!(target.feedback["s1"]["f1"]["withdrawn_by"], "bob");
        // And the un-withdrawn copy can't undo it.
        let (counts, _) = fold(
            &mut target,
            &JudgmentTrees {
                feedback: ledger(&[("s1", "f1", verdict(None))]),
                ..Default::default()
            },
        );
        assert!(!counts.changed());
    }

    #[test]
    fn unparseable_records_are_left_alone() {
        let mut target = JudgmentTrees::default();
        let source = trees(ledger(&[("s1", "e1", json!({"not": "an entry"}))]));
        let (counts, touched) = fold(&mut target, &source);
        assert!(!counts.changed() && !touched.ledger);
    }
}
