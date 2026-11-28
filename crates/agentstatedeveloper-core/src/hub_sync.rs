//! Syncing a store's judgment with a hub (DESIGN.md Plan W t-006).
//!
//! A store's judgment (its ledger, feedback, rebinds, declared effects and
//! evidence) lives on the `judgment` ref of the store's namespace, which is
//! the same on every clone of a repository (Plan W t-001). A hub keeps one
//! copy of it per repository; each machine pushes to it and pulls from it with
//! AgentStateGraph's sync, the way git does. The local ref, which holds the
//! index, is marked local-only and never leaves the machine.
//!
//! - **Remotes** are AgentStateGraph's named remotes, kept in the store (on a
//!   ref no sync moves), so each store has its own. A remote is a URL and a
//!   store name; its token is never in the store (see the CLI's keychain).
//!   A CTXone Hub serves ASD judgment at `<hub>/asd/sync/v1/<store>`, where
//!   `<store>` is `me` (the token's own) or the tenant's name.
//! - **Push** moves the hub's `judgment` forward to this store's. It's
//!   refused when the hub has moved since the last pull: pull first.
//! - **Pull** fetches the hub's `judgment` and merges it into this store's.
//!   A record both sides changed takes the newer revision, the rule
//!   [`crate::judgment_merge::fold`] applies everywhere else, and the merge
//!   keeps the hub's head as an ancestor, so the next push is a
//!   fast-forward. Two machines whose judgment began on its own (each store
//!   made its `judgment` ref when it split) join on their first pull.
//! - **The git sidecar** (Plan W t-007): with a remote, the hub is where
//!   judgment comes from. The hooks still export `.asd/conclusions` on
//!   commit, so judgment shows in git and in review, but stop importing it
//!   on merge and checkout. Without a remote, nothing changes
//!   ([`SyncMode`]).

use std::collections::{BTreeMap, HashSet};
use std::path::Path;

use agentstategraph::sync::{
    PullOutcome, Remote, RemoteConfig, SyncError, TransferError, tracking_ref,
};
use agentstategraph::{CommitOptions, RepoError, Repository};
use agentstategraph_core::{Conflict, IntentCategory, ObjectId};
use agentstategraph_storage::SqliteStorage;
use serde::Serialize;

use crate::engine::Engine;
use crate::error::{AsdError, Result};
use crate::judgment_merge::{FoldCounts, JudgmentTrees, KINDS, Touched, fold};
use crate::layout::{JUDGMENT_REF, LOCAL_REF, Layout, read_judgment, stage_judgment};
use crate::subtree::speculate_at_head;

/// The name `asd remote add` suggests, and the one a store with several
/// remotes uses when none is named.
pub const DEFAULT_REMOTE: &str = "hub";

/// The store that always means the token's own on a CTXone Hub.
pub const OWN_STORE: &str = "me";

/// Where a CTXone Hub serves ASD judgment, below its address.
pub const HUB_PATH: &str = "/asd";

/// Set by the git hooks when they run `asd` (`ASD_HOOK=post-merge`), so a
/// command can tell a hook from a person. Older binaries ignore it, so the
/// hooks keep working for a teammate who hasn't upgraded.
pub const HOOK_ENV: &str = "ASD_HOOK";

/// How a store's judgment travels between machines (Plan W t-007).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "mode", rename_all = "snake_case")]
pub enum SyncMode {
    /// Through a hub: the hooks pull and push it. `.asd/conclusions` is
    /// still exported on commit, for review in git, but not imported.
    Hub { remote: String, url: String },
    /// In git: `.asd/conclusions` is exported on commit and imported on
    /// merge and checkout.
    Git,
}

impl SyncMode {
    /// The mode of the store at `db_path`: [`SyncMode::Hub`] once it has a
    /// remote (the one [`choose_remote`] picks, or the first).
    pub fn of(db_path: &Path) -> SyncMode {
        let Ok(remotes) = remotes_at(db_path) else {
            return SyncMode::Git;
        };
        let chosen = match choose_remote(&remotes, None) {
            Ok(Some(r)) => Some(r),
            _ => remotes.into_iter().next(),
        };
        match chosen {
            Some((remote, config)) => SyncMode::Hub {
                remote,
                url: config.url,
            },
            None => SyncMode::Git,
        }
    }

