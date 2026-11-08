//! A store's identity (DESIGN.md Plan W t-001).
//!
//! A store is one repository's ASD state. Its id is the repository's id from
//! [`resolve_repo_id`](crate::cross_service::resolve_repo_id): `ASD_REPO_ID`
//! when set, else the normalized `origin` URL. Every clone and every worktree
//! of a repository has the same id, whatever its directory is called and on
//! whichever machine it is, so the ASG namespace derived from the id matches
//! across all of them. That is what lets a hub tell one repository's judgment
//! from another's.
//!
//! A checkout with neither an `ASD_REPO_ID` nor an `origin` keeps the
//! namespace it always had, the sanitized name of its directory, so nothing
//! moves for it.

use std::path::{Path, PathBuf};

use agentstategraph_core::Namespace;
use serde::Serialize;

use crate::error::{AsdError, Result};

/// Env var that sets a store's id, overriding the `origin` URL.
pub const ENV_REPO_ID: &str = "ASD_REPO_ID";

/// ASG's namespace length limit (`agentstategraph_core::MAX_NAMESPACE_LEN`).
const MAX_NAMESPACE_LEN: usize = 64;

/// Hex digits of the id's hash in a derived namespace.
const NAMESPACE_HASH_LEN: usize = 8;

/// Where a store's id came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum StoreIdSource {
    /// `ASD_REPO_ID`.
    Env,
    /// The repository's `origin` remote.
    Origin,
    /// Neither is set: the store's directory name.
    Directory,
}

impl StoreIdSource {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Env => "env",
            Self::Origin => "origin",
            Self::Directory => "directory",
        }
    }
}

/// Who a store is, and where it lives in its database.
#[derive(Debug, Clone)]
pub struct StoreIdentity {
    /// The store's id: stable across machines, clones and worktrees.
    pub store_id: String,
    pub source: StoreIdSource,
    /// The `origin` URL as git reports it, when the id came from it.
    pub remote: Option<String>,
    /// The ASG namespace the store's refs live in, derived from the id.
    pub namespace: Namespace,
    /// The namespace the store had before ids existed: its directory's name.
    /// Older `asd` binaries keep using it, so it is where they read and write.
    pub directory_namespace: Namespace,
    /// The directory holding the store's database.
    pub project_dir: PathBuf,
}

impl StoreIdentity {
    /// The identity of the store at `db_path`. A relative path resolves from
    /// the working directory, so the default `./.asd-state.db` is the current
    /// project's store.
    pub fn for_db(db_path: &Path) -> Result<Self> {
        Self::for_project_dir(&project_dir_for_db(db_path)?)
    }

    /// The identity of the store kept in `project_dir`.
    pub fn for_project_dir(project_dir: &Path) -> Result<Self> {
        let override_id = std::env::var(ENV_REPO_ID).ok();
        let origin = || crate::cross_service::git_origin_url(project_dir);
        Self::resolve(project_dir, override_id.as_deref(), origin)
    }

    /// [`for_project_dir`](Self::for_project_dir) with the inputs given:
    /// `override_id` stands for `ASD_REPO_ID`, and `origin` reports the
    /// `origin` URL.
    pub fn resolve(
        project_dir: &Path,
        override_id: Option<&str>,
        origin: impl FnOnce() -> Option<String>,
    ) -> Result<Self> {
        let directory_namespace = directory_namespace(project_dir)?;
        let directory = |directory_namespace: Namespace| Self {
            store_id: directory_namespace.as_str().to_lowercase(),
            source: StoreIdSource::Directory,
            remote: None,
            namespace: directory_namespace.clone(),
            directory_namespace,
            project_dir: project_dir.to_path_buf(),
        };

        if let Some(id) = override_id.map(str::trim).filter(|id| !id.is_empty()) {
            return Ok(Self {
                store_id: id.to_string(),
                source: StoreIdSource::Env,
                remote: None,
                namespace: namespace_for_store_id(id)?,
                directory_namespace,
                project_dir: project_dir.to_path_buf(),
            });
        }
        if let Some(url) = origin() {
            let id = crate::cross_service::normalize_repo_id(&url);
            if !id.is_empty() {
                return Ok(Self {
                    namespace: namespace_for_store_id(&id)?,
                    store_id: id,
                    source: StoreIdSource::Origin,
                    remote: Some(url),
                    directory_namespace,
                    project_dir: project_dir.to_path_buf(),
                });
            }
        }
        Ok(directory(directory_namespace))
    }

    /// Whether the store moved to a namespace of its own: false when it kept
    /// its directory's.
    pub fn is_rehomed(&self) -> bool {
        self.namespace != self.directory_namespace
    }
}

