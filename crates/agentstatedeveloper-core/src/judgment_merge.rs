//! Folding one copy of a store's judgment into another (DESIGN.md Plan W).
//!
//! Judgment is what no re-index can reproduce: ledger entries, feedback
//! verdicts and rebind records. Folding merges a source copy into a target
//! copy record by record:
//!
//! - **Without a base** (a legacy namespace, a first fold): every record the
//!   target lacks is added. Where both hold a record, the newer revision
//!   stands and a tie goes to the target, the same rule `conclusions import`
//!   applies. Nothing is deleted.
//! - **With a base**, the copy both sides last agreed on, it is a three-way
//!   merge: a record only one side changed takes that side's change,
//!   deletions and moves included; a record both changed takes the newer
//!   revision; one side's deletion loses to the other side's edit, so a fold
//!   never loses an edit.
//!
//! A ledger entry is one record wherever it is filed: an entry rebound to
//! another symbol has moved, not been copied. `ledger-idx` is derived from
//! the merged ledger.
//!
//! The functions here change JSON maps in memory. The caller reads the
//! subtrees, folds, and writes back the ones that changed.

use std::collections::{BTreeMap, BTreeSet};

use chrono::{DateTime, Utc};
use serde_json::{Map, Value};

use crate::conclusions_export::revised_at;
use crate::paths;
use crate::schema::{FeedbackEntry, LedgerEntry, Rebind};

/// A kind of judgment record: where it lives, and how to tell which of two
/// copies is newer.
#[derive(Debug, Clone, Copy)]
pub struct RecordKind {
    pub name: &'static str,
    /// The subtree under `/asd/v1` that holds it.
    pub dir: &'static str,
    /// Filed as `<symbol_id>/<id>`, or flat as `<id>`.
    pub two_level: bool,
    /// The record's identity is its `<id>` alone, wherever it is filed: it
    /// can move between symbols.
    pub moves: bool,
    /// When a copy was last revised; `None` for a record that doesn't parse,
    /// which a fold leaves alone.
    pub revised_at: fn(&Value) -> Option<DateTime<Utc>>,
    /// Whether two copies hold the same thing.
    pub same: fn(&Value, &Value) -> bool,
    /// Whether a three-way fold carries a deletion over. Off for a kind read
    /// back from an older binary's records, where a record that seems to
    /// have gone may only have been read differently.
    pub deletes: bool,
}

fn equal(a: &Value, b: &Value) -> bool {
    a == b
}

impl RecordKind {
    pub fn path(&self) -> String {
        format!("{}/{}", paths::ASD_ROOT, self.dir)
    }
}

fn ledger_revised_at(v: &Value) -> Option<DateTime<Utc>> {
    serde_json::from_value::<LedgerEntry>(v.clone())
        .ok()
        .map(|e| revised_at(&e))
}

/// When a feedback verdict was last changed: recorded, or withdrawn.
fn feedback_revised_at(v: &Value) -> Option<DateTime<Utc>> {
    let e = serde_json::from_value::<FeedbackEntry>(v.clone()).ok()?;
    Some(e.withdrawn_at.map_or(e.created_at, |w| w.max(e.created_at)))
}

fn rebind_revised_at(v: &Value) -> Option<DateTime<Utc>> {
    serde_json::from_value::<Rebind>(v.clone())
        .ok()
        .map(|r| r.at)
}

/// The `at` of a record that carries one (declared effects, evidence).
fn at_revised_at(v: &Value) -> Option<DateTime<Utc>> {
    serde_json::from_value(v.get("at")?.clone()).ok()
}

fn edge_revised_at(v: &Value) -> Option<DateTime<Utc>> {
    let ev = serde_json::from_value::<crate::edge_confidence::EdgeEvidence>(v.clone()).ok()?;
    Some(ev.last_observed_at.unwrap_or(DateTime::<Utc>::UNIX_EPOCH))
}