    /// Whether the hooks import `.asd/conclusions`.
    pub fn imports_sidecar(&self) -> bool {
        matches!(self, SyncMode::Git)
    }

    /// One line for `asd init` and `asd status`.
    pub fn describe(&self) -> String {
        match self {
            SyncMode::Hub { remote, url } => format!(
                "syncs through hub `{remote}` ({url}): the hooks pull and push it; \
                 .asd/conclusions is still exported on commit, for review, but not imported"
            ),
            SyncMode::Git => "travels in git: .asd/conclusions is exported on commit and \
                 imported on merge and checkout (to sync through a hub instead: \
                 `asd remote add hub <url>`)"
                .to_string(),
        }
    }
}

/// How many commits [`status`] walks on each side before it stops counting.
const STATUS_WALK_LIMIT: usize = 100_000;

/// The base URL a remote keeps for a hub at `url`: `https://hub.example.com`
/// becomes `https://hub.example.com/asd`, where a CTXone Hub serves ASD
/// judgment. A URL that names a path already is kept as it is, so a sync
/// server mounted elsewhere still works.
pub fn hub_base_url(url: &str) -> Result<String> {
    let url = url.trim().trim_end_matches('/');
    let Some((scheme, rest)) = url.split_once("://") else {
        return Err(AsdError::Other(format!(
            "a hub's URL starts with https:// (or http://): {url:?}"
        )));
    };
    if scheme != "https" && scheme != "http" || rest.is_empty() {
        return Err(AsdError::Other(format!(
            "a hub's URL starts with https:// (or http://): {url:?}"
        )));
    }
    if rest.contains('?') || rest.contains('#') {
        return Err(AsdError::Other(format!(
            "a hub's URL has no query or fragment: {url:?}"
        )));
    }
    Ok(if rest.contains('/') {
        url.to_string()
    } else {
        format!("{url}{HUB_PATH}")
    })
}

/// The remotes of the store at `db_path`, read without opening an engine
/// (no migration, fold or cache work), so a hook can ask cheaply whether
/// there is anything to sync. A store that doesn't exist has none.
pub fn remotes_at(db_path: &Path) -> Result<BTreeMap<String, RemoteConfig>> {
    if !db_path.exists() {
        return Ok(BTreeMap::new());
    }
    let storage = SqliteStorage::open(db_path)?;
    Ok(Repository::new(Box::new(storage)).remotes()?)
}

/// The remote to use: the one named, or else the store's only remote, or
/// else [`DEFAULT_REMOTE`]. `None` when the store has no remote.
pub fn choose_remote(
    remotes: &BTreeMap<String, RemoteConfig>,
    name: Option<&str>,
) -> Result<Option<(String, RemoteConfig)>> {
    if let Some(name) = name {
        return match remotes.get(name) {
            Some(c) => Ok(Some((name.to_string(), c.clone()))),
            None => Err(AsdError::Other(format!(
                "no remote is named {name:?}{}",
                known(remotes)
            ))),
        };
    }
    match remotes.len() {
        0 => Ok(None),
        1 => Ok(remotes.iter().next().map(|(n, c)| (n.clone(), c.clone()))),
        _ => match remotes.get(DEFAULT_REMOTE) {
            Some(c) => Ok(Some((DEFAULT_REMOTE.to_string(), c.clone()))),
            None => Err(AsdError::Other(format!(
                "this store has several remotes; name one{}",
                known(remotes)
            ))),
        },
    }
}

fn known(remotes: &BTreeMap<String, RemoteConfig>) -> String {
    if remotes.is_empty() {
        " (it has none: `asd remote add`)".to_string()
    } else {
        format!(
            " (it has {})",
            remotes.keys().cloned().collect::<Vec<_>>().join(", ")
        )
    }
}

fn sync_error(e: SyncError) -> AsdError {
    AsdError::Other(e.to_string())
}

fn conflicts_of(e: &SyncError) -> Option<&[Conflict]> {
    match e {
        SyncError::Transfer(TransferError::Repo(RepoError::MergeConflicts(c))) => Some(c),
        _ => None,
    }
}

