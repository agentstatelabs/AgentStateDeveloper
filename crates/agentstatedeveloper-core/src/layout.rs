//! Where a store keeps what, and bringing older stores into place
//! (DESIGN.md Plan W).
//!
//! # Two refs
//!
//! A store holds two refs in its namespace:
//!
//! - **`judgment`** holds what no re-index can reproduce: the ledger and its
//!   `ledger-idx`, rebinds and feedback. It is the ref a hub will sync. Its
//!   history starts at the split, so its first push is small.
//! - **`main`**, the local ref, holds everything regenerable: the index,
//!   code, scratch, traces and meta. It keeps the store's whole history, and
//!   is marked local-only (`/_meta/local_only`), so ASG sync never pushes
//!   it.
//!
//! Callers keep naming `main` (`Engine::ref_name`); code that reads or writes
//! judgment asks [`judgment_ref`] where it lives. In a store that hasn't
//! been split (opened read-only, or by an older build) that is `main` itself.
//!
//! # Bringing an older store into place
//!
//! Opening a store read-write, once:
//!
//! - **Rehome** (t-001). When the namespace the store's id gives it has
//!   nothing yet, its `main` points at the directory namespace's `main`: the
//!   same commit, so the whole history moves without copying anything.
//! - **Split** (t-002). The `judgment` ref is created from the judgment in
//!   `main`, as a new root commit, and `main` is marked local-only. A store
//!   that moved namespace drops its copy of the judgment from `main`.
//! - **Fold.** Judgment in every other namespace (the legacy `default`, a
//!   renamed directory's) is folded into `judgment` by
//!   [`crate::judgment_merge`]: the newer revision of each record stands and
//!   nothing is deleted. A namespace is folded again only when its `main`
//!   has moved.
//!
//! # Older binaries
//!
//! Releases before the split (asd 1.4.x, still run by git hooks and agents
//! until they upgrade) read and write everything on `main` of the directory
//! namespace: the *compatibility ref*. On every read-write open,
//! [`sync_compat`] keeps it in step with `judgment`:
//!
//! - what an older binary wrote there since the last open is folded into
//!   `judgment`, three-way against the copy both last agreed on, so its
//!   deletions and moves carry over too;
//! - then `judgment` is copied back onto it, by object id (no
//!   re-serialization), so an older binary's `conclusions export` never
//!   drops what this build wrote.
//!
//! The copy both last agreed on is recorded on the compatibility ref at
//! [`judgment_mirror_path`].

use agentstategraph::{CommitOptions, RepoError, Repository, SpecHandle};
use agentstategraph_core::{IntentCategory, Namespace};
use serde_json::{Map, Value, json};

use crate::error::{AsdError, Result};
use crate::judgment_merge::{FoldCounts, JudgmentTrees, KINDS, Touched, fold};
use crate::paths;
use crate::search_fts::SearchFtsDb;
use crate::store_id::StoreIdentity;
use crate::subtree::{read_seed, speculate_at_head};

/// The local ref: the index, scratch and everything else regenerable.
pub const LOCAL_REF: &str = "main";

/// The judgment ref: what no re-index can reproduce, and what a hub syncs.
pub const JUDGMENT_REF: &str = "judgment";

/// The store layout this build writes, recorded on the judgment ref.
pub const LAYOUT_VERSION: u32 = 2;

/// Namespaces the store makes for itself and removes again; never folded.
pub const SCRATCH_NAMESPACE_PREFIX: &str = "asd-tmp-";

/// The subtrees under `/asd/v1` that live on the judgment ref.
pub const JUDGMENT_DIRS: &[&str] = &["ledger", "ledger-idx", "feedback", "rebinds", "store"];

/// The judgment subtrees kept in step with the compatibility ref: those an
/// older binary reads.
const MIRRORED_DIRS: &[&str] = &["ledger", "ledger-idx", "feedback", "rebinds"];

/// Who the judgment ref belongs to and its layout, on the judgment ref.
pub fn store_meta_path() -> String {
    format!("{}/store", paths::ASD_ROOT)
}

/// Each folded namespace's `main` head at its last fold, on the local ref.
pub fn folded_namespaces_path() -> String {
    format!("{}/meta/folded-namespaces", paths::ASD_ROOT)
}