pub const LEDGER: RecordKind = RecordKind {
    name: "ledger",
    dir: "ledger",
    two_level: true,
    moves: true,
    revised_at: ledger_revised_at,
    same: equal,
    deletes: true,
};

pub const FEEDBACK: RecordKind = RecordKind {
    name: "feedback",
    dir: "feedback",
    two_level: true,
    moves: false,
    revised_at: feedback_revised_at,
    same: equal,
    deletes: true,
};

pub const REBINDS: RecordKind = RecordKind {
    name: "rebinds",
    dir: "rebinds",
    two_level: false,
    moves: false,
    revised_at: rebind_revised_at,
    same: equal,
    deletes: true,
};

/// Effects declared by hand (Plan W t-003). Read back from an older
/// binary's records by [`crate::effects::judgment_of`], so equal content
/// with a different `at` is the same record, and a fold never deletes one.
pub const EFFECTS_DECLARED: RecordKind = RecordKind {
    name: "effects-declared",
    dir: "effects-declared",
    two_level: false,
    moves: false,
    revised_at: at_revised_at,
    same: crate::effects::same_judgment,
    deletes: false,
};

/// Runtime and test evidence about a symbol's effects (Plan W t-003).
pub const EFFECT_EVIDENCE: RecordKind = RecordKind {
    name: "evidence",
    dir: "evidence",
    two_level: false,
    moves: false,
    revised_at: at_revised_at,
    same: crate::effects::same_judgment,
    deletes: false,
};

/// Runtime confidence in call edges (t-013), from `asd trace`.
pub const EDGE_EVIDENCE: RecordKind = RecordKind {
    name: "edge-evidence",
    dir: "edge-evidence",
    two_level: true,
    moves: false,
    revised_at: edge_revised_at,
    same: equal,
    deletes: true,
};

/// What each judged symbol is (Plan W t-004).
pub const JUDGED_SYMBOLS: RecordKind = RecordKind {
    name: "judged-symbols",
    dir: "judged-symbols",
    two_level: false,
    moves: false,
    revised_at: at_revised_at,
    same: crate::effects::same_judgment,
    deletes: true,
};

/// Every kind of judgment record a fold merges.
pub const KINDS: &[RecordKind] = &[
    LEDGER,
    FEEDBACK,
    REBINDS,
    EFFECTS_DECLARED,
    EFFECT_EVIDENCE,
    EDGE_EVIDENCE,
    JUDGED_SYMBOLS,
];

/// One copy of a store's judgment: each kind's subtree, plus `ledger-idx`.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct JudgmentTrees {
    /// Each kind's subtree, by [`RecordKind::name`]. A missing kind is empty.
    pub trees: BTreeMap<&'static str, Map<String, Value>>,
    /// `<entry_id>` → the symbol id the entry is filed under.
    pub ledger_idx: Map<String, Value>,
}

impl JudgmentTrees {
    pub fn get(&self, kind: &RecordKind) -> Option<&Map<String, Value>> {
        self.trees.get(kind.name)
    }

    pub fn tree_mut(&mut self, kind: &RecordKind) -> &mut Map<String, Value> {
        self.trees.entry(kind.name).or_default()
    }
}

/// What a fold changed, per kind.
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize)]
pub struct FoldCounts {
    pub by_kind: BTreeMap<&'static str, KindCounts>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, serde::Serialize)]
pub struct KindCounts {
    pub added: usize,
    /// Replaced by another revision of the same record.
    pub updated: usize,
    /// Of `updated`: the new revision is filed under another symbol.
    pub moved: usize,
    /// Deleted on the source side since the base, and not edited here.
    pub deleted: usize,
}

impl KindCounts {
    pub fn changed(&self) -> bool {
        self.added + self.updated + self.deleted > 0
    }
}

impl FoldCounts {
    pub fn changed(&self) -> bool {
        self.by_kind.values().any(KindCounts::changed)
    }