/// The ASG namespace for a store id: the id's last path segment, sanitized,
/// then `-` and the first 8 hex digits of the id's BLAKE3 hash.
/// `gitlab.example.com/team/app` becomes `app-1f2e3d4c`. The segment keeps it
/// readable; the hash keeps two repositories with the same last segment
/// apart on a hub that holds both.
pub fn namespace_for_store_id(store_id: &str) -> Result<Namespace> {
    let hash = blake3::hash(store_id.as_bytes()).to_hex();
    let hash = &hash[..NAMESPACE_HASH_LEN];
    let last = store_id
        .trim_end_matches('/')
        .rsplit('/')
        .next()
        .unwrap_or(store_id);
    let mut slug = sanitize_namespace(last);
    slug.truncate(MAX_NAMESPACE_LEN - 1 - NAMESPACE_HASH_LEN);
    let name = format!("{slug}-{hash}");
    Namespace::new(name.clone())
        .map_err(|e| AsdError::Other(format!("namespace {name:?} for store {store_id:?}: {e}")))
}

/// The namespace a store had before ids existed: its directory's name,
/// sanitized.
pub fn directory_namespace(project_dir: &Path) -> Result<Namespace> {
    let name = project_dir
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(|| {
            AsdError::Other(format!(
                "ASD project directory is not a valid UTF-8 name: {}",
                project_dir.display()
            ))
        })?;
    Namespace::new(sanitize_namespace(name)).map_err(|e| {
        AsdError::Other(format!(
            "ASD project directory cannot be used as an ASG namespace ({name:?}): {e}"
        ))
    })
}

/// The directory that owns a database: its parent, with a relative path
/// resolved from the working directory.
pub fn project_dir_for_db(db_path: &Path) -> Result<PathBuf> {
    let absolute = if db_path.is_absolute() {
        db_path.to_path_buf()
    } else {
        std::env::current_dir()
            .map_err(|e| AsdError::Other(format!("resolve current directory: {e}")))?
            .join(db_path)
    };
    absolute.parent().map(Path::to_path_buf).ok_or_else(|| {
        AsdError::Other(format!(
            "ASD database path has no project directory: {}",
            db_path.display()
        ))
    })
}

/// Whether `dir` is inside a linked git worktree (`git worktree add`), not a
/// repository's main checkout. A worktree's `.git` is a file pointing into
/// the main checkout's `.git/worktrees/`. A submodule's also is a file, but it
/// points into `.git/modules/`, and a submodule is a repository of its own.
pub fn is_linked_worktree(dir: &Path) -> bool {
    for ancestor in dir.ancestors() {
        let dot_git = ancestor.join(".git");
        if dot_git.is_dir() {
            return false;
        }
        if dot_git.is_file() {
            return std::fs::read_to_string(&dot_git).is_ok_and(|text| {
                text.lines()
                    .find_map(|l| l.strip_prefix("gitdir:"))
                    .is_some_and(|gitdir| {
                        let gitdir = gitdir.trim().replace('\\', "/");
                        gitdir.contains("/worktrees/")
                    })
            });
        }
    }
    false
}

