//! A repository's published contract manifest (DESIGN.md Plan W t-009).
//!
//! Cross-repo impact (Plan Q, Plan R) joins repositories on the contracts
//! they expose and consume: the endpoints in each one's index. A hub holds
//! judgment, never the index, so each repository also publishes a small
//! manifest of its endpoints, on a ref of its own, `contracts`, beside
//! `judgment` in its namespace. A hub (or anything holding the store, read
//! only) can then match contracts across every repository that publishes to
//! it, without any repository's index.
//!
//! - **Latest only.** The manifest is regenerable, so it is never merged:
//!   publishing builds on the hub's head and replaces what it holds. The
//!   last machine to publish wins, and the manifest says which branch and
//!   commit it came from and when the index was built, so a reader can state
//!   its freshness (Plan R t-002).
//! - **Not judgment.** It stays off the `judgment` ref: two machines on
//!   different branches would otherwise conflict on every pull over
//!   something either can rebuild.
//! - `asd push` publishes it after the judgment, when it changed.

use std::path::Path;

use agentstategraph::sync::{Remote, SyncError, tracking_ref};
use agentstategraph::{CommitOptions, RepoError, Repository};
use agentstategraph_core::{IntentCategory, Namespace, ObjectId};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::cross_service::{ServiceEndpoint, ServiceManifest, endpoints_from_tree};
use crate::engine::Engine;
use crate::error::{AsdError, Result};
use crate::layout::{LOCAL_REF, SCRATCH_NAMESPACE_PREFIX};

/// The ref a repository's manifest is published on, in its namespace.
pub const CONTRACTS_REF: &str = "contracts";

/// Where the manifest is on [`CONTRACTS_REF`].
pub const CONTRACTS_PATH: &str = "/asd/v1/contracts";

/// The manifest format this build writes.
pub const CONTRACTS_FORMAT: u32 = 1;

/// A repository's endpoints as it publishes them, and where they came from.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ContractManifest {
    pub format: u32,
    /// The store id: every clone of the repository has the same.
    pub repo_id: String,
    /// The endpoints the repository exposes and consumes, sorted.
    pub endpoints: Vec<ServiceEndpoint>,
    /// The branch and commit checked out when it was published.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub git_branch: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub git_commit: Option<String>,
    /// When the index the endpoints came from was built (unix seconds).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub indexed_at: Option<i64>,
}

impl ContractManifest {
    /// The manifest as Plan Q's matcher takes it.
    pub fn service_manifest(&self) -> ServiceManifest {
        ServiceManifest {
            repo_id: self.repo_id.clone(),
            endpoints: self.endpoints.clone(),
        }
    }
}

fn git(dir: &Path, args: &[&str]) -> Option<String> {
    let out = std::process::Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .output()
        .ok()?;
    let s = String::from_utf8_lossy(&out.stdout).trim().to_string();
    (out.status.success() && !s.is_empty()).then_some(s)
}

/// The manifest of the store's index as it stands: its own endpoints (an
/// endpoint another repository's id names isn't this one's to publish).
pub fn contract_manifest(engine: &Engine) -> Result<ContractManifest> {
    let tree = engine
        .repo
        .get_tree(
            &engine.ref_name,
            &format!("{}/index/endpoints", crate::paths::ASD_ROOT),
        )
        .unwrap_or(Value::Null);
    let mut endpoints = endpoints_from_tree(&tree);
    let identity = engine.identity.as_ref();
    let repo_id = identity
        .map(|i| i.store_id.clone())
        .or_else(|| endpoints.first().map(|e| e.repo_id.clone()))
        .unwrap_or_default();
    if identity.is_some_and(|i| i.source != crate::store_id::StoreIdSource::Directory) {
        endpoints.retain(|e| e.repo_id == repo_id);
    }
    endpoints.sort_by(|a, b| {
        (&a.contract, &a.file, a.line, &a.symbol_id).cmp(&(
            &b.contract,
            &b.file,
            b.line,
            &b.symbol_id,
        ))
    });
    let dir = identity.map(|i| i.project_dir.as_path());
    Ok(ContractManifest {
        format: CONTRACTS_FORMAT,
        repo_id,
        endpoints,
        git_branch: dir.and_then(|d| git(d, &["rev-parse", "--abbrev-ref", "HEAD"])),
        git_commit: dir.and_then(|d| git(d, &["rev-parse", "HEAD"])),
        indexed_at: engine.fts.as_ref().and_then(|f| f.last_indexed_at()),
    })
}

/// What publishing did.
#[derive(Debug, Clone, Serialize)]
pub struct PublishSummary {
    /// `published`, `unchanged` (the hub has this manifest), or `none` (no
    /// endpoints, and nothing published before).
    pub outcome: &'static str,
    pub endpoints: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub head: Option<String>,
}

