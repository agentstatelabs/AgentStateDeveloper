//! Caches that follow the store (DESIGN.md Plan W t-005).
//!
//! The SQLite caches of judgment (`asd_ledger_cache`, `asd_effects_cache`,
//! `asd_feedback_cache`) are read before the tree, so a cache must never
//! outlive the tree it mirrors.
//!
//! - **Keyed by namespace and ref**: `<namespace>:<ref>` ([`key`]). Releases
//!   before Plan W key by the bare ref name (`main`) and use `asd_feedback`;
//!   their rows are theirs, and only the compatibility sync writes them.
//! - **Following the judgment ref**: the judgment head the caches last
//!   caught up with is recorded in `asd_index_meta`. On open,
//!   [`catch_up`] brings the rows of every symbol whose judgment changed
//!   since then up to date; with no record (or one GC took), [`rebuild`]
//!   replaces them all. Writers keep the caches in step as they go; this
//!   covers what they don't see: an older binary's writes folded in, a
//!   pull, a crash between a commit and its cache write.

use std::collections::BTreeSet;

use agentstategraph::{CommitOptions, Repository};
use agentstategraph_core::{IntentCategory, Node, Object, ObjectId};
use serde_json::{Map, Value};

use crate::error::{AsdError, Result};
use crate::paths;
use crate::schema::{FeedbackEntry, LedgerEntry};
use crate::search_fts::SearchFtsDb;

/// The cache key for `ref_name` in `repo`'s namespace.
pub fn key(repo: &Repository, ref_name: &str) -> String {
    format!("{}:{ref_name}", repo.namespace().as_str())
}

/// Where the judgment head the caches mirror is recorded.
fn head_key(repo: &Repository) -> String {
    format!("judgment_cache_head:{}", repo.namespace().as_str())
}

/// What [`rebuild`] or [`catch_up`] did.
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize)]
pub struct CacheSync {
    /// Nothing to do: the caches already mirror the judgment head.
    pub current: bool,
    /// Every row was replaced.
    pub full: bool,
    /// Symbols whose rows were brought up to date (a catch-up).
    pub symbols: usize,
    pub ledger_rows: usize,
    pub feedback_rows: usize,
    pub effects_rows: usize,
    /// `ledger-idx` records rewritten to match the ledger.
    pub ledger_idx_fixed: usize,
}

fn tree(repo: &Repository, at: &str, path: &str) -> Map<String, Value> {
    match repo.get_tree(at, path) {
        Ok(Value::Object(m)) => m,
        _ => Map::new(),
    }
}

fn two_level<T: serde::de::DeserializeOwned>(map: &Map<String, Value>) -> Vec<T> {
    map.values()
        .filter_map(Value::as_object)
        .flat_map(|per| per.values())
        .filter_map(|v| serde_json::from_value(v.clone()).ok())
        .collect()
}

/// Make `ledger-idx` match the ledger: every entry's id → the symbol it is
/// filed under, and nothing else. One commit on the judgment ref when they
/// differ. Writers keep the two in step in one commit; a merge (a pull, a
/// fold) or an older bug can leave them apart.
pub fn rebuild_ledger_idx(repo: &Repository, judgment_ref: &str) -> Result<usize> {
    let (spec, fork) = crate::subtree::speculate_at_head(repo, judgment_ref, "asd-ledger-idx")?;
    let staged = (|| -> Result<(usize, Map<String, Value>)> {
        let ledger = crate::subtree::read_seed(repo, &fork, &paths::ledger_root())?;
        let current = crate::subtree::read_seed(repo, &fork, &paths::ledger_index_root())?;
        let expected = crate::judgment_merge::ledger_index(&ledger);
        let fixed = expected
            .iter()
            .filter(|(id, sid)| current.get(*id) != Some(*sid))
            .count()
            + current
                .keys()
                .filter(|id| !expected.contains_key(*id))
                .count();
        Ok((fixed, expected))
    })();
    let (fixed, expected) = match staged {
        Ok(s) => s,
        Err(e) => {
            let _ = repo.discard_speculation(spec);
            return Err(e);
        }
    };
    if fixed == 0 {
        let _ = repo.discard_speculation(spec);
        return Ok(0);
    }
    let written = repo
        .spec_set_json(spec, &paths::ledger_index_root(), &Value::Object(expected))
        .map_err(|e| AsdError::Other(e.to_string()));
    if let Err(e) = written {
        let _ = repo.discard_speculation(spec);
        return Err(e);
    }
    repo.commit_speculation(
        spec,
        CommitOptions::new(
            "asd",
            IntentCategory::Fix,
            format!("rebuild ledger-idx from the ledger ({fixed} record(s))"),
        ),
    )
    .map_err(|e| AsdError::Other(e.to_string()))?;
    Ok(fixed)
}