/// The store keeps its judgment on its own ref; one that hasn't split (an
/// older layout, or opened read-only) has nothing a hub can take.
fn require_split(engine: &Engine) -> Result<()> {
    if engine.read_only {
        return Err(AsdError::Other(
            "a store opened read-only can't sync".to_string(),
        ));
    }
    if engine.judgment_ref != JUDGMENT_REF {
        return Err(AsdError::Other(format!(
            "this store keeps its judgment on {} (an older layout), so it can't sync; \
             open it once with this asd to move it onto its own ref",
            engine.judgment_ref
        )));
    }
    Ok(())
}

/// What a push did.
#[derive(Debug, Clone, Serialize)]
pub struct PushSummary {
    pub remote: String,
    /// Whether the hub's judgment moved.
    pub pushed: bool,
    pub commits: usize,
    pub objects: usize,
    /// The judgment head the hub now has.
    pub head: String,
}

/// Push the store's judgment to `remote` (which the store calls
/// `remote_name`). Refused when the hub has moved since the last pull.
pub fn push(engine: &Engine, remote_name: &str, remote: &dyn Remote) -> Result<PushSummary> {
    require_split(engine)?;
    let report = engine
        .repo
        .push(remote_name, remote, JUDGMENT_REF)
        .map_err(|e| match e {
            SyncError::Rejected { .. } | SyncError::NotFastForward { .. } => AsdError::Other(
                format!("the hub's judgment has moved since this store last pulled: `asd pull`, then push again ({e})"),
            ),
            e => sync_error(e),
        })?;
    let pushed = report.updated.iter().any(|c| c.name == JUDGMENT_REF);
    Ok(PushSummary {
        remote: remote_name.to_string(),
        pushed,
        commits: report.commits,
        objects: report.objects,
        head: engine.repo.head(JUDGMENT_REF)?.short(),
    })
}

/// What a pull did.
#[derive(Debug, Clone, Serialize)]
pub struct PullSummary {
    pub remote: String,
    /// `nothing_to_pull` (the hub has no judgment for this repository yet),
    /// `up_to_date`, `created`, `fast_forward`, `merged`, or `folded` (both
    /// sides changed the same records; each took the newer revision).
    pub outcome: &'static str,
    pub commits: usize,
    pub objects: usize,
    /// For `folded`: what the hub's side changed here, per kind.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub folded: Option<FoldCounts>,
    /// The judgment head after the pull.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub head: Option<String>,
}

/// Pull `remote`'s judgment into the store: fetch, then merge. Records both
/// sides changed take the newer revision. The judgment caches catch up
/// before it returns.
pub fn pull(
    engine: &Engine,
    remote_name: &str,
    remote: &dyn Remote,
    agent: &str,
) -> Result<PullSummary> {
    require_split(engine)?;
    let repo = &engine.repo;
    let mut summary = PullSummary {
        remote: remote_name.to_string(),
        outcome: "nothing_to_pull",
        commits: 0,
        objects: 0,
        folded: None,
        head: repo.head(JUDGMENT_REF).ok().map(|h| h.short()),
    };
    let fetched = match repo.fetch(remote_name, remote, &[JUDGMENT_REF]) {
        Ok(f) => f,
        Err(SyncError::NoSuchRef(_)) => return Ok(summary),
        Err(e) => return Err(sync_error(e)),
    };
    summary.commits = fetched.commits;
    summary.objects = fetched.objects;
    let options = || {
        CommitOptions::new(
            agent,
            IntentCategory::Merge,
            format!("pull judgment from {remote_name}"),
        )
    };
    summary.outcome = match repo.join_fetched(remote_name, JUDGMENT_REF, options()) {
        Ok(PullOutcome::UpToDate) => "up_to_date",
        Ok(PullOutcome::Created(_)) => "created",
        Ok(PullOutcome::FastForward(_)) => "fast_forward",
        Ok(PullOutcome::Merged(_)) => "merged",
        Err(e) if conflicts_of(&e).is_some() => {
            summary.folded = Some(fold_from(repo, remote_name, agent)?);
            "folded"
        }
        Err(e) => return Err(sync_error(e)),
    };
    summary.head = repo.head(JUDGMENT_REF).ok().map(|h| h.short());
    if let Some(fts) = engine.fts.as_ref() {
        crate::caches::catch_up(repo, fts, LOCAL_REF)?;
    }
    Ok(summary)
}