    pub fn kind(&self, kind: &RecordKind) -> KindCounts {
        self.by_kind.get(kind.name).copied().unwrap_or_default()
    }

    pub fn add(&mut self, other: &FoldCounts) {
        for (name, c) in &other.by_kind {
            let mine = self.by_kind.entry(name).or_default();
            mine.added += c.added;
            mine.updated += c.updated;
            mine.moved += c.moved;
            mine.deleted += c.deleted;
        }
    }

    /// `3 ledger added, 1 updated; 2 feedback added`, or `nothing`.
    pub fn summary(&self) -> String {
        let parts: Vec<String> = self
            .by_kind
            .iter()
            .filter(|(_, c)| c.changed())
            .map(|(name, c)| {
                let mut bits = Vec::new();
                for (n, what) in [
                    (c.added, "added"),
                    (c.updated, "updated"),
                    (c.deleted, "deleted"),
                ] {
                    if n > 0 {
                        bits.push(format!("{n} {what}"));
                    }
                }
                format!("{name} {}", bits.join(", "))
            })
            .collect();
        if parts.is_empty() {
            "nothing".to_string()
        } else {
            parts.join("; ")
        }
    }
}

/// Which subtrees a fold changed, so the caller writes back only those.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Touched {
    pub kinds: BTreeSet<&'static str>,
    pub ledger_idx: bool,
}

impl Touched {
    pub fn any(&self) -> bool {
        !self.kinds.is_empty() || self.ledger_idx
    }

    pub fn has(&self, kind: &RecordKind) -> bool {
        self.kinds.contains(kind.name)
    }

    pub fn add(&mut self, other: &Touched) {
        self.kinds.extend(other.kinds.iter().copied());
        self.ledger_idx |= other.ledger_idx;
    }
}

/// A record and where it is filed.
#[derive(Debug, Clone, PartialEq)]
struct Record {
    /// The symbol it is filed under (empty for a flat kind).
    loc: String,
    /// Its id within that symbol (the whole key for a flat kind).
    id: String,
    value: Value,
    at: DateTime<Utc>,
}

/// A subtree's parseable records by identity: the id alone for a kind whose
/// records move, else `<symbol>/<id>`. An identity stored twice keeps the
/// later revision.
fn records(kind: &RecordKind, map: &Map<String, Value>) -> BTreeMap<String, Record> {
    let mut out: BTreeMap<String, Record> = BTreeMap::new();
    let mut add = |loc: &str, id: &str, v: &Value| {
        let Some(at) = (kind.revised_at)(v) else {
            return;
        };
        let key = if !kind.two_level || kind.moves {
            id.to_string()
        } else {
            format!("{loc}/{id}")
        };
        match out.get(&key) {
            Some(kept) if kept.at >= at => {}
            _ => {
                out.insert(
                    key,
                    Record {
                        loc: loc.to_string(),
                        id: id.to_string(),
                        value: v.clone(),
                        at,
                    },
                );
            }
        }
    };
    if kind.two_level {
        for (sid, per) in map {
            if let Some(per) = per.as_object() {
                for (id, v) in per {
                    add(sid, id, v);
                }
            }
        }
    } else {
        for (id, v) in map {
            add("", id, v);
        }
    }
    out
}

/// Whether two copies of a record (or its absence) are the same.
fn same_record(kind: &RecordKind, a: Option<&Record>, b: Option<&Record>) -> bool {
    match (a, b) {
        (None, None) => true,
        (Some(a), Some(b)) => a.loc == b.loc && (kind.same)(&a.value, &b.value),
        _ => false,
    }
}

