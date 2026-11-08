//! Where a store keeps what, and bringing older stores into place
//! (DESIGN.md Plan W).
//!
//! A store lives in the ASG namespace its id gives it ([`crate::store_id`]).
//! Stores made before ids existed live in a namespace named after their
//! directory, and the oldest also hold a `default` namespace from before
//! namespaces were per-project. Opening a store read-write moves it into
//! place, once:
//!
//! - **Rehome.** When the id's namespace has nothing yet, its `main` is
//!   pointed at the directory namespace's `main`: the same commit, so the
//!   store's whole history moves without copying anything. The directory
//!   namespace stays as it was, for older `asd` binaries that still use it.
//! - **Fold.** Every other namespace's judgment (ledger, feedback, rebinds)
//!   is folded into the store by [`crate::judgment_merge`]: the newer
//!   revision of each record stands, and nothing is deleted. Each namespace
//!   is folded again only when its `main` has moved since, so what an older
//!   binary writes to the directory namespace still arrives.

use agentstategraph::{CommitOptions, RepoError, Repository};
use agentstategraph_core::IntentCategory;
use serde_json::{Map, Value};

use crate::error::{AsdError, Result};
use crate::judgment_merge::{FoldCounts, JudgmentTrees, Touched, fold};
use crate::paths;
use crate::search_fts::SearchFtsDb;
use crate::store_id::StoreIdentity;
use crate::subtree::{read_seed, speculate_at_head};

/// The ref a store's index, scratch and everything else regenerable lives on.
pub const LOCAL_REF: &str = "main";

/// Namespaces the store makes for itself and removes again; never folded.
pub const SCRATCH_NAMESPACE_PREFIX: &str = "asd-tmp-";

/// Each folded namespace's `main` head at its last fold, on the local ref.
pub fn folded_namespaces_path() -> String {
    format!("{}/meta/folded-namespaces", paths::ASD_ROOT)
}

/// What opening a store did to bring it into place.
#[derive(Debug, Clone, Default)]
pub struct LayoutReport {
    /// The namespace the store was moved out of, when it was.
    pub rehomed_from: Option<String>,
    /// Each namespace whose judgment was folded in, with what it added.
    pub folded: Vec<(String, FoldCounts)>,
}

impl LayoutReport {
    /// One line per change, for stderr. Empty when nothing changed.
    pub fn notices(&self, identity: &StoreIdentity) -> Vec<String> {
        let mut out = Vec::new();
        if let Some(from) = &self.rehomed_from {
            out.push(format!(
                "asd: moved this store from namespace {from} to {} (store id {}). \
                 {from} is kept for older asd binaries.",
                identity.namespace.as_str(),
                identity.store_id
            ));
        }
        for (ns, c) in &self.folded {
            if c.changed() {
                out.push(format!(
                    "asd: folded judgment from namespace {ns}: {} ledger entries added, {} \
                     updated; {} feedback verdicts added, {} updated; {} rebinds added, {} \
                     updated.",
                    c.ledger_added,
                    c.ledger_updated,
                    c.feedback_added,
                    c.feedback_updated,
                    c.rebinds_added,
                    c.rebinds_updated
                ));
            }
        }
        out
    }
}

/// Point the id's namespace at the directory namespace's history, when the
/// store has moved namespace and the new one is still empty. Returns the
/// namespace moved out of. Runs before `init`, which would otherwise give
/// the new namespace an empty `main`.
pub(crate) fn rehome(repo: &Repository, identity: &StoreIdentity) -> Result<Option<String>> {
    if !identity.is_rehomed() || repo.head(LOCAL_REF).is_ok() {
        return Ok(None);
    }
    let old = repo.fork_namespace(identity.directory_namespace.clone());
    let Ok(head) = old.head(LOCAL_REF) else {
        // A new store: nothing to move.
        return Ok(None);
    };
    repo.create_namespace(identity.namespace.as_str())?;
    match repo.branch(LOCAL_REF, &head.to_hex()) {
        Ok(_) => Ok(Some(identity.directory_namespace.as_str().to_string())),
        // Another process moved it first.
        Err(RepoError::BranchAlreadyExists(_)) => Ok(None),
        Err(e) => Err(e.into()),
    }
}

/// The judgment subtrees of the tree at `at` (a ref or commit id).
pub(crate) fn read_judgment(repo: &Repository, at: &str) -> Result<JudgmentTrees> {
    Ok(JudgmentTrees {
        ledger: read_seed(repo, at, &paths::ledger_root())?,
        ledger_idx: read_seed(repo, at, &paths::ledger_index_root())?,
        feedback: read_seed(repo, at, &feedback_root())?,
        rebinds: read_seed(repo, at, &rebinds_root())?,
    })
}

pub(crate) fn feedback_root() -> String {
    format!("{}/feedback", paths::ASD_ROOT)
}

pub(crate) fn rebinds_root() -> String {
    format!("{}/rebinds", paths::ASD_ROOT)
}