/// Merge the fetched judgment when the two sides changed the same records.
///
/// AgentStateGraph's merge reports a path both sides changed as a conflict.
/// Here both sides are first brought to the same judgment: the fold of the
/// hub's records into ours ([`fold`], three-way against the last copy both
/// agreed on, or two-way when they never did), written onto `judgment` and
/// onto a scratch branch at the hub's head. Merging the scratch branch then
/// meets no conflict in the records, and the merge commit descends from the
/// hub's head, so the next push is a fast-forward. Anything left in conflict
/// outside the records (the store's own metadata) keeps this store's value.
fn fold_from(repo: &Repository, remote_name: &str, agent: &str) -> Result<FoldCounts> {
    let theirs_ref = tracking_ref(remote_name, JUDGMENT_REF);
    let base = repo.merge_base(&theirs_ref, JUDGMENT_REF).ok();
    let read = |at: &str| read_judgment(repo, at, Layout::Split, KINDS);
    let ours = read(JUDGMENT_REF)?;
    let theirs = read(&theirs_ref)?;
    let base = base.map(|b| read(&b.to_hex())).transpose()?;
    let mut merged = ours.clone();
    let (counts, _) = fold(&mut merged, &theirs, base.as_ref());

    let scratch = format!(
        "asd-pull-{}",
        &uuid::Uuid::new_v4().simple().to_string()[..12]
    );
    repo.branch(&scratch, &theirs_ref)?;
    let result = (|| -> Result<()> {
        let message = format!("pull judgment from {remote_name}: newer revisions win");
        write_merged(repo, &scratch, &theirs, &merged, agent, &message)?;
        write_merged(repo, JUDGMENT_REF, &ours, &merged, agent, &message)?;
        let options = || {
            CommitOptions::new(
                agent,
                IntentCategory::Merge,
                format!("pull judgment from {remote_name}"),
            )
        };
        let mut attempts = 0;
        loop {
            match repo.merge_unrelated(&scratch, JUDGMENT_REF, options()) {
                Ok(_) => return Ok(()),
                Err(RepoError::MergeConflicts(left)) if attempts < 3 => {
                    attempts += 1;
                    keep_ours(repo, &scratch, &left, agent)?;
                }
                Err(e) => return Err(e.into()),
            }
        }
    })();
    let _ = repo.delete_branch(&scratch);
    result?;
    Ok(counts)
}

/// Write `merged` onto `at` where it differs from `current` (what `at`
/// holds), in one commit.
fn write_merged(
    repo: &Repository,
    at: &str,
    current: &JudgmentTrees,
    merged: &JudgmentTrees,
    agent: &str,
    message: &str,
) -> Result<()> {
    let mut touched = Touched::default();
    for kind in KINDS {
        if current.get(kind) != merged.get(kind) {
            touched.kinds.insert(kind.name);
        }
    }
    touched.ledger_idx = current.ledger_idx != merged.ledger_idx;
    if !touched.any() {
        return Ok(());
    }
    let (spec, _) = speculate_at_head(repo, at, "asd-pull")?;
    if let Err(e) = stage_judgment(repo, spec, merged, &touched) {
        let _ = repo.discard_speculation(spec);
        return Err(e);
    }
    repo.commit_speculation(
        spec,
        CommitOptions::new(agent, IntentCategory::Merge, message),
    )?;
    Ok(())
}

/// Give `at` this store's judgment ref's value (or absence) at each path in
/// `conflicts`, in one commit.
fn keep_ours(repo: &Repository, at: &str, conflicts: &[Conflict], agent: &str) -> Result<()> {
    let (spec, _) = speculate_at_head(repo, at, "asd-pull")?;
    let staged = (|| -> Result<()> {
        for c in conflicts {
            match repo.get(JUDGMENT_REF, &c.path) {
                Ok(obj) => repo.spec_set(spec, &c.path, &obj)?,
                Err(_) => {
                    let _ = repo.spec_delete(spec, &c.path);
                }
            }
        }
        Ok(())
    })();
    if let Err(e) = staged {
        let _ = repo.discard_speculation(spec);
        return Err(e);
    }
    repo.commit_speculation(
        spec,
        CommitOptions::new(
            agent,
            IntentCategory::Merge,
            "pull judgment: this store keeps its own metadata",
        ),
    )?;
    Ok(())
}