/// The `judgment` commit last copied onto the compatibility ref, on it.
pub fn judgment_mirror_path() -> String {
    format!("{}/meta/judgment-mirror", paths::ASD_ROOT)
}

fn dir_path(dir: &str) -> String {
    format!("{}/{dir}", paths::ASD_ROOT)
}

/// Whether the store has been split into a judgment and a local ref.
pub fn has_judgment_ref(repo: &Repository) -> bool {
    repo.head(JUDGMENT_REF).is_ok()
}

/// The ref judgment lives on, for a caller naming `ref_name`: the judgment
/// ref when the caller names the local ref of a split store, else `ref_name`
/// itself (an unsplit store, or another ref a test or tool names).
pub fn judgment_ref<'a>(repo: &Repository, ref_name: &'a str) -> &'a str {
    if ref_name == LOCAL_REF && has_judgment_ref(repo) {
        JUDGMENT_REF
    } else {
        ref_name
    }
}

/// Whether `path` is judgment: under one of [`JUDGMENT_DIRS`].
pub fn is_judgment_path(path: &str) -> bool {
    let Some(rest) = path.strip_prefix(paths::ASD_ROOT) else {
        return false;
    };
    let rest = rest.trim_start_matches('/');
    let first = rest.split('/').next().unwrap_or("");
    JUDGMENT_DIRS.contains(&first)
}

fn other(e: impl std::fmt::Display) -> AsdError {
    AsdError::Other(e.to_string())
}

/// What opening a store did to bring it into place.
#[derive(Debug, Clone, Default)]
pub struct LayoutReport {
    /// The namespace the store was moved out of, when it was.
    pub rehomed_from: Option<String>,
    /// Whether this open created the judgment ref.
    pub split: bool,
    /// Each namespace whose judgment was folded in, with what it changed.
    pub folded: Vec<(String, FoldCounts)>,
    /// What was folded in from the compatibility ref: an older binary's
    /// writes.
    pub from_older_binary: Option<FoldCounts>,
}