/// Stage the judgment subtrees a fold changed onto `spec`.
pub(crate) fn stage_judgment(
    repo: &Repository,
    spec: agentstategraph::SpecHandle,
    trees: &JudgmentTrees,
    touched: Touched,
) -> Result<()> {
    let set = |path: String, map: &Map<String, Value>| {
        repo.spec_set_json(spec, &path, &Value::Object(map.clone()))
            .map_err(|e| AsdError::Other(format!("stage {path}: {e}")))
    };
    if touched.ledger {
        set(paths::ledger_root(), &trees.ledger)?;
    }
    if touched.ledger_idx {
        set(paths::ledger_index_root(), &trees.ledger_idx)?;
    }
    if touched.feedback {
        set(feedback_root(), &trees.feedback)?;
    }
    if touched.rebinds {
        set(rebinds_root(), &trees.rebinds)?;
    }
    Ok(())
}

/// Bring the ledger and feedback caches up to date with a folded tree. The
/// caches only add and replace rows, so this upserts everything the tree
/// holds.
pub(crate) fn refresh_caches(
    fts: Option<&SearchFtsDb>,
    trees: &JudgmentTrees,
    touched: Touched,
    ref_name: &str,
) {
    let Some(fts) = fts else {
        return;
    };
    let two_level = |map: &Map<String, Value>| -> Vec<Value> {
        map.values()
            .filter_map(Value::as_object)
            .flat_map(|per| per.values().cloned())
            .collect()
    };
    if touched.ledger {
        for v in two_level(&trees.ledger) {
            if let Ok(entry) = serde_json::from_value::<crate::schema::LedgerEntry>(v) {
                let _ = fts.upsert_ledger_entry(&entry, ref_name);
            }
        }
    }
    if touched.feedback {
        let entries: Vec<crate::schema::FeedbackEntry> = two_level(&trees.feedback)
            .into_iter()
            .filter_map(|v| serde_json::from_value(v).ok())
            .collect();
        let _ = fts.sync_feedback_entries(&entries);
    }
}

/// Fold every other namespace's judgment into `target_ref`, skipping those
/// whose `main` hasn't moved since their last fold.
pub(crate) fn fold_other_namespaces(
    repo: &Repository,
    identity: &StoreIdentity,
    target_ref: &str,
    fts: Option<&SearchFtsDb>,
) -> Result<Vec<(String, FoldCounts)>> {
    let marker_path = folded_namespaces_path();
    let mut marker = match repo.get_json(LOCAL_REF, &marker_path) {
        Ok(Value::Object(m)) => m,
        _ => Map::new(),
    };

    let mut todo = Vec::new();
    for ns in repo.list_namespaces()? {
        if ns == identity.namespace || ns.as_str().starts_with(SCRATCH_NAMESPACE_PREFIX) {
            continue;
        }
        let other = repo.fork_namespace(ns.clone());
        let Ok(head) = other.head(LOCAL_REF) else {
            continue;
        };
        let head = head.to_hex();
        if marker.get(ns.as_str()).and_then(Value::as_str) == Some(head.as_str()) {
            continue;
        }
        todo.push((ns.as_str().to_string(), other, head));
    }
    if todo.is_empty() {
        return Ok(Vec::new());
    }

    let (spec, fork) = speculate_at_head(repo, target_ref, "asd-fold-namespaces")?;
    let staged = (|| -> Result<(Vec<(String, FoldCounts)>, JudgmentTrees, Touched)> {
        let mut target = read_judgment(repo, &fork)?;
        let mut touched = Touched::default();
        let mut report = Vec::new();
        for (ns, other, head) in &todo {
            let source = read_judgment(other, head)?;
            let (counts, t) = fold(&mut target, &source);
            touched.ledger |= t.ledger;
            touched.ledger_idx |= t.ledger_idx;
            touched.feedback |= t.feedback;
            touched.rebinds |= t.rebinds;
            report.push((ns.clone(), counts));
            marker.insert(ns.clone(), Value::String(head.clone()));
        }
        stage_judgment(repo, spec, &target, touched)?;
        if target_ref == LOCAL_REF {
            repo.spec_set_json(spec, &marker_path, &Value::Object(marker.clone()))
                .map_err(|e| AsdError::Other(format!("stage {marker_path}: {e}")))?;
        }
        Ok((report, target, touched))
    })();
    let (report, target, touched) = match staged {
        Ok(staged) => staged,
        Err(e) => {
            let _ = repo.discard_speculation(spec);
            return Err(e);
        }
    };
    let names: Vec<&str> = report.iter().map(|(ns, _)| ns.as_str()).collect();
    let opts = CommitOptions::new(
        "asd",
        IntentCategory::Migrate,
        format!("fold judgment from namespace(s) {}", names.join(", ")),
    );
    repo.commit_speculation(spec, opts)
        .map_err(|e| AsdError::Other(format!("commit the fold: {e}")))?;
    refresh_caches(fts, &target, touched, target_ref);
    Ok(report)
}

/// Bring a store opened read-write into place: rehome it before `init`, then
/// (after `init`) fold other namespaces in. See the module docs.
pub(crate) fn rehome_before_init(
    repo: &Repository,
    identity: &StoreIdentity,
    report: &mut LayoutReport,
) -> Result<()> {
    report.rehomed_from = rehome(repo, identity)?;
    Ok(())
}

pub(crate) fn fold_after_init(
    repo: &Repository,
    identity: &StoreIdentity,
    fts: Option<&SearchFtsDb>,
    report: &mut LayoutReport,
) -> Result<()> {
    report.folded = fold_other_namespaces(repo, identity, LOCAL_REF, fts)?;
    Ok(())
}