/// Replace every judgment cache row of this store from the trees, rebuild
/// `ledger-idx`, and record the judgment head. `local_ref` is the ref
/// callers name (`main`).
pub fn rebuild(repo: &Repository, fts: &SearchFtsDb, local_ref: &str) -> Result<CacheSync> {
    let judgment_ref = crate::layout::judgment_ref(repo, local_ref);
    let mut sync = CacheSync {
        full: true,
        ..Default::default()
    };
    if judgment_ref != local_ref {
        sync.ledger_idx_fixed = rebuild_ledger_idx(repo, judgment_ref)?;
    }
    let cache_err = |e: rusqlite::Error| AsdError::Other(format!("judgment cache: {e}"));

    let ledger: Vec<LedgerEntry> = two_level(&tree(repo, judgment_ref, &paths::ledger_root()));
    sync.ledger_rows = ledger.len();
    fts.replace_ledger_cache(&key(repo, judgment_ref), &ledger)
        .map_err(cache_err)?;

    let feedback: Vec<FeedbackEntry> = two_level(&tree(
        repo,
        judgment_ref,
        &format!("{}/feedback", paths::ASD_ROOT),
    ));
    sync.feedback_rows = feedback.len();
    fts.replace_feedback_cache(&key(repo, judgment_ref), &feedback)
        .map_err(cache_err)?;

    let effects = crate::effects::list_all_effect_decls(repo, local_ref)?;
    sync.effects_rows = effects.len();
    fts.replace_effects_cache(&key(repo, local_ref), &effects)
        .map_err(cache_err)?;

    record_head(repo, fts, judgment_ref);
    Ok(sync)
}

fn record_head(repo: &Repository, fts: &SearchFtsDb, judgment_ref: &str) {
    if let Ok(head) = repo.head(judgment_ref) {
        let _ = fts.meta_set(&head_key(repo), &head.to_hex());
    }
}

/// The child ids of the map node at `path`, or none.
fn child_ids(
    repo: &Repository,
    at: &str,
    path: &str,
) -> std::collections::BTreeMap<String, ObjectId> {
    match repo.get(at, path) {
        Ok(Object::Node(Node::Map(map))) => map,
        _ => Default::default(),
    }
}

/// Symbols whose subtree under `path` differs between `old` and `new`.
fn changed(repo: &Repository, old: &str, new: &str, path: &str) -> BTreeSet<String> {
    let a = child_ids(repo, old, path);
    let b = child_ids(repo, new, path);
    a.iter()
        .filter(|(k, id)| b.get(*k) != Some(*id))
        .map(|(k, _)| k.clone())
        .chain(b.keys().filter(|k| !a.contains_key(*k)).cloned())
        .collect()
}

/// Whether the judgment caches mirror the judgment head now: the head they
/// last caught up with is the current one. A store that isn't split has no
/// judgment caches this build trusts.
pub fn is_current(repo: &Repository, fts: &SearchFtsDb, local_ref: &str) -> bool {
    let judgment_ref = crate::layout::judgment_ref(repo, local_ref);
    judgment_ref != local_ref
        && repo
            .head(judgment_ref)
            .is_ok_and(|head| fts.meta_get(&head_key(repo)) == Some(head.to_hex()))
}

/// The records filed under each of `sids` (`symbol_path(sid)` → a map of
/// id → record) at `at`, read in one batch.
fn per_symbol<T: serde::de::DeserializeOwned>(
    repo: &Repository,
    at: &str,
    sids: &[String],
    symbol_path: fn(&str) -> String,
) -> Result<Vec<T>> {
    let sym_paths: Vec<String> = sids.iter().map(|s| symbol_path(s)).collect();
    Ok(crate::layout::get_many(repo, at, &sym_paths)?
        .into_iter()
        .flatten()
        .filter_map(|v| v.as_object().cloned())
        .flat_map(|per| per.into_values())
        .filter_map(|v| serde_json::from_value(v).ok())
        .collect())
}

