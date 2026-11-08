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
use crate::judgment_merge::{
    EDGE_EVIDENCE, EFFECT_EVIDENCE, EFFECTS_DECLARED, FEEDBACK, FoldCounts, JudgmentTrees, KINDS,
    LEDGER, REBINDS, RecordKind, Touched, fold,
};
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
pub const JUDGMENT_DIRS: &[&str] = &[
    "ledger",
    "ledger-idx",
    "feedback",
    "rebinds",
    "effects-declared",
    "evidence",
    "edge-evidence",
    "judged-symbols",
    "store",
];

/// The judgment subtrees an older binary reads at the same path: copied by
/// object id between the two layouts.
const GRAFTED_DIRS: &[&str] = &["ledger", "ledger-idx", "feedback", "rebinds"];

/// How a tree holds its judgment.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Layout {
    /// The judgment ref (Plan W): one subtree per kind.
    Split,
    /// `main` as releases before Plan W wrote it: declarations and evidence
    /// inside each `effects/<sid>` record, edge evidence under `index/`.
    Legacy,
}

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

/// Where edge evidence is for a caller naming `ref_name`: the ref, and the
/// root under it. The judgment ref's `edge-evidence/` in a split store,
/// `index/edge-evidence/` on the ref itself otherwise.
pub fn edge_evidence_root<'a>(repo: &Repository, ref_name: &'a str) -> (&'a str, String) {
    let judgment = judgment_ref(repo, ref_name);
    if judgment == ref_name {
        (ref_name, paths::legacy_edge_evidence_root())
    } else {
        (judgment, paths::edge_evidence_root())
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
                "asd: split this store's judgment (ledger, feedback, rebinds, declared \
                 effects, evidence) onto its own ref, `judgment`; the index stays on `main`, \
                 marked local-only."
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
            for dir in GRAFTED_DIRS {
                if let Ok(obj) = repo.get(local, &dir_path(dir)) {
                    scratch.spec_set(spec, &dir_path(dir), &obj)?;
                }
            }
            if let Ok(obj) = repo.get(local, &paths::legacy_edge_evidence_root()) {
                scratch.spec_set(spec, &paths::edge_evidence_root(), &obj)?;
            }
            let effects = read_seed(repo, local, &format!("{}/effects", paths::ASD_ROOT))?;
            let (declared, evidence) = legacy_effect_judgment(&effects);
            for (kind, tree) in [(EFFECTS_DECLARED, declared), (EFFECT_EVIDENCE, evidence)] {
                if !tree.is_empty() {
                    scratch.spec_set_json(spec, &kind.path(), &Value::Object(tree))?;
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

/// Delete the judgment subtrees from the local ref, in one commit. Effects
/// records stay: they are the index's, with the judgment laid over them.
fn drop_judgment_from_local(repo: &Repository) -> Result<()> {
    let present: Vec<String> = GRAFTED_DIRS
        .iter()
        .map(|d| dir_path(d))
        .chain([paths::legacy_edge_evidence_root()])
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

/// The effects judgment in a legacy `effects/` subtree, as the two
/// judgment subtrees: `(effects-declared, evidence)`. Records written before
/// Plan W carry no time for a declaration; it gets `UNIX_EPOCH`, so any
/// declaration made since wins.
pub(crate) fn legacy_effect_judgment(
    effects: &Map<String, Value>,
) -> (Map<String, Value>, Map<String, Value>) {
    let mut declared = Map::new();
    let mut evidence = Map::new();
    for (sid, v) in effects {
        let Ok(decl) = serde_json::from_value::<crate::schema::EffectDecl>(v.clone()) else {
            continue;
        };
        let j = crate::effects::judgment_of(
            &decl,
            crate::effects::Provenance::Legacy,
            chrono::DateTime::<chrono::Utc>::UNIX_EPOCH,
        );
        if let Some(d) = j.declared.and_then(|d| serde_json::to_value(d).ok()) {
            declared.insert(sid.clone(), d);
        }
        if let Some(e) = j.evidence.and_then(|e| serde_json::to_value(e).ok()) {
            evidence.insert(sid.clone(), e);
        }
    }
    (declared, evidence)
}

/// The judgment subtrees of `kinds` in the tree at `at` (a ref or commit
/// id), read from either layout.
pub(crate) fn read_judgment(
    repo: &Repository,
    at: &str,
    layout: Layout,
    kinds: &[RecordKind],
) -> Result<JudgmentTrees> {
    let mut trees = JudgmentTrees::default();
    let mut legacy_effects = None;
    for kind in kinds {
        let tree = match (layout, kind.name) {
            (Layout::Legacy, "effects-declared" | "evidence") => {
                if legacy_effects.is_none() {
                    let effects = read_seed(repo, at, &format!("{}/effects", paths::ASD_ROOT))?;
                    legacy_effects = Some(legacy_effect_judgment(&effects));
                }
                let (declared, evidence) = legacy_effects.as_ref().expect("just read");
                if kind.name == "evidence" {
                    evidence.clone()
                } else {
                    declared.clone()
                }
            }
            (Layout::Legacy, "edge-evidence") => {
                read_seed(repo, at, &paths::legacy_edge_evidence_root())?
            }
            _ => read_seed(repo, at, &kind.path())?,
        };
        *trees.tree_mut(kind) = tree;
    }
    if kinds.iter().any(|k| k.name == LEDGER.name) {
        trees.ledger_idx = read_seed(repo, at, &paths::ledger_index_root())?;
    }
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

/// Fold `sources` (read for `kinds`) into the judgment ref, three-way
/// against `base` when given, in one commit. Returns what each changed.
pub(crate) fn fold_into_judgment(
    repo: &Repository,
    sources: &[JudgmentTrees],
    base: Option<&JudgmentTrees>,
    kinds: &[RecordKind],
    message: &str,
    fts: Option<&SearchFtsDb>,
) -> Result<Vec<FoldCounts>> {
    let target_ref = judgment_ref(repo, LOCAL_REF);
    let (spec, fork) = speculate_at_head(repo, target_ref, "asd-fold")?;
    let staged = (|| -> Result<(Vec<FoldCounts>, JudgmentTrees, Touched)> {
        let mut target = read_judgment(repo, &fork, Layout::Split, kinds)?;
        let mut touched = Touched::default();
        let mut counts = Vec::new();
        for source in sources {
            let (c, t) = fold(&mut target, source, base);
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

    let sources = todo
        .iter()
        .map(|(_, r, head)| read_judgment(r, head, Layout::Legacy, KINDS))
        .collect::<Result<Vec<_>>>()?;
    let names: Vec<&str> = todo.iter().map(|(ns, _, _)| ns.as_str()).collect();
    let counts = fold_into_judgment(
        repo,
        &sources,
        None,
        KINDS,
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

fn effects_root() -> String {
    format!("{}/effects", paths::ASD_ROOT)
}

/// Where the compatibility ref keeps each kind it shares with the judgment
/// ref by object id: `(judgment path, compatibility path)`.
fn grafted_paths() -> Vec<(String, String)> {
    GRAFTED_DIRS
        .iter()
        .map(|d| (dir_path(d), dir_path(d)))
        .chain([(
            paths::edge_evidence_root(),
            paths::legacy_edge_evidence_root(),
        )])
        .collect()
}

/// The SQLite key holding the compatibility ref's commit whose effects were
/// last read back for judgment.
fn effects_checked_key(identity: &StoreIdentity) -> String {
    format!(
        "compat_effects_checked:{}",
        identity.directory_namespace.as_str()
    )
}

/// Symbols whose effects record differs between the tree at `old` (when it
/// is still there) and `new`, by subtree id; every symbol at `new` without
/// `old`.
fn changed_symbols(
    repo: &Repository,
    old: Option<&str>,
    new: &str,
    path: &str,
) -> std::collections::BTreeSet<String> {
    let new_ids = child_ids(repo, new, path);
    let old_ids = old.map(|o| child_ids(repo, o, path)).unwrap_or_default();
    new_ids
        .iter()
        .filter(|(sid, id)| old_ids.get(*sid) != Some(id))
        .map(|(sid, _)| sid.clone())
        .chain(
            old_ids
                .keys()
                .filter(|sid| !new_ids.contains_key(*sid))
                .cloned(),
        )
        .collect()
}

/// Keep the compatibility ref in step with `judgment`: fold in what an older
/// binary wrote there since the last sync, then copy `judgment` back onto it.
/// See the module docs. Returns what was folded in, when anything was.
///
/// Effects judgment is read back from the compatibility ref's `effects/`
/// records only for the symbols whose record changed since the last check
/// (remembered in SQLite, so a check writes no commit), and only ever adds
/// or updates: a record an older binary wrote can't always say whether an
/// unstamped effect list was declared ([`crate::effects::Provenance`]).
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
    let grafted = grafted_paths();

    // What changed on each side?
    let effects_key = effects_checked_key(identity);
    let effects_checked = fts
        .and_then(|f| f.meta_get(&effects_key))
        .filter(|c| compat.get(c, "/").is_ok());
    let effects_changed: std::collections::BTreeSet<String> = match fts {
        Some(_)
            if subtree_id(&compat, &compat_head, &effects_root())
                == effects_checked
                    .as_deref()
                    .and_then(|c| subtree_id(&compat, c, &effects_root())) =>
        {
            Default::default()
        }
        Some(_) => changed_symbols(
            &compat,
            effects_checked.as_deref(),
            &compat_head,
            &effects_root(),
        ),
        None => Default::default(),
    };
    let plain_written = match &base_commit {
        Some(base) => grafted
            .iter()
            .any(|(j, c)| subtree_id(&compat, &compat_head, c) != subtree_id(repo, base, j)),
        None => true,
    };
    let differs = |judgment_at: &str| {
        grafted
            .iter()
            .any(|(j, c)| subtree_id(&compat, &compat_head, c) != subtree_id(repo, judgment_at, j))
    };
    let judgment_effects_moved = |judgment_at: &str| match &base_commit {
        Some(base) => [EFFECTS_DECLARED, EFFECT_EVIDENCE]
            .iter()
            .any(|k| subtree_id(repo, base, &k.path()) != subtree_id(repo, judgment_at, &k.path())),
        None => true,
    };
    if !differs(&judgment_head)
        && effects_changed.is_empty()
        && !judgment_effects_moved(&judgment_head)
    {
        return Ok(None);
    }

    // Fold in what older binaries wrote.
    let mut folded = FoldCounts::default();
    if plain_written && differs(&judgment_head) {
        let kinds = [LEDGER, FEEDBACK, REBINDS, EDGE_EVIDENCE];
        let base = match &base_commit {
            Some(c) => Some(read_judgment(repo, c, Layout::Split, &kinds)?),
            None => None,
        };
        let source = read_judgment(&compat, &compat_head, Layout::Legacy, &kinds)?;
        for c in fold_into_judgment(
            repo,
            &[source],
            base.as_ref(),
            &kinds,
            &format!(
                "fold in what older asd binaries wrote to namespace {}",
                identity.directory_namespace.as_str()
            ),
            fts,
        )? {
            folded.add(&c);
        }
    }
    if !effects_changed.is_empty() {
        // Only the changed records, two-way: adds and newer revisions.
        let mut records = Map::new();
        for sid in &effects_changed {
            if let Ok(v) = compat.get_json(&compat_head, &paths::effects_path(sid)) {
                records.insert(sid.clone(), v);
            }
        }
        let (declared, evidence) = legacy_effect_judgment(&records);
        let mut source = JudgmentTrees::default();
        *source.tree_mut(&EFFECTS_DECLARED) = declared;
        *source.tree_mut(&EFFECT_EVIDENCE) = evidence;
        for c in fold_into_judgment(
            repo,
            &[source],
            None,
            &[EFFECTS_DECLARED, EFFECT_EVIDENCE],
            &format!(
                "fold in effects older asd binaries declared in namespace {}",
                identity.directory_namespace.as_str()
            ),
            fts,
        )? {
            folded.add(&c);
        }
    }
    judgment_head = repo.head(JUDGMENT_REF)?.to_hex();

    // Copy judgment back onto the compatibility ref.
    let (spec, _fork) = speculate_at_head(&compat, LOCAL_REF, "asd-mirror")?;
    let staged = (|| -> Result<bool> {
        let mut changed = false;
        for (j, c) in &grafted {
            let theirs = subtree_id(&compat, &compat_head, c);
            match repo.get(&judgment_head, j) {
                Ok(obj) if Some(obj.id()) != theirs => {
                    compat.spec_set(spec, c, &obj)?;
                    changed = true;
                }
                Ok(_) => {}
                Err(_) if theirs.is_some() => {
                    compat.spec_delete(spec, c)?;
                    changed = true;
                }
                Err(_) => {}
            }
        }
        // Effects: lay the judgment over the records of the symbols whose
        // judgment moved since the last sync (all of them, the first time).
        let mut sids = std::collections::BTreeSet::new();
        for kind in [EFFECTS_DECLARED, EFFECT_EVIDENCE] {
            sids.extend(changed_symbols(
                repo,
                base_commit.as_deref(),
                &judgment_head,
                &kind.path(),
            ));
        }
        sids.extend(effects_changed.iter().cloned());
        for sid in sids {
            let read = |path: String| repo.get_json(&judgment_head, &path).ok();
            let judgment = crate::effects::EffectJudgment {
                declared: read(paths::effects_declared_path(&sid))
                    .and_then(|v| serde_json::from_value(v).ok()),
                evidence: read(paths::effect_evidence_path(&sid))
                    .and_then(|v| serde_json::from_value(v).ok()),
            };
            if judgment.declared.is_none() && judgment.evidence.is_none() {
                continue;
            }
            let theirs: Option<crate::schema::EffectDecl> = compat
                .get_json(&compat_head, &paths::effects_path(&sid))
                .ok()
                .and_then(|v| serde_json::from_value(v).ok());
            let Some(merged) = crate::effects::overlay(&sid, theirs.clone(), &judgment) else {
                continue;
            };
            let merged = serde_json::to_value(&merged)?;
            if theirs.as_ref().and_then(|t| serde_json::to_value(t).ok()) != Some(merged.clone()) {
                compat.spec_set_json(spec, &paths::effects_path(&sid), &merged)?;
                changed = true;
            }
        }
        let marker = json!({ "judgment": judgment_head });
        if compat.get_json(&compat_head, &judgment_mirror_path()).ok() != Some(marker.clone()) {
            compat.spec_set_json(spec, &judgment_mirror_path(), &marker)?;
            changed = true;
        }
        Ok(changed)
    })();
    match staged {
        Ok(true) => {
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
        }
        Ok(false) => {
            let _ = compat.discard_speculation(spec);
        }
        Err(e) => {
            let _ = compat.discard_speculation(spec);
            return Err(e);
        }
    }
    if let Some(fts) = fts
        && let Ok(head) = compat.head(LOCAL_REF)
    {
        let _ = fts.meta_set(&effects_key, &head.to_hex());
    }
    Ok(folded.changed().then_some(folded))
}

/// Fold effects judgment read from records written outside this build (a
/// hydrated sidecar) into the judgment ref: two-way, adds and newer
/// revisions only.
pub(crate) fn fold_effect_records(
    repo: &Repository,
    records: &Map<String, Value>,
    fts: Option<&SearchFtsDb>,
) -> Result<()> {
    if !has_judgment_ref(repo) || records.is_empty() {
        return Ok(());
    }
    let (declared, evidence) = legacy_effect_judgment(records);
    if declared.is_empty() && evidence.is_empty() {
        return Ok(());
    }
    let mut source = JudgmentTrees::default();
    *source.tree_mut(&EFFECTS_DECLARED) = declared;
    *source.tree_mut(&EFFECT_EVIDENCE) = evidence;
    fold_into_judgment(
        repo,
        &[source],
        None,
        &[EFFECTS_DECLARED, EFFECT_EVIDENCE],
        "fold in effects judgment from the sidecar",
        fts,
    )?;
    Ok(())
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
        Ok(created) => {
            report.split = created;
            // The split read the effects judgment from the records as they
            // are: nothing to read back from them until they change.
            if created
                && let Some(fts) = fts
                && let Ok(head) = compat_repo(repo, identity).head(LOCAL_REF)
            {
                let _ = fts.meta_set(&effects_checked_key(identity), &head.to_hex());
            }
            // Record what each judged symbol is (t-004).
            if created && let Err(e) = crate::judged::refresh_from_index(repo, LOCAL_REF) {
                eprintln!("asd: judged-symbol table not filled (non-fatal): {e}");
            }
        }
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