/// Where the store's judgment stands against a remote's, as the last fetch
/// or push left it (nothing is asked of the remote).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SyncState {
    pub remote: String,
    /// `up_to_date`, `ahead` (push), `behind` (pull), `diverged` (pull, then
    /// push), `not_pushed` (nothing fetched or pushed yet), `not_pulled`,
    /// `unrelated` (pull joins them), or `no_judgment`.
    pub state: &'static str,
    /// Commits here the remote hasn't got.
    pub ahead: usize,
    /// Commits the remote had at the last fetch that aren't here.
    pub behind: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub local: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub remote_head: Option<String>,
}

/// The store's judgment against `remote_name`'s, as last seen.
pub fn status(repo: &Repository, remote_name: &str) -> Result<SyncState> {
    let ours = repo.head(JUDGMENT_REF).ok();
    let theirs: Option<ObjectId> = repo
        .remote_refs(remote_name)
        .map_err(sync_error)?
        .into_iter()
        .find(|(name, _)| name == JUDGMENT_REF)
        .map(|(_, id)| id);
    let tracking = tracking_ref(remote_name, JUDGMENT_REF);
    let reach = |r: &str| -> Result<HashSet<ObjectId>> {
        Ok(repo
            .log_dag(r, STATUS_WALK_LIMIT)?
            .commits
            .into_iter()
            .map(|c| c.id)
            .collect())
    };
    let (state, ahead, behind) = match (ours, theirs) {
        (None, None) => ("no_judgment", 0, 0),
        (Some(_), None) => ("not_pushed", reach(JUDGMENT_REF)?.len(), 0),
        (None, Some(_)) => ("not_pulled", 0, reach(&tracking)?.len()),
        (Some(o), Some(t)) if o == t => ("up_to_date", 0, 0),
        (Some(o), Some(t)) => {
            let here = reach(JUDGMENT_REF)?;
            let there = reach(&tracking)?;
            let ahead = here.difference(&there).count();
            let behind = there.difference(&here).count();
            let state = match repo.merge_base(&tracking, JUDGMENT_REF) {
                Ok(b) if b == t => "ahead",
                Ok(b) if b == o => "behind",
                Ok(_) => "diverged",
                Err(_) => "unrelated",
            };
            (state, ahead, behind)
        }
    };
    Ok(SyncState {
        remote: remote_name.to_string(),
        state,
        ahead,
        behind,
        local: ours.map(|o| o.short()),
        remote_head: theirs.map(|t| t.short()),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_hub_address_gets_the_asd_path() {
        assert_eq!(
            hub_base_url("https://hub.example.com").unwrap(),
            "https://hub.example.com/asd"
        );
        assert_eq!(
            hub_base_url(" http://127.0.0.1:3101/ ").unwrap(),
            "http://127.0.0.1:3101/asd"
        );
        // A path is kept as given.
        assert_eq!(
            hub_base_url("https://hub.example.com/asd/").unwrap(),
            "https://hub.example.com/asd"
        );
        assert_eq!(
            hub_base_url("https://example.com/sync-root").unwrap(),
            "https://example.com/sync-root"
        );
        for bad in ["hub.example.com", "ftp://x", "https://", "https://h/?a=1"] {
            assert!(hub_base_url(bad).is_err(), "{bad}");
        }
    }

    fn config(url: &str) -> RemoteConfig {
        RemoteConfig {
            url: url.to_string(),
            store: OWN_STORE.to_string(),
            token_env: None,
        }
    }

    #[test]
    fn the_remote_is_the_named_one_the_only_one_or_hub() {
        let mut remotes = BTreeMap::new();
        assert!(choose_remote(&remotes, None).unwrap().is_none());
        assert!(choose_remote(&remotes, Some("hub")).is_err());
        remotes.insert("work".to_string(), config("https://a/asd"));
        assert_eq!(choose_remote(&remotes, None).unwrap().unwrap().0, "work");
        remotes.insert("other".to_string(), config("https://b/asd"));
        assert!(choose_remote(&remotes, None).is_err());
        remotes.insert("hub".to_string(), config("https://c/asd"));
        assert_eq!(choose_remote(&remotes, None).unwrap().unwrap().0, "hub");
        assert_eq!(
            choose_remote(&remotes, Some("other")).unwrap().unwrap().0,
            "other"
        );
    }
}
