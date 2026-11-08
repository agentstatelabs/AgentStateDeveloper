//! Plan W: a store's identity, and moving older stores into place.
//!
//! An "older store" here is one written the way asd 1.4.x wrote it: in the
//! namespace named after its directory, everything on `main`, sometimes with a
//! leftover `default` namespace beside it.

use std::path::{Path, PathBuf};
use std::process::Command;

use agentstatedeveloper_core::store_id::{StoreIdSource, namespace_for_store_id};
use agentstatedeveloper_core::{Engine, paths};
use agentstategraph::{CommitOptions, Repository};
use agentstategraph_core::{IntentCategory, Namespace};
use agentstategraph_storage::SqliteStorage;
use serde_json::{Value, json};

const ORIGIN: &str = "git@gitlab.example.com:team/app.git";
const STORE_ID: &str = "gitlab.example.com/team/app";

fn git(dir: &Path, args: &[&str]) {
    // CI runners have no git identity; a commit needs one.
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .env("GIT_AUTHOR_NAME", "asd tests")
        .env("GIT_AUTHOR_EMAIL", "asd-tests@example.invalid")
        .env("GIT_COMMITTER_NAME", "asd tests")
        .env("GIT_COMMITTER_EMAIL", "asd-tests@example.invalid")
        .output()
        .expect("run git");
    assert!(out.status.success(), "git {args:?}: {out:?}");
}

/// A project directory named `name`, as a git checkout with `origin`.
fn checkout(root: &Path, name: &str) -> PathBuf {
    let dir = root.join(name);
    std::fs::create_dir_all(&dir).unwrap();
    git(&dir, &["init", "-q"]);
    git(&dir, &["remote", "add", "origin", ORIGIN]);
    dir
}

/// The store's database opened the way asd 1.4.x opened it: in namespace `ns`.
fn older_binary(project: &Path, ns: &str) -> Repository {
    let storage = SqliteStorage::open(&project.join(".asd-state.db")).unwrap();
    let repo = Repository::new(Box::new(storage)).with_namespace(Namespace::new(ns).unwrap());
    repo.init().unwrap();
    repo
}

fn entry(id: &str, sid: &str, at: &str) -> Value {
    json!({
        "entry_id": id,
        "symbol_id": sid,
        "kind": "decision",
        "summary": format!("{id} at {at}"),
        "author": { "kind": "human", "id": "alice" },
        "created_at": at,
    })
}

fn put_entry(repo: &Repository, id: &str, sid: &str, at: &str) {
    repo.set_json(
        "main",
        &paths::ledger_entry_path(sid, id),
        &entry(id, sid, at),
        CommitOptions::new("alice", IntentCategory::Refine, format!("ledger {id}")),
    )
    .unwrap();
}

/// Every ledger entry id the store holds, sorted.
fn ledger_ids(engine: &Engine) -> Vec<String> {
    let mut ids: Vec<String> = engine
        .repo
        .get_tree(&engine.judgment_ref, &paths::ledger_root())
        .ok()
        .and_then(|t| t.as_object().cloned())
        .into_iter()
        .flat_map(|by_sym| by_sym.into_values())
        .filter_map(|per| per.as_object().cloned())
        .flat_map(|per| per.keys().cloned().collect::<Vec<_>>())
        .collect();
    ids.sort();
    ids
}

#[test]
fn a_checkout_without_an_origin_keeps_its_namespace() {
    let tmp = tempfile::tempdir().unwrap();
    let project = tmp.path().join("AcmeFlow-ios");
    std::fs::create_dir_all(&project).unwrap();
    let engine = Engine::open_sqlite(&project.join(".asd-state.db")).unwrap();
    let identity = engine.identity.as_ref().unwrap();
    assert_eq!(identity.source, StoreIdSource::Directory);
    assert_eq!(engine.repo.namespace().as_str(), "AcmeFlow-ios");
}

#[test]
fn a_new_store_in_a_checkout_lives_in_its_ids_namespace() {
    let tmp = tempfile::tempdir().unwrap();
    let project = checkout(tmp.path(), "App");
    let engine = Engine::open_sqlite(&project.join(".asd-state.db")).unwrap();
    let identity = engine.identity.as_ref().unwrap();
    assert_eq!(identity.store_id, STORE_ID);
    assert_eq!(identity.source, StoreIdSource::Origin);
    assert_eq!(identity.remote.as_deref(), Some(ORIGIN));
    assert_eq!(
        engine.repo.namespace(),
        &namespace_for_store_id(STORE_ID).unwrap()
    );
    // Nothing to move: the directory namespace was never created.
    let namespaces = engine.repo.list_namespaces().unwrap();
    assert!(
        !namespaces.iter().any(|n| n.as_str() == "App"),
        "{namespaces:?}"
    );
}