impl LayoutReport {
    /// One line per change, for stderr. Empty when nothing changed.
    pub fn notices(&self, identity: Option<&StoreIdentity>) -> Vec<String> {
        let mut out = Vec::new();
        if let (Some(from), Some(identity)) = (&self.rehomed_from, identity) {
            out.push(format!(
                "asd: moved this store from namespace {from} to {} (store id {}). \
                 {from} is kept for older asd binaries.",
                identity.namespace.as_str(),
                identity.store_id
            ));
        }
        if self.split {
            out.push(
                "asd: split this store's judgment (ledger, feedback, rebinds) onto its own \
                 ref, `judgment`; the index stays on `main`, marked local-only."
                    .to_string(),
            );
        }
        for (ns, c) in &self.folded {
            if c.changed() {
                out.push(format!(
                    "asd: folded judgment from namespace {ns}: {}.",
                    c.summary()
                ));
            }
        }
        if let Some(c) = &self.from_older_binary
            && c.changed()
        {
            out.push(format!(
                "asd: folded in what an older asd wrote since the last open: {}.",
                c.summary()
            ));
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

/// Create the judgment ref from the judgment on `main`, as a new root
/// commit, and mark `main` local-only. Returns whether this call created it.
/// A store that moved namespace (`identity.is_rehomed()`) then drops its
/// copy of the judgment from `main`; one that didn't keeps it, because its
/// `main` is also the compatibility ref.
pub(crate) fn split(repo: &Repository, identity: Option<&StoreIdentity>) -> Result<bool> {
    let created = if has_judgment_ref(repo) {
        false
    } else {
        let local = repo.head(LOCAL_REF)?;
        // A new store's `main` is its root commit and nothing else: the
        // judgment ref starts there too. An older store's `main` carries its
        // whole history, which the judgment ref must not, so it gets a root
        // of its own.
        let new_store = repo.log(LOCAL_REF, 2)?.len() == 1;
        let root = if new_store {
            local
        } else {
            judgment_root(repo, &local.to_hex(), identity)?
        };
        let created = match repo.branch(JUDGMENT_REF, &root.to_hex()) {
            Ok(_) => true,
            // Another process split it first.
            Err(RepoError::BranchAlreadyExists(_)) => false,
            Err(e) => return Err(e.into()),
        };
        if created && new_store {
            repo.set_json(
                JUDGMENT_REF,
                &store_meta_path(),
                &store_meta(identity),
                CommitOptions::new("asd", IntentCategory::Migrate, "create the judgment ref"),
            )?;
        }
        created
    };
    if !repo.is_local_only(LOCAL_REF)? {
        repo.set_local_only(LOCAL_REF, true)?;
    }
    if created && let Some(identity) = identity {
        let judgment = repo.head(JUDGMENT_REF)?.to_hex();
        if identity.is_rehomed() {
            drop_judgment_from_local(repo)?;
        }
        // Whatever the compatibility ref holds now is what `judgment` was
        // made from (or, rehomed, its source): the base for the next sync.
        let compat = compat_repo(repo, identity);
        if compat.head(LOCAL_REF).is_ok() {
            compat.set_json(
                LOCAL_REF,
                &judgment_mirror_path(),
                &json!({ "judgment": judgment }),
                CommitOptions::new(
                    "asd",
                    IntentCategory::Migrate,
                    "record the judgment ref this namespace mirrors",
                ),
            )?;
        }
    }
    Ok(created)
}

/// What the judgment ref records about its store.
fn store_meta(identity: Option<&StoreIdentity>) -> Value {
    json!({
        "store_id": identity.map(|i| i.store_id.clone()),
        "layout": LAYOUT_VERSION,
    })
}

/// A new root commit holding the judgment on the tree at `local`, built in a
/// scratch namespace (ASG makes root commits only by `init`), which is
/// removed again. The subtrees are copied by object id.
fn judgment_root(
    repo: &Repository,
    local: &str,
    identity: Option<&StoreIdentity>,
) -> Result<agentstategraph_core::ObjectId> {
    let suffix = &uuid::Uuid::new_v4().simple().to_string()[..12];
    let scratch_ns =
        Namespace::new(format!("{SCRATCH_NAMESPACE_PREFIX}{suffix}")).map_err(other)?;
    let scratch = repo.fork_namespace(scratch_ns.clone());
    let built = (|| -> Result<agentstategraph_core::ObjectId> {
        scratch.init()?;
        let spec = scratch.speculate(LOCAL_REF, Some("asd-split".into()))?;
        let staged = (|| -> Result<()> {
            for dir in JUDGMENT_DIRS {
                if let Ok(obj) = repo.get(local, &dir_path(dir)) {
                    scratch.spec_set(spec, &dir_path(dir), &obj)?;
                }
            }
            scratch.spec_set_json(spec, &store_meta_path(), &store_meta(identity))?;
            Ok(())
        })();
        if let Err(e) = staged {
            let _ = scratch.discard_speculation(spec);
            return Err(e);
        }
        Ok(scratch.commit_speculation(
            spec,
            CommitOptions::new(
                "asd",
                IntentCategory::Migrate,
                "create the judgment ref from main",
            ),
        )?)
    })();
    let _ = repo.delete_namespace(scratch_ns.as_str());
    built
}

/// Delete the judgment subtrees from the local ref, in one commit.
fn drop_judgment_from_local(repo: &Repository) -> Result<()> {
    let present: Vec<String> = JUDGMENT_DIRS
        .iter()
        .map(|d| dir_path(d))
        .filter(|p| repo.get(LOCAL_REF, p).is_ok())
        .collect();
    if present.is_empty() {
        return Ok(());
    }
    let spec = repo.speculate(LOCAL_REF, Some("asd-split".into()))?;
    for p in &present {
        if let Err(e) = repo.spec_delete(spec, p) {
            let _ = repo.discard_speculation(spec);
            return Err(e.into());
        }
    }
    repo.commit_speculation(
        spec,
        CommitOptions::new(
            "asd",
            IntentCategory::Migrate,
            "judgment now lives on the judgment ref",
        ),
    )?;
    Ok(())
}

/// The repository handle for the compatibility ref's namespace.
fn compat_repo(repo: &Repository, identity: &StoreIdentity) -> Repository {
    repo.fork_namespace(identity.directory_namespace.clone())
}

/// The judgment subtrees of the tree at `at` (a ref or commit id).
pub(crate) fn read_judgment(repo: &Repository, at: &str) -> Result<JudgmentTrees> {
    let mut trees = JudgmentTrees::default();
    for kind in KINDS {
        *trees.tree_mut(kind) = read_seed(repo, at, &kind.path())?;
    }
    trees.ledger_idx = read_seed(repo, at, &paths::ledger_index_root())?;
    Ok(trees)
}

/// Stage the judgment subtrees a fold changed onto `spec`.
pub(crate) fn stage_judgment(
    repo: &Repository,
    spec: SpecHandle,
    trees: &JudgmentTrees,
    touched: &Touched,
) -> Result<()> {
    let empty = Map::new();
    for kind in KINDS {
        if touched.has(kind) {
            let map = trees.get(kind).unwrap_or(&empty);
            repo.spec_set_json(spec, &kind.path(), &Value::Object(map.clone()))
                .map_err(|e| AsdError::Other(format!("stage {}: {e}", kind.path())))?;
        }
    }
    if touched.ledger_idx {
        repo.spec_set_json(
            spec,
            &paths::ledger_index_root(),
            &Value::Object(trees.ledger_idx.clone()),
        )
        .map_err(|e| AsdError::Other(format!("stage ledger-idx: {e}")))?;
    }
    Ok(())
}

/// Bring the ledger and feedback caches up to date with a folded tree. The
/// caches only add and replace rows, so this upserts everything the tree
/// holds.
pub(crate) fn refresh_caches(
    fts: Option<&SearchFtsDb>,
    trees: &JudgmentTrees,
    touched: &Touched,
    ref_name: &str,
) {
    use crate::judgment_merge::{FEEDBACK, LEDGER};
    let Some(fts) = fts else {
        return;
    };
    let empty = Map::new();
    let two_level = |map: &Map<String, Value>| -> Vec<Value> {
        map.values()
            .filter_map(Value::as_object)
            .flat_map(|per| per.values().cloned())
            .collect()
    };
    if touched.has(&LEDGER) {
        for v in two_level(trees.get(&LEDGER).unwrap_or(&empty)) {
            if let Ok(entry) = serde_json::from_value::<crate::schema::LedgerEntry>(v) {
                let _ = fts.upsert_ledger_entry(&entry, ref_name);
            }
        }
    }
    if touched.has(&FEEDBACK) {
        let entries: Vec<crate::schema::FeedbackEntry> =
            two_level(trees.get(&FEEDBACK).unwrap_or(&empty))
                .into_iter()
                .filter_map(|v| serde_json::from_value(v).ok())
                .collect();
        let _ = fts.sync_feedback_entries(&entries);
    }
}

/// Fold `source` (at `source_at`) into the judgment ref, three-way against
/// `base` when given, in one commit. Returns what changed.
fn fold_into_judgment(
    repo: &Repository,
    sources: &[(&Repository, &str)],
    base: Option<&JudgmentTrees>,
    message: &str,
    fts: Option<&SearchFtsDb>,
) -> Result<Vec<FoldCounts>> {
    let target_ref = judgment_ref(repo, LOCAL_REF);
    let (spec, fork) = speculate_at_head(repo, target_ref, "asd-fold")?;
    let staged = (|| -> Result<(Vec<FoldCounts>, JudgmentTrees, Touched)> {
        let mut target = read_judgment(repo, &fork)?;
        let mut touched = Touched::default();
        let mut counts = Vec::new();
        for (source_repo, at) in sources {
            let source = read_judgment(source_repo, at)?;
            let (c, t) = fold(&mut target, &source, base);
            touched.add(&t);
            counts.push(c);
        }
        stage_judgment(repo, spec, &target, &touched)?;
        Ok((counts, target, touched))
    })();
    let (counts, target, touched) = match staged {
        Ok(staged) => staged,
        Err(e) => {
            let _ = repo.discard_speculation(spec);
            return Err(e);
        }
    };
    if !touched.any() {
        let _ = repo.discard_speculation(spec);
        return Ok(counts);
    }
    repo.commit_speculation(
        spec,
        CommitOptions::new("asd", IntentCategory::Migrate, message),
    )
    .map_err(|e| AsdError::Other(format!("commit the fold: {e}")))?;
    refresh_caches(fts, &target, &touched, target_ref);
    Ok(counts)
}

/// Fold every other namespace's judgment into the store, skipping those
/// whose `main` hasn't moved since their last fold. The directory namespace
/// is the compatibility ref's, kept in step by [`sync_compat`] instead.
pub(crate) fn fold_other_namespaces(
    repo: &Repository,
    identity: &StoreIdentity,
    fts: Option<&SearchFtsDb>,
) -> Result<Vec<(String, FoldCounts)>> {
    let marker_path = folded_namespaces_path();
    let mut marker = match repo.get_json(LOCAL_REF, &marker_path) {
        Ok(Value::Object(m)) => m,
        _ => Map::new(),
    };

    let mut todo = Vec::new();
    for ns in repo.list_namespaces()? {
        if ns == identity.namespace
            || ns == identity.directory_namespace
            || ns.as_str().starts_with(SCRATCH_NAMESPACE_PREFIX)
        {
            continue;
        }
        let other_ns = repo.fork_namespace(ns.clone());
        let Ok(head) = other_ns.head(LOCAL_REF) else {
            continue;
        };
        let head = head.to_hex();
        if marker.get(ns.as_str()).and_then(Value::as_str) == Some(head.as_str()) {
            continue;
        }
        todo.push((ns.as_str().to_string(), other_ns, head));
    }
    if todo.is_empty() {
        return Ok(Vec::new());
    }

    let sources: Vec<(&Repository, &str)> =
        todo.iter().map(|(_, r, head)| (r, head.as_str())).collect();
    let names: Vec<&str> = todo.iter().map(|(ns, _, _)| ns.as_str()).collect();
    let counts = fold_into_judgment(
        repo,
        &sources,
        None,
        &format!("fold judgment from namespace(s) {}", names.join(", ")),
        fts,
    )?;
    for (ns, _, head) in &todo {
        marker.insert(ns.clone(), Value::String(head.clone()));
    }
    repo.set_json(
        LOCAL_REF,
        &marker_path,
        &Value::Object(marker),
        CommitOptions::new(
            "asd",
            IntentCategory::Migrate,
            format!("record the fold of namespace(s) {}", names.join(", ")),
        ),
    )?;
    Ok(todo.into_iter().map(|(ns, _, _)| ns).zip(counts).collect())
}

/// The object id of `path` in the tree at `at`, if it exists.
fn subtree_id(repo: &Repository, at: &str, path: &str) -> Option<agentstategraph_core::ObjectId> {
    repo.get(at, path).ok().map(|o| o.id())
}

/// Keep the compatibility ref in step with `judgment`: fold in what an older
/// binary wrote there since the last sync, then copy `judgment` back onto it.
/// See the module docs. Returns what was folded in, when anything was.
pub(crate) fn sync_compat(
    repo: &Repository,
    identity: &StoreIdentity,
    fts: Option<&SearchFtsDb>,
) -> Result<Option<FoldCounts>> {
    if !has_judgment_ref(repo) {
        return Ok(None);
    }
    let compat = compat_repo(repo, identity);
    let Ok(compat_head) = compat.head(LOCAL_REF) else {
        return Ok(None);
    };
    let compat_head = compat_head.to_hex();
    let base_commit = compat
        .get_json(&compat_head, &judgment_mirror_path())
        .ok()
        .and_then(|m| m.get("judgment")?.as_str().map(str::to_string))
        // A base that GC has taken can't serve as one.
        .filter(|c| repo.get(c, "/").is_ok());
    let mut judgment_head = repo.head(JUDGMENT_REF)?.to_hex();

    let differs = |judgment_at: &str| {
        MIRRORED_DIRS.iter().any(|d| {
            subtree_id(&compat, &compat_head, &dir_path(d))
                != subtree_id(repo, judgment_at, &dir_path(d))
        })
    };
    if !differs(&judgment_head) {
        return Ok(None);
    }

    // Did an older binary write since the last sync?
    let written_since = match &base_commit {
        Some(base) => MIRRORED_DIRS.iter().any(|d| {
            subtree_id(&compat, &compat_head, &dir_path(d)) != subtree_id(repo, base, &dir_path(d))
        }),
        None => true,
    };
    let mut folded = None;
    if written_since {
        let base = match &base_commit {
            Some(c) => Some(read_judgment(repo, c)?),
            None => None,
        };
        let counts = fold_into_judgment(
            repo,
            &[(&compat, compat_head.as_str())],
            base.as_ref(),
            &format!(
                "fold in what older asd binaries wrote to namespace {}",
                identity.directory_namespace.as_str()
            ),
            fts,
        )?;
        folded = counts.into_iter().next();
        judgment_head = repo.head(JUDGMENT_REF)?.to_hex();
    }

    // Copy judgment back onto the compatibility ref.
    let (spec, _fork) = speculate_at_head(&compat, LOCAL_REF, "asd-mirror")?;
    let staged = (|| -> Result<()> {
        for d in MIRRORED_DIRS {
            let path = dir_path(d);
            match repo.get(&judgment_head, &path) {
                Ok(obj) => compat.spec_set(spec, &path, &obj)?,
                Err(_) => {
                    if compat.get(&compat_head, &path).is_ok() {
                        compat.spec_delete(spec, &path)?;
                    }
                }
            }
        }
        compat.spec_set_json(
            spec,
            &judgment_mirror_path(),
            &json!({ "judgment": judgment_head }),
        )?;
        Ok(())
    })();
    if let Err(e) = staged {
        let _ = compat.discard_speculation(spec);
        return Err(e);
    }
    compat.commit_speculation(
        spec,
        CommitOptions::new(
            "asd",
            IntentCategory::Migrate,
            "mirror the judgment ref for older asd binaries",
        ),
    )?;
    if let Some(fts) = fts {
        refresh_compat_ledger_cache(repo, &compat, &compat_head, &judgment_head, fts);
    }
    Ok(folded)
}

/// The child ids of the map node at `path`, or none.
fn child_ids(
    repo: &Repository,
    at: &str,
    path: &str,
) -> std::collections::BTreeMap<String, agentstategraph_core::ObjectId> {
    use agentstategraph_core::{Node, Object};
    match repo.get(at, path) {
        Ok(Object::Node(Node::Map(map))) => map,
        _ => Default::default(),
    }
}

/// Older binaries read a symbol's ledger from the ledger cache first, keyed
/// by the ref name `main`, which only ever gains rows. Give them the entries
/// the mirror just changed: those under each symbol whose subtree differs
/// between the compatibility ref before the mirror and `judgment`.
fn refresh_compat_ledger_cache(
    repo: &Repository,
    compat: &Repository,
    compat_before: &str,
    judgment_at: &str,
    fts: &SearchFtsDb,
) {
    let ledger = paths::ledger_root();
    let before = child_ids(compat, compat_before, &ledger);
    for (sid, id) in child_ids(repo, judgment_at, &ledger) {
        if before.get(&sid) == Some(&id) {
            continue;
        }
        let path = paths::ledger_symbol_path(&sid);
        let old = child_ids(compat, compat_before, &path);
        let Ok(Value::Object(entries)) = repo.get_tree(judgment_at, &path) else {
            continue;
        };
        let new_ids = child_ids(repo, judgment_at, &path);
        for (entry_id, v) in entries {
            if old.contains_key(&entry_id) && old.get(&entry_id) == new_ids.get(&entry_id) {
                continue;
            }
            if let Ok(entry) = serde_json::from_value::<crate::schema::LedgerEntry>(v) {
                let _ = fts.upsert_ledger_entry(&entry, LOCAL_REF);
            }
        }
    }
}

/// Bring a store opened read-write into place, after `init`: split it, fold
/// other namespaces in, and sync the compatibility ref. Failures past the
/// split are reported and left for the next open: they must not stop a
/// store opening.
pub(crate) fn settle_after_init(
    repo: &Repository,
    identity: &StoreIdentity,
    fts: Option<&SearchFtsDb>,
    report: &mut LayoutReport,
) {
    match split(repo, Some(identity)) {
        Ok(created) => report.split = created,
        Err(e) => {
            eprintln!(
                "asd: could not split this store's judgment onto its own ref (non-fatal): {e}"
            );
            return;
        }
    }
    match fold_other_namespaces(repo, identity, fts) {
        Ok(folded) => report.folded = folded,
        Err(e) => eprintln!("asd: could not fold judgment from other namespaces (non-fatal): {e}"),
    }
    match sync_compat(repo, identity, fts) {
        Ok(folded) => report.from_older_binary = folded,
        Err(e) => eprintln!(
            "asd: could not sync namespace {} for older asd binaries (non-fatal): {e}",
            identity.directory_namespace.as_str()
        ),
    }
}