/// What survives of one record, given its base, target (ours) and source
/// (theirs) copies. `None` keeps nothing.
fn resolve<'a>(
    kind: &RecordKind,
    base: Option<Option<&'a Record>>,
    ours: Option<&'a Record>,
    theirs: Option<&'a Record>,
) -> Option<&'a Record> {
    let newer = |o: &'a Record, t: &'a Record| {
        if t.at > o.at && !(kind.same)(&o.value, &t.value) {
            t
        } else {
            o
        }
    };
    match base {
        // Two-way: never delete, newer wins, a tie keeps ours.
        None => match (ours, theirs) {
            (Some(o), Some(t)) => Some(newer(o, t)),
            (o, t) => o.or(t),
        },
        // Three-way.
        Some(b) => {
            if same_record(kind, theirs, b) || (theirs.is_none() && !kind.deletes) {
                ours
            } else if same_record(kind, ours, b) {
                theirs.or(if kind.deletes { None } else { ours })
            } else {
                match (ours, theirs) {
                    (Some(o), Some(t)) => Some(newer(o, t)),
                    // An edit beats a deletion.
                    (o, t) => o.or(t),
                }
            }
        }
    }
}

/// Fold `source` into `target`, three-way against `base` when given, for
/// the kinds `source` holds a tree of. See the module docs.
pub fn fold(
    target: &mut JudgmentTrees,
    source: &JudgmentTrees,
    base: Option<&JudgmentTrees>,
) -> (FoldCounts, Touched) {
    let empty = Map::new();
    let mut counts = FoldCounts::default();
    let mut touched = Touched::default();
    // Only the kinds the source was read for.
    for kind in KINDS.iter().filter(|k| source.trees.contains_key(k.name)) {
        let ours = records(kind, target.get(kind).unwrap_or(&empty));
        let theirs = records(kind, source.get(kind).unwrap_or(&empty));
        let base_records = base.map(|b| records(kind, b.get(kind).unwrap_or(&empty)));
        let keys: BTreeSet<&String> = ours
            .keys()
            .chain(theirs.keys())
            .chain(base_records.iter().flat_map(|b| b.keys()))
            .collect();

        let mut c = KindCounts::default();
        let mut changes: Vec<(Option<&Record>, Option<&Record>)> = Vec::new();
        for key in keys {
            let o = ours.get(key);
            let t = theirs.get(key);
            let b = base_records.as_ref().map(|b| b.get(key));
            let kept = resolve(kind, b, o, t);
            if kept == o || (kept.is_some() && same_record(kind, kept, o)) {
                continue;
            }
            match (o, kept) {
                (None, Some(_)) => c.added += 1,
                (Some(o), Some(k)) => {
                    c.updated += 1;
                    if o.loc != k.loc {
                        c.moved += 1;
                    }
                }
                (Some(_), None) => c.deleted += 1,
                (None, None) => continue,
            }
            changes.push((o, kept));
        }
        if changes.is_empty() {
            continue;
        }

        let tree = target.tree_mut(kind);
        for (old, new) in changes {
            if let Some(old) = old {
                remove(tree, kind, old);
            }
            if let Some(new) = new {
                insert(tree, kind, new);
            }
        }
        touched.kinds.insert(kind.name);
        counts.by_kind.insert(kind.name, c);
    }

    if touched.has(&LEDGER) {
        let idx = ledger_index(target.get(&LEDGER).unwrap_or(&empty));
        if idx != target.ledger_idx {
            target.ledger_idx = idx;
            touched.ledger_idx = true;
        }
    }
    (counts, touched)
}

fn insert(tree: &mut Map<String, Value>, kind: &RecordKind, r: &Record) {
    if !kind.two_level {
        tree.insert(r.id.clone(), r.value.clone());
        return;
    }
    let node = tree
        .entry(r.loc.clone())
        .or_insert_with(|| Value::Object(Map::new()));
    if !node.is_object() {
        *node = Value::Object(Map::new());
    }
    if let Value::Object(per) = node {
        per.insert(r.id.clone(), r.value.clone());
    }
}