/// Bring the judgment caches up to the judgment head: nothing when they
/// mirror it already, the rows of each symbol whose judgment changed since
/// the recorded head, or everything ([`rebuild`]) when there is no usable
/// record. A store that isn't split is left alone.
pub fn catch_up(repo: &Repository, fts: &SearchFtsDb, local_ref: &str) -> Result<CacheSync> {
    let judgment_ref = crate::layout::judgment_ref(repo, local_ref);
    if judgment_ref == local_ref {
        return Ok(CacheSync {
            current: true,
            ..Default::default()
        });
    }
    let head = repo.head(judgment_ref)?.to_hex();
    let recorded = fts
        .meta_get(&head_key(repo))
        .filter(|c| repo.get(c, "/").is_ok());
    let Some(recorded) = recorded else {
        return rebuild(repo, fts, local_ref);
    };
    if recorded == head {
        return Ok(CacheSync {
            current: true,
            ..Default::default()
        });
    }
    let cache_err = |e: rusqlite::Error| AsdError::Other(format!("judgment cache: {e}"));
    let mut sync = CacheSync::default();

    // Ledger: the symbols whose entries changed, entries that moved
    // included (both ends changed).
    let ledger_sids: Vec<String> = changed(repo, &recorded, &head, &paths::ledger_root())
        .into_iter()
        .collect();
    if !ledger_sids.is_empty() {
        let entries: Vec<LedgerEntry> =
            per_symbol(repo, &head, &ledger_sids, paths::ledger_symbol_path)?;
        sync.ledger_rows = entries.len();
        fts.replace_ledger_rows_for(&key(repo, judgment_ref), &ledger_sids, &entries)
            .map_err(cache_err)?;
    }

    let feedback_root = format!("{}/feedback", paths::ASD_ROOT);
    let feedback_sids: Vec<String> = changed(repo, &recorded, &head, &feedback_root)
        .into_iter()
        .collect();
    if !feedback_sids.is_empty() {
        let entries: Vec<FeedbackEntry> =
            per_symbol(repo, &head, &feedback_sids, paths::feedback_symbol_path)?;
        sync.feedback_rows = entries.len();
        fts.replace_feedback_rows_for(&key(repo, judgment_ref), &feedback_sids, &entries)
            .map_err(cache_err)?;
    }

    // Effects rows hold what reads see, so a symbol whose declaration or
    // evidence changed gets its row recomputed.
    let mut effect_sids = BTreeSet::new();
    for dir in ["effects-declared", "evidence"] {
        effect_sids.extend(changed(
            repo,
            &recorded,
            &head,
            &format!("{}/{dir}", paths::ASD_ROOT),
        ));
    }
    if !effect_sids.is_empty() {
        // Each side read in one batch, then laid over as reads do.
        let effects_key = key(repo, local_ref);
        let sids: Vec<&String> = effect_sids.iter().collect();
        let at = |f: fn(&str) -> String| sids.iter().map(|s| f(s)).collect::<Vec<_>>();
        let local = crate::layout::get_many(repo, local_ref, &at(paths::effects_path))?;
        let declared = crate::layout::get_many(repo, &head, &at(paths::effects_declared_path))?;
        let evidence = crate::layout::get_many(repo, &head, &at(paths::effect_evidence_path))?;
        fn parse<T: serde::de::DeserializeOwned>(v: Option<Value>) -> Option<T> {
            v.and_then(|v| serde_json::from_value(v).ok())
        }
        for (((sid, local), declared), evidence) in
            sids.into_iter().zip(local).zip(declared).zip(evidence)
        {
            let judgment = crate::effects::EffectJudgment {
                declared: parse(declared),
                evidence: parse(evidence),
            };
            match crate::effects::overlay(sid, parse(local), &judgment) {
                Some(decl) => fts.upsert_effects(sid, &effects_key, &decl),
                None => fts.delete_effects_for(std::slice::from_ref(sid), &effects_key),
            }
            .map_err(cache_err)?;
            sync.effects_rows += 1;
        }
    }

    let mut symbols: BTreeSet<&String> = ledger_sids.iter().collect();
    symbols.extend(feedback_sids.iter());
    symbols.extend(effect_sids.iter());
    sync.symbols = symbols.len();
    record_head(repo, fts, judgment_ref);
    Ok(sync)
}