/// Map an arbitrary name onto a valid ASG namespace.
///
/// ASG namespaces accept only `[A-Za-z0-9_-]` (max 64 chars); the engine
/// began rejecting anything else in v0.9.10. Directory names in the wild
/// contain dots, spaces, and other characters (a tempdir like `.tmpAbc`,
/// or `my project`), so replace every out-of-charset character with `_`,
/// cap the length, and fall back to a placeholder if nothing survives.
/// Names already in the valid charset pass through unchanged, so existing
/// projects keep their namespace and no data moves.
pub fn sanitize_namespace(name: &str) -> String {
    let mut out: String = name
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect();
    // Sanitized chars are all single-byte ASCII, so truncating by bytes is
    // safe on char boundaries.
    out.truncate(MAX_NAMESPACE_LEN);
    if out.is_empty() {
        out.push_str("project");
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn resolve(dir: &str, env: Option<&str>, origin: Option<&str>) -> StoreIdentity {
        let origin = origin.map(str::to_string);
        StoreIdentity::resolve(Path::new(dir), env, || origin).expect("identity")
    }

    #[test]
    fn clones_and_worktrees_of_one_repo_share_an_id_and_namespace() {
        let a = resolve(
            "/work/a/App",
            None,
            Some("git@gitlab.example.com:team/app.git"),
        );
        let b = resolve(
            "/work/app-clone-2",
            None,
            Some("https://gitlab.example.com/team/app"),
        );
        let worktree = resolve(
            "/work/a/App/.claude/worktrees/fix-x",
            None,
            Some("git@gitlab.example.com:team/app.git"),
        );
        assert_eq!(a.store_id, "gitlab.example.com/team/app");
        assert_eq!(a.source, StoreIdSource::Origin);
        assert_eq!(a.store_id, b.store_id);
        assert_eq!(a.namespace, b.namespace);
        assert_eq!(a.namespace, worktree.namespace);
        assert!(
            a.namespace.as_str().starts_with("app-"),
            "{:?}",
            a.namespace
        );
        assert_eq!(
            a.namespace.as_str().len(),
            "app-".len() + NAMESPACE_HASH_LEN
        );
        // Each still knows the namespace its directory gave it.
        assert_eq!(a.directory_namespace.as_str(), "App");
        assert_eq!(b.directory_namespace.as_str(), "app-clone-2");
        assert!(a.is_rehomed());
    }

    #[test]
    fn asd_repo_id_overrides_origin() {
        let id = resolve(
            "/code/App",
            Some("  acme/app  "),
            Some("git@gitlab.example.com:team/app.git"),
        );
        assert_eq!(id.store_id, "acme/app");
        assert_eq!(id.source, StoreIdSource::Env);
        assert_eq!(id.remote, None);
        assert_eq!(id.namespace, namespace_for_store_id("acme/app").unwrap());
    }

    #[test]
    fn a_checkout_without_an_origin_keeps_its_directory_namespace() {
        let id = resolve("/tmp/AcmeFlow-ios", None, None);
        assert_eq!(id.source, StoreIdSource::Directory);
        assert_eq!(id.namespace.as_str(), "AcmeFlow-ios");
        assert_eq!(id.namespace, id.directory_namespace);
        assert!(!id.is_rehomed());
        // An empty override or origin falls through too.
        let id = resolve("/tmp/x", Some("  "), Some(""));
        assert_eq!(id.source, StoreIdSource::Directory);
    }

    #[test]
    fn different_repos_with_one_name_get_different_namespaces() {
        let a = namespace_for_store_id("github.com/one/app").unwrap();
        let b = namespace_for_store_id("gitlab.com/two/app").unwrap();
        assert_ne!(a, b);
        assert!(a.as_str().starts_with("app-") && b.as_str().starts_with("app-"));
    }

    #[test]
    fn a_long_or_odd_id_still_makes_a_valid_namespace() {
        let long = format!("host/{}", "x".repeat(200));
        assert_eq!(namespace_for_store_id(&long).unwrap().as_str().len(), 64);
        let odd = namespace_for_store_id("host/my repo.v2").unwrap();
        assert!(odd.as_str().starts_with("my_repo_v2-"), "{odd:?}");
        let empty_tail = namespace_for_store_id("host/").unwrap();
        assert!(empty_tail.as_str().starts_with("host-"), "{empty_tail:?}");
    }

    #[test]
    fn sanitize_namespace_maps_invalid_dir_names() {
        // Valid names pass through unchanged (existing projects keep their ns).
        assert_eq!(sanitize_namespace("AcmeFlow-ios"), "AcmeFlow-ios");
        assert_eq!(sanitize_namespace("my_repo-2"), "my_repo-2");
        // Dots, spaces, and other chars → '_' (e.g. tempdirs like `.tmpAbc`).
        assert_eq!(sanitize_namespace(".tmpAbc"), "_tmpAbc");
        assert_eq!(sanitize_namespace("my project.v2"), "my_project_v2");
        // Length is capped at the engine's 64-char max.
        assert_eq!(sanitize_namespace(&"a".repeat(100)).len(), 64);
        // Non-ASCII chars each become '_' (still a valid, non-empty namespace).
        assert_eq!(sanitize_namespace("。。"), "__");
        // Only a genuinely empty name falls back to the placeholder.
        assert_eq!(sanitize_namespace(""), "project");
    }

    #[test]
    fn directory_namespace_uses_the_project_directory_name() {
        let temp = tempfile::tempdir().expect("temp directory");
        let project = temp.path().join(".hidden.proj");
        std::fs::create_dir(&project).expect("project directory");
        let dir = project_dir_for_db(&project.join(".asd-state.db")).unwrap();
        assert_eq!(directory_namespace(&dir).unwrap().as_str(), "_hidden_proj");
    }

    #[test]
    fn a_linked_worktree_is_told_apart_from_a_checkout_and_a_submodule() {
        let temp = tempfile::tempdir().unwrap();
        let main = temp.path().join("app");
        std::fs::create_dir_all(main.join(".git/worktrees/fix")).unwrap();
        let worktree = main.join(".claude/worktrees/fix");
        std::fs::create_dir_all(worktree.join("src")).unwrap();
        std::fs::write(
            worktree.join(".git"),
            format!("gitdir: {}\n", main.join(".git/worktrees/fix").display()),
        )
        .unwrap();
        let submodule = main.join("vendor/lib");
        std::fs::create_dir_all(&submodule).unwrap();
        std::fs::write(submodule.join(".git"), "gitdir: ../../.git/modules/lib\n").unwrap();

        assert!(!is_linked_worktree(&main));
        assert!(is_linked_worktree(&worktree));
        assert!(is_linked_worktree(&worktree.join("src")));
        assert!(!is_linked_worktree(&submodule));
        assert!(!is_linked_worktree(temp.path()));
    }
}
