//! Plan W t-002: judgment on its own ref, and older binaries kept in step.
//!
//! An "older binary" here is asd 1.4.x: it opens the namespace named after
//! the store's directory and reads and writes everything on `main`.

use std::path::{Path, PathBuf};
use std::process::Command;

use agentstatedeveloper_core::layout::{JUDGMENT_REF, LOCAL_REF, judgment_mirror_path};
use agentstatedeveloper_core::schema::{Author, AuthorKind, LedgerEntry, LedgerKind};
use agentstatedeveloper_core::{
    AsgFeedbackStore, AsgLedgerStore, Engine, FeedbackStore, LedgerStore, paths,
};
use agentstategraph::{CommitOptions, Repository};
use agentstategraph_core::{IntentCategory, Namespace};
use agentstategraph_storage::SqliteStorage;
use serde_json::{Value, json};

fn git(dir: &Path, args: &[&str]) {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .output()
        .expect("run git");
    assert!(out.status.success(), "git {args:?}: {out:?}");
}

/// A project directory with no origin: its store keeps the directory
/// namespace, so `main` is both the local ref and what older binaries use.
fn plain_project(root: &Path, name: &str) -> PathBuf {
    let dir = root.join(name);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// A checkout with an origin: its store moves to its id's namespace, and the
/// directory namespace is left to older binaries.
fn checkout(root: &Path, name: &str) -> PathBuf {
    let dir = plain_project(root, name);
    git(&dir, &["init", "-q"]);
    git(
        &dir,
        &[
            "remote",
            "add",
            "origin",
            "git@gitlab.example.com:team/app.git",
        ],
    );
    dir
}

fn db(project: &Path) -> PathBuf {
    project.join(".asd-state.db")
}

/// The store opened the way asd 1.4.x opens it.
fn older_binary(project: &Path) -> Repository {
    let name = project.file_name().unwrap().to_str().unwrap();
    let storage = SqliteStorage::open(&db(project)).unwrap();
    let repo = Repository::new(Box::new(storage)).with_namespace(Namespace::new(name).unwrap());
    repo.init().unwrap();
    repo
}

fn entry_value(id: &str, sid: &str, at: &str, tags: &[&str]) -> Value {
    json!({
        "entry_id": id,
        "symbol_id": sid,
        "kind": "decision",
        "summary": format!("{id} at {at}"),
        "author": { "kind": "human", "id": "alice" },
        "created_at": at,
        "tags": tags,
    })
}

fn opts(what: &str) -> CommitOptions {
    CommitOptions::new("alice", IntentCategory::Refine, what)
}

/// What an older binary's ledger append writes: the entry and its index.
fn older_append(repo: &Repository, id: &str, sid: &str, at: &str) {
    repo.set_json(
        "main",
        &paths::ledger_entry_path(sid, id),
        &entry_value(id, sid, at, &[]),
        opts(id),
    )
    .unwrap();
    repo.set_json(
        "main",
        &paths::ledger_entry_index_path(id),
        &json!(sid),
        opts(id),
    )
    .unwrap();
}

fn entry(id: &str, sid: &str) -> LedgerEntry {
    LedgerEntry {
        entry_id: id.into(),
        symbol_id: sid.into(),
        kind: LedgerKind::Decision,
        summary: format!("{id} from this build"),
        body: None,
        author: Author {
            kind: AuthorKind::Human,
            id: "bob".into(),
        },
        confidence: None,
        evidence: vec![],
        supersedes: vec![],
        created_at: chrono::Utc::now(),
        tags: vec![],
        matched_policy: None,
        role: None,
        command: None,
    }
}

/// Every ledger entry id on `ref_name`, sorted.
fn ledger_ids(repo: &Repository, ref_name: &str) -> Vec<String> {
    let mut ids: Vec<String> = repo
        .get_tree(ref_name, &paths::ledger_root())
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
fn a_new_store_writes_judgment_to_its_own_ref() {
    let engine = Engine::open_in_memory().unwrap();
    assert_eq!(engine.judgment_ref, JUDGMENT_REF);
    assert!(engine.repo.is_local_only(LOCAL_REF).unwrap());
    assert!(!engine.repo.is_local_only(JUDGMENT_REF).unwrap());

    let ledger = AsgLedgerStore::from_engine(&engine);
    ledger
        .append_entry(&engine.ref_name, &entry("e1", "sym_a"), "bob")
        .unwrap();
    assert_eq!(ledger_ids(&engine.repo, JUDGMENT_REF), ["e1"]);
    assert!(ledger_ids(&engine.repo, LOCAL_REF).is_empty());
    // Reads through the store find it, naming the local ref as callers do.
    assert_eq!(
        ledger
            .list_entries(&engine.ref_name, "sym_a")
            .unwrap()
            .len(),
        1
    );
    assert_eq!(
        engine
            .repo
            .get_json(JUDGMENT_REF, &paths::ledger_entry_index_path("e1"))
            .unwrap(),
        "sym_a"
    );
}

#[test]
fn an_older_store_splits_with_nothing_lost_and_a_short_judgment_history() {
    let tmp = tempfile::tempdir().unwrap();
    let project = plain_project(tmp.path(), "App");
    {
        let old = older_binary(&project);
        for i in 0..20 {
            // A long history of index commits the judgment ref must not carry.
            old.set_json(
                "main",
                "/asd/v1/index/by-qname/f",
                &json!({ "n": i }),
                opts("index"),
            )
            .unwrap();
        }
        older_append(&old, "e1", "sym_a", "2026-01-01T00:00:00Z");
        older_append(&old, "e2", "sym_b", "2026-01-02T00:00:00Z");
        old.set_json(
            "main",
            &paths::feedback_entry_path("sym_a", "f1"),
            &json!({
                "entry_id": "f1", "symbol_id": "sym_a", "symbol_qname": "a::b",
                "query": "q", "verdict": "useful", "author": "alice",
                "created_at": "2026-01-01T00:00:00Z",
            }),
            opts("feedback"),
        )
        .unwrap();
        old.set_json(
            "main",
            &paths::rebind_path("sym_old"),
            &json!({
                "from_symbol_id": "sym_old", "to_symbol_id": "sym_a", "to_qname": "a::b",
                "at": "2026-01-01T00:00:00Z", "by": "alice",
            }),
            opts("rebind"),
        )
        .unwrap();
    }

    let engine = Engine::open_sqlite(&db(&project)).unwrap();
    assert_eq!(engine.judgment_ref, JUDGMENT_REF);
    let repo = &engine.repo;
    assert!(repo.is_local_only(LOCAL_REF).unwrap());
    assert_eq!(ledger_ids(repo, JUDGMENT_REF), ["e1", "e2"]);
    for dir in ["feedback", "rebinds", "ledger-idx"] {
        let path = format!("/asd/v1/{dir}");
        assert_eq!(
            repo.get_tree(JUDGMENT_REF, &path).unwrap(),
            repo.get_tree(LOCAL_REF, &path).unwrap(),
            "{dir} must arrive whole"
        );
    }
    // The index stays local.
    assert!(repo.get_tree(JUDGMENT_REF, "/asd/v1/index").is_err());
    // The judgment ref's history is its root, not main's 25 commits.
    let history = repo.log(JUDGMENT_REF, 100).unwrap();
    assert!(history.len() <= 3, "{} commits", history.len());
    // The store records who it is.
    assert_eq!(
        repo.get_json(JUDGMENT_REF, "/asd/v1/store").unwrap()["layout"],
        2
    );

    // Opening again changes neither ref.
    let heads = (
        repo.head(LOCAL_REF).unwrap(),
        repo.head(JUDGMENT_REF).unwrap(),
    );
    drop(engine);
    let engine = Engine::open_sqlite(&db(&project)).unwrap();
    assert_eq!(
        (
            engine.repo.head(LOCAL_REF).unwrap(),
            engine.repo.head(JUDGMENT_REF).unwrap()
        ),
        heads
    );
}

/// Both layouts older binaries meet: the store kept its namespace (`main` is
/// shared), or moved to its id's (the directory namespace is theirs alone).
fn compat_round_trip(project: &Path) {
    {
        let old = older_binary(project);
        older_append(&old, "e1", "sym_a", "2026-01-01T00:00:00Z");
        older_append(&old, "doomed", "sym_a", "2026-01-01T00:00:00Z");
        older_append(&old, "moves", "sym_a", "2026-01-01T00:00:00Z");
    }

    // This build splits the store and writes judgment of its own.
    {
        let engine = Engine::open_sqlite(&db(project)).unwrap();
        AsgLedgerStore::from_engine(&engine)
            .append_entry(&engine.ref_name, &entry("from-new", "sym_c"), "bob")
            .unwrap();
    }

    // The next open mirrors it back for the older binary, which then adds an
    // entry, deletes one, and moves one (a rebind).
    drop(Engine::open_sqlite(&db(project)).unwrap());
    {
        let old = older_binary(project);
        assert!(
            ledger_ids(&old, "main").contains(&"from-new".to_string()),
            "an older binary must see this build's judgment"
        );
        assert!(
            old.get_json("main", &judgment_mirror_path()).is_ok(),
            "the mirror records its base"
        );
        // Older binaries read a symbol's ledger from the cache first, keyed
        // `main`: the mirrored entry is there too.
        let cached = agentstatedeveloper_core::SearchFtsDb::open(&db(project))
            .unwrap()
            .list_ledger_entries_for("sym_c", LOCAL_REF)
            .unwrap();
        assert_eq!(cached.len(), 1, "the cache older binaries read lacks it");
        older_append(&old, "from-old", "sym_b", "2026-02-01T00:00:00Z");
        old.delete(
            "main",
            &paths::ledger_entry_path("sym_a", "doomed"),
            opts("rm"),
        )
        .unwrap();
        old.delete(
            "main",
            &paths::ledger_entry_path("sym_a", "moves"),
            opts("mv"),
        )
        .unwrap();
        old.set_json(
            "main",
            &paths::ledger_entry_path("sym_z", "moves"),
            &entry_value(
                "moves",
                "sym_z",
                "2026-01-01T00:00:00Z",
                &["rebound-at:2026-02-02T00:00:00Z"],
            ),
            opts("mv"),
        )
        .unwrap();
    }

    let engine = Engine::open_sqlite(&db(project)).unwrap();
    let judgment = &engine.judgment_ref;
    assert_eq!(
        ledger_ids(&engine.repo, judgment),
        ["e1", "from-new", "from-old", "moves"]
    );
    assert!(
        engine
            .repo
            .get_json(judgment, &paths::ledger_entry_path("sym_z", "moves"))
            .is_ok(),
        "the move carries over"
    );
    assert_eq!(
        engine
            .repo
            .get_json(judgment, &paths::ledger_entry_index_path("moves"))
            .unwrap(),
        "sym_z"
    );
    // Reads through the store see all of it.
    let ledger = AsgLedgerStore::from_engine(&engine);
    assert_eq!(
        ledger
            .list_entries(&engine.ref_name, "sym_b")
            .unwrap()
            .len(),
        1
    );
    // And the older binary's copy matches again.
    let old = older_binary(project);
    assert_eq!(ledger_ids(&old, "main"), ledger_ids(&engine.repo, judgment));

    // Opening once more is a no-op.
    let heads = (
        engine.repo.head(JUDGMENT_REF).unwrap(),
        old.head("main").unwrap(),
    );
    drop(engine);
    let engine = Engine::open_sqlite(&db(project)).unwrap();
    assert_eq!(
        (
            engine.repo.head(JUDGMENT_REF).unwrap(),
            old.head("main").unwrap()
        ),
        heads
    );
}

#[test]
fn an_older_binary_sharing_main_stays_in_step() {
    let tmp = tempfile::tempdir().unwrap();
    compat_round_trip(&plain_project(tmp.path(), "App"));
}

#[test]
fn an_older_binary_in_the_directory_namespace_stays_in_step() {
    let tmp = tempfile::tempdir().unwrap();
    let project = checkout(tmp.path(), "App");
    compat_round_trip(&project);
    // The store's own local ref holds no judgment once it moved.
    let engine = Engine::open_sqlite(&db(&project)).unwrap();
    assert!(engine.identity.as_ref().unwrap().is_rehomed());
    assert!(ledger_ids(&engine.repo, LOCAL_REF).is_empty());
}

#[test]
fn feedback_lives_on_the_judgment_ref() {
    let engine = Engine::open_in_memory().unwrap();
    let store = AsgFeedbackStore::from_engine(&engine);
    let fb = agentstatedeveloper_core::schema::FeedbackEntry {
        entry_id: "f1".into(),
        symbol_id: "sym_a".into(),
        symbol_qname: "a::b".into(),
        query: "q".into(),
        verdict: agentstatedeveloper_core::schema::FeedbackVerdict::Useful,
        author: "bob".into(),
        created_at: chrono::Utc::now(),
        note: None,
        file_scope: None,
        expires_at: None,
        withdrawn_at: None,
        withdrawn_by: None,
        withdrawn_reason: None,
    };
    store.record(&engine.ref_name, &fb, "bob").unwrap();
    assert!(
        engine
            .repo
            .get_json(JUDGMENT_REF, &paths::feedback_entry_path("sym_a", "f1"))
            .is_ok()
    );
    assert!(
        engine
            .repo
            .get_json(LOCAL_REF, &paths::feedback_entry_path("sym_a", "f1"))
            .is_err()
    );
    assert_eq!(store.list_all(&engine.ref_name).unwrap().len(), 1);
}