#[test]
fn two_clones_and_a_worktree_share_a_namespace() {
    let tmp = tempfile::tempdir().unwrap();
    let a = checkout(tmp.path(), "App");
    let b = checkout(tmp.path(), "app-second-clone");
    let worktree = a.join(".claude/worktrees/fix");
    git(&a, &["commit", "-q", "--allow-empty", "-m", "root"]);
    git(&a, &["worktree", "add", "-q", worktree.to_str().unwrap()]);

    let ns = |dir: &Path| {
        Engine::open_sqlite(&dir.join(".asd-state.db"))
            .unwrap()
            .repo
            .namespace()
            .clone()
    };
    assert_eq!(ns(&a), ns(&b));
    assert_eq!(ns(&a), ns(&worktree));
    assert!(agentstatedeveloper_core::store_id::is_linked_worktree(
        &worktree
    ));
}

#[test]
fn an_older_store_moves_with_its_history_and_folds_in_default() {
    let tmp = tempfile::tempdir().unwrap();
    let project = checkout(tmp.path(), "App");
    let old_head = {
        let old = older_binary(&project, "App");
        put_entry(&old, "e1", "sym_a", "2026-01-01T00:00:00Z");
        put_entry(&old, "e2", "sym_b", "2026-01-02T00:00:00Z");
        // The `default` namespace from before namespaces were per project:
        // one entry found nowhere else, and an older copy of e1.
        let default = older_binary(&project, "default");
        put_entry(&default, "only-in-default", "sym_c", "2025-12-01T00:00:00Z");
        put_entry(&default, "e1", "sym_a", "2025-06-01T00:00:00Z");
        old.head("main").unwrap()
    };

    let engine = Engine::open_sqlite(&project.join(".asd-state.db")).unwrap();
    assert_eq!(
        engine.repo.namespace(),
        &namespace_for_store_id(STORE_ID).unwrap()
    );
    // The whole history moved: the old head is an ancestor of the new one.
    let log: Vec<String> = engine
        .repo
        .log("main", 50)
        .unwrap()
        .iter()
        .map(|c| c.id.to_hex())
        .collect();
    assert!(log.contains(&old_head.to_hex()), "history did not move");
    assert_eq!(ledger_ids(&engine), ["e1", "e2", "only-in-default"]);
    // The newer copy of e1 stands.
    assert_eq!(
        engine
            .repo
            .get_json(
                &engine.judgment_ref,
                &paths::ledger_entry_path("sym_a", "e1")
            )
            .unwrap()["created_at"],
        "2026-01-01T00:00:00Z"
    );
    // ledger-idx knows where the folded entry is filed.
    assert_eq!(
        engine
            .repo
            .get_json(
                &engine.judgment_ref,
                &paths::ledger_entry_index_path("only-in-default")
            )
            .unwrap(),
        "sym_c"
    );
    // The directory namespace is left for older binaries, with its history,
    // and now mirrors the store's judgment: the default namespace's entry too.
    let old = older_binary(&project, "App");
    let old_log: Vec<String> = old
        .log("main", 50)
        .unwrap()
        .iter()
        .map(|c| c.id.to_hex())
        .collect();
    assert!(old_log.contains(&old_head.to_hex()));
    assert!(
        old.get_json(
            "main",
            &paths::ledger_entry_path("sym_c", "only-in-default")
        )
        .is_ok()
    );

    // Opening again changes nothing.
    let heads = |engine: &Engine| {
        (
            engine.repo.head("main").unwrap(),
            engine.repo.head(&engine.judgment_ref).unwrap(),
            old.head("main").unwrap(),
        )
    };
    let before = heads(&engine);
    drop(engine);
    let engine = Engine::open_sqlite(&project.join(".asd-state.db")).unwrap();
    assert_eq!(heads(&engine), before);
}

#[test]
fn what_an_older_binary_writes_later_is_folded_in() {
    let tmp = tempfile::tempdir().unwrap();
    let project = checkout(tmp.path(), "App");
    {
        let old = older_binary(&project, "App");
        put_entry(&old, "e1", "sym_a", "2026-01-01T00:00:00Z");
    }
    drop(Engine::open_sqlite(&project.join(".asd-state.db")).unwrap());

    // An older asd (a git hook, an agent's MCP server) still writes to the
    // directory namespace.
    {
        let old = older_binary(&project, "App");
        put_entry(&old, "from-old-binary", "sym_b", "2026-02-01T00:00:00Z");
    }
    let engine = Engine::open_sqlite(&project.join(".asd-state.db")).unwrap();
    assert_eq!(ledger_ids(&engine), ["e1", "from-old-binary"]);
}