fn sync_error(e: SyncError) -> AsdError {
    AsdError::Other(e.to_string())
}

/// A new root commit holding `value` at [`CONTRACTS_PATH`], built in a
/// scratch namespace (ASG makes root commits only by `init`), which is
/// removed again.
fn new_root(repo: &Repository, value: &Value, options: CommitOptions) -> Result<ObjectId> {
    let suffix = &uuid::Uuid::new_v4().simple().to_string()[..12];
    let ns = Namespace::new(format!("{SCRATCH_NAMESPACE_PREFIX}{suffix}"))
        .map_err(|e| AsdError::Other(e.to_string()))?;
    let scratch = repo.fork_namespace(ns.clone());
    let built = (|| -> Result<ObjectId> {
        scratch.init()?;
        Ok(scratch.set_json(LOCAL_REF, CONTRACTS_PATH, value, options)?)
    })();
    let _ = repo.delete_namespace(ns.as_str());
    built
}

/// Publish the store's manifest to `remote` (which the store calls
/// `remote_name`), on top of what the hub holds, when it changed.
pub fn publish(
    engine: &Engine,
    remote_name: &str,
    remote: &dyn Remote,
    agent: &str,
) -> Result<PublishSummary> {
    let repo = &engine.repo;
    let manifest = contract_manifest(engine)?;
    let value = serde_json::to_value(&manifest)?;
    let options = || {
        CommitOptions::new(
            agent,
            IntentCategory::Checkpoint,
            format!("publish {} contract(s)", manifest.endpoints.len()),
        )
    };
    let tracking = tracking_ref(remote_name, CONTRACTS_REF);
    let mut attempts = 0;
    loop {
        attempts += 1;
        let theirs = match repo.fetch(remote_name, remote, &[CONTRACTS_REF]) {
            Ok(_) => repo
                .remote_refs(remote_name)
                .map_err(sync_error)?
                .into_iter()
                .find(|(n, _)| n == CONTRACTS_REF)
                .map(|(_, id)| id),
            Err(SyncError::NoSuchRef(_)) => None,
            Err(e) => return Err(sync_error(e)),
        };
        let ours = repo.head(CONTRACTS_REF).ok();
        if ours.is_none() && theirs.is_none() && manifest.endpoints.is_empty() {
            return Ok(PublishSummary {
                outcome: "none",
                endpoints: 0,
                head: None,
            });
        }
        // Latest only: start from the hub's copy, whatever this store
        // published before.
        match (ours, theirs) {
            (None, Some(_)) => {
                repo.branch(CONTRACTS_REF, &tracking)?;
            }
            (Some(o), Some(t))
                if o != t && repo.merge_base(&tracking, CONTRACTS_REF).ok() != Some(t) =>
            {
                if !repo.delete_branch_if(CONTRACTS_REF, o)? {
                    continue;
                }
                repo.branch(CONTRACTS_REF, &tracking)?;
            }
            (None, None) => {
                let root = new_root(repo, &value, options())?;
                match repo.branch(CONTRACTS_REF, &root.to_hex()) {
                    Ok(_) | Err(RepoError::BranchAlreadyExists(_)) => {}
                    Err(e) => return Err(e.into()),
                }
            }
            _ => {}
        }
        let current = repo.get_json(CONTRACTS_REF, CONTRACTS_PATH).ok();
        if current.as_ref() != Some(&value) {
            repo.set_json(CONTRACTS_REF, CONTRACTS_PATH, &value, options())?;
        }
        let head = repo.head(CONTRACTS_REF)?;
        if theirs == Some(head) {
            return Ok(PublishSummary {
                outcome: "unchanged",
                endpoints: manifest.endpoints.len(),
                head: Some(head.short()),
            });
        }
        match repo.push(remote_name, remote, CONTRACTS_REF) {
            Ok(_) => {
                return Ok(PublishSummary {
                    outcome: "published",
                    endpoints: manifest.endpoints.len(),
                    head: Some(head.short()),
                });
            }
            // Another machine published meanwhile: start from its copy.
            Err(SyncError::Rejected { .. } | SyncError::NotFastForward { .. }) if attempts < 3 => {}
            Err(e) => return Err(sync_error(e)),
        }
    }
}

/// Every manifest published to the store `repo` is a handle on (a hub's
/// store, say), by namespace. Read only: nothing is written.
pub fn published(repo: &Repository) -> Result<Vec<(String, ContractManifest)>> {
    let mut out = Vec::new();
    for ns in repo.list_namespaces()? {
        let at = repo.fork_namespace(ns.clone());
        let Ok(value) = at.get_json(CONTRACTS_REF, CONTRACTS_PATH) else {
            continue;
        };
        if let Ok(m) = serde_json::from_value::<ContractManifest>(value) {
            out.push((ns.as_str().to_string(), m));
        }
    }
    Ok(out)
}