fn remove(tree: &mut Map<String, Value>, kind: &RecordKind, r: &Record) {
    if !kind.two_level {
        tree.remove(&r.id);
        return;
    }
    let now_empty = match tree.get_mut(&r.loc) {
        Some(Value::Object(per)) => {
            per.remove(&r.id);
            per.is_empty()
        }
        _ => false,
    };
    if now_empty {
        tree.remove(&r.loc);
    }
}

/// `ledger-idx` for a ledger subtree: each entry id → the symbol it is filed
/// under.
pub fn ledger_index(ledger: &Map<String, Value>) -> Map<String, Value> {
    let mut idx = Map::new();
    for (sid, per) in ledger {
        if let Some(per) = per.as_object() {
            for id in per.keys() {
                idx.insert(id.clone(), Value::String(sid.clone()));
            }
        }
    }
    idx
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

    fn verdict(id: &str, withdrawn: Option<&str>) -> Value {
        let mut v = json!({
            "entry_id": id, "symbol_id": "s1", "symbol_qname": "a::b",
            "query": "q", "verdict": "noisy", "author": "alice",
            "created_at": "2026-01-01T00:00:00Z",
        });
        if let Some(at) = withdrawn {
            v["withdrawn_at"] = json!(at);
            v["withdrawn_by"] = json!("bob");
        }
        v
    }

    fn two_level(entries: &[(&str, &str, Value)]) -> Map<String, Value> {
        let mut map = Map::new();
        for (sid, id, v) in entries {
            map.entry(sid.to_string())
                .or_insert_with(|| json!({}))
                .as_object_mut()
                .unwrap()
                .insert(id.to_string(), v.clone());
        }
        map
    }

    fn ledger(entries: &[(&str, &str, Value)]) -> JudgmentTrees {
        let mut t = JudgmentTrees::default();
        *t.tree_mut(&LEDGER) = two_level(entries);
        t.ledger_idx = ledger_index(t.get(&LEDGER).unwrap());
        t
    }

    fn ids(t: &JudgmentTrees) -> Vec<String> {
        records(&LEDGER, t.get(&LEDGER).unwrap_or(&Map::new()))
            .into_keys()
            .collect()
    }

    const T1: &str = "2026-01-01T00:00:00Z";
    const T2: &str = "2026-02-01T00:00:00Z";
    const T3: &str = "2026-03-01T00:00:00Z";

    #[test]
    fn two_way_adds_what_the_target_lacks_and_indexes_it() {
        let mut target = ledger(&[("s1", "e1", entry("e1", "s1", T1, &[]))]);
        let source = ledger(&[
            ("s1", "e1", entry("e1", "s1", T1, &[])),
            ("s2", "e2", entry("e2", "s2", T2, &[])),
        ]);
        let (counts, touched) = fold(&mut target, &source, None);
        assert_eq!(counts.kind(&LEDGER).added, 1);
        assert!(touched.has(&LEDGER) && touched.ledger_idx);
        assert_eq!(target.ledger_idx["e2"], "s2");
        assert_eq!(ids(&target), ["e1", "e2"]);
    }

    #[test]
    fn two_way_takes_the_newer_revision_and_a_tie_keeps_the_target() {
        let mut target = ledger(&[
            ("s1", "old", entry("old", "s1", T1, &[])),
            ("s1", "tie", entry("tie", "s1", T1, &[])),
            ("s1", "newer", entry("newer", "s1", T3, &[])),
        ]);
        let mut tie = entry("tie", "s1", T1, &[]);
        tie["summary"] = json!("from source");
        let source = ledger(&[
            // Revised in place: approved after it was written.
            (
                "s1",
                "old",
                entry("old", "s1", T1, &["approved-at:2026-02-01T00:00:00Z"]),
            ),
            ("s1", "tie", tie),
            ("s1", "newer", entry("newer", "s1", T2, &[])),
        ]);
        let (counts, _) = fold(&mut target, &source, None);
        assert_eq!(counts.kind(&LEDGER).updated, 1);
        let l = target.get(&LEDGER).unwrap();
        assert_eq!(
            l["s1"]["old"]["tags"][0],
            "approved-at:2026-02-01T00:00:00Z"
        );
        assert_eq!(l["s1"]["tie"]["summary"], "tie at 2026-01-01T00:00:00Z");
        assert_eq!(l["s1"]["newer"]["created_at"], T3);
    }

    #[test]
    fn two_way_never_deletes() {
        let mut target = ledger(&[("s1", "e1", entry("e1", "s1", T1, &[]))]);
        let (counts, touched) = fold(&mut target, &JudgmentTrees::default(), None);
        assert!(!counts.changed() && !touched.any());
        assert_eq!(ids(&target), ["e1"]);
    }

    #[test]
    fn a_rebound_entry_moves_instead_of_being_stored_twice() {
        let mut target = ledger(&[("s1", "e1", entry("e1", "s1", T1, &[]))]);
        let source = ledger(&[(
            "s2",
            "e1",
            entry("e1", "s2", T1, &["rebound-at:2026-01-05T00:00:00Z"]),
        )]);
        let (counts, _) = fold(&mut target, &source, None);
        let c = counts.kind(&LEDGER);
        assert_eq!((c.updated, c.moved), (1, 1));
        let l = target.get(&LEDGER).unwrap();
        assert!(!l.contains_key("s1"), "the old copy must go");
        assert_eq!(l["s2"]["e1"]["symbol_id"], "s2");
        assert_eq!(target.ledger_idx["e1"], "s2");

        // Folding the older location back in never resurrects it.
        let stale = ledger(&[("s1", "e1", entry("e1", "s1", T1, &[]))]);
        let (counts, touched) = fold(&mut target, &stale, None);
        assert!(!counts.changed() && !touched.any());
    }

    #[test]
    fn three_way_takes_each_sides_own_changes() {
        let base = ledger(&[
            ("s1", "kept", entry("kept", "s1", T1, &[])),
            (
                "s1",
                "theirs-deleted",
                entry("theirs-deleted", "s1", T1, &[]),
            ),
            ("s1", "ours-edited", entry("ours-edited", "s1", T1, &[])),
            ("s1", "theirs-moved", entry("theirs-moved", "s1", T1, &[])),
        ]);
        let ours = ledger(&[
            ("s1", "kept", entry("kept", "s1", T1, &[])),
            (
                "s1",
                "theirs-deleted",
                entry("theirs-deleted", "s1", T1, &[]),
            ),
            ("s1", "ours-edited", entry("ours-edited", "s1", T2, &[])),
            ("s1", "theirs-moved", entry("theirs-moved", "s1", T1, &[])),
            ("s1", "ours-new", entry("ours-new", "s1", T2, &[])),
        ]);
        let theirs = ledger(&[
            ("s1", "kept", entry("kept", "s1", T1, &[])),
            ("s1", "ours-edited", entry("ours-edited", "s1", T1, &[])),
            ("s9", "theirs-moved", entry("theirs-moved", "s9", T1, &[])),
            ("s1", "theirs-new", entry("theirs-new", "s1", T2, &[])),
        ]);
        let mut target = ours.clone();
        let (counts, _) = fold(&mut target, &theirs, Some(&base));
        let c = counts.kind(&LEDGER);
        assert_eq!((c.added, c.updated, c.moved, c.deleted), (1, 1, 1, 1));
        assert_eq!(
            ids(&target),
            [
                "kept",
                "ours-edited",
                "ours-new",
                "theirs-moved",
                "theirs-new"
            ]
        );
        let l = target.get(&LEDGER).unwrap();
        assert_eq!(l["s1"]["ours-edited"]["created_at"], T2);
        assert_eq!(l["s9"]["theirs-moved"]["symbol_id"], "s9");
        assert_eq!(target.ledger_idx["theirs-moved"], "s9");
        assert!(!target.ledger_idx.contains_key("theirs-deleted"));
    }

    #[test]
    fn three_way_conflicts_take_the_newer_and_an_edit_beats_a_deletion() {
        let base = ledger(&[
            ("s1", "both", entry("both", "s1", T1, &[])),
            (
                "s1",
                "deleted-vs-edited",
                entry("deleted-vs-edited", "s1", T1, &[]),
            ),
        ]);
        let ours = ledger(&[("s1", "both", entry("both", "s1", T2, &[]))]);
        let theirs = ledger(&[
            ("s1", "both", entry("both", "s1", T3, &[])),
            (
                "s1",
                "deleted-vs-edited",
                entry("deleted-vs-edited", "s1", T2, &[]),
            ),
        ]);
        let mut target = ours.clone();
        fold(&mut target, &theirs, Some(&base));
        let l = target.get(&LEDGER).unwrap();
        assert_eq!(l["s1"]["both"]["created_at"], T3);
        assert_eq!(l["s1"]["deleted-vs-edited"]["created_at"], T2);
    }

    #[test]
    fn folding_twice_changes_nothing_the_second_time() {
        let mut source = ledger(&[("s1", "e1", entry("e1", "s1", T1, &[]))]);
        *source.tree_mut(&FEEDBACK) = two_level(&[("s1", "f1", verdict("f1", None))]);
        source.tree_mut(&REBINDS).insert(
            "s0".into(),
            json!({
                "from_symbol_id": "s0", "to_symbol_id": "s1", "to_qname": "a::b",
                "at": T1, "by": "alice",
            }),
        );
        let mut target = JudgmentTrees::default();
        let (first, _) = fold(&mut target, &source, None);
        assert_eq!(
            (
                first.kind(&LEDGER).added,
                first.kind(&FEEDBACK).added,
                first.kind(&REBINDS).added
            ),
            (1, 1, 1)
        );
        let before = target.clone();
        for base in [None, Some(&before)] {
            let (second, touched) = fold(&mut target, &source, base);
            assert!(!second.changed(), "{second:?}");
            assert!(!touched.any());
            assert_eq!(target, before);
        }
    }

    #[test]
    fn a_withdrawal_counts_as_a_newer_feedback_revision() {
        let mut target = JudgmentTrees::default();
        *target.tree_mut(&FEEDBACK) = two_level(&[("s1", "f1", verdict("f1", None))]);
        let mut source = JudgmentTrees::default();
        *source.tree_mut(&FEEDBACK) = two_level(&[("s1", "f1", verdict("f1", Some(T2)))]);
        let (counts, _) = fold(&mut target, &source, None);
        assert_eq!(counts.kind(&FEEDBACK).updated, 1);
        assert_eq!(
            target.get(&FEEDBACK).unwrap()["s1"]["f1"]["withdrawn_by"],
            "bob"
        );
        // And the un-withdrawn copy can't undo it.
        let mut stale = JudgmentTrees::default();
        *stale.tree_mut(&FEEDBACK) = two_level(&[("s1", "f1", verdict("f1", None))]);
        let (counts, _) = fold(&mut target, &stale, None);
        assert!(!counts.changed());
    }

    #[test]
    fn unparseable_records_are_left_alone() {
        let mut target = JudgmentTrees::default();
        let source = ledger(&[("s1", "e1", json!({"not": "an entry"}))]);
        let (counts, touched) = fold(&mut target, &source, None);
        assert!(!counts.changed() && !touched.any());
    }

    #[test]
    fn summary_names_only_what_changed() {
        let mut counts = FoldCounts::default();
        assert_eq!(counts.summary(), "nothing");
        counts.by_kind.insert(
            "ledger",
            KindCounts {
                added: 3,
                updated: 1,
                ..Default::default()
            },
        );
        counts.by_kind.insert("feedback", KindCounts::default());
        assert_eq!(counts.summary(), "ledger 3 added, 1 updated");
    }
}
