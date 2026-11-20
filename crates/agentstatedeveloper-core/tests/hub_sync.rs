//! Plan W t-006: a store's judgment syncs with a hub. Two checkouts of one
//! repository (two machines) push to and pull from a third store standing in
//! for the hub, through AgentStateGraph's in-process remote.

use std::path::{Path, PathBuf};
use std::process::Command;

use agentstatedeveloper_core::hub_sync::{self, PullSummary};
use agentstatedeveloper_core::layout::{JUDGMENT_REF, LOCAL_REF};
use agentstatedeveloper_core::{AsgLedgerStore, Engine, LedgerStore, paths};
use agentstategraph::sync::InProcessRemote;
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

/// A clone of the repository on one machine: its store lands in the
/// namespace the origin gives it, the same on every machine.
fn checkout(root: &Path, name: &str) -> PathBuf {
    let dir = root.join(name);
    std::fs::create_dir_all(&dir).unwrap();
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

fn open(project: &Path) -> Engine {
    Engine::open_sqlite(&db(project)).unwrap()
}

/// The hub's store.
fn hub(root: &Path) -> Repository {
    let storage = SqliteStorage::open(root.join("hub.db")).unwrap();
    let repo = Repository::new(Box::new(storage));
    repo.init().unwrap();
    repo
}

fn entry(id: &str, sid: &str, at: &str, tags: &[&str]) -> Value {
    json!({
        "entry_id": id,
        "symbol_id": sid,
        "kind": "decision",
        "summary": format!("{id} as of {at}"),
        "author": { "kind": "human", "id": "alice" },
        "created_at": "2026-01-01T00:00:00Z",
        "tags": tags,
    })
}

/// Write a revision of ledger entry `id` on the judgment ref, as ratify does:
/// the same entry, tagged with when it changed.
fn revise(engine: &Engine, id: &str, sid: &str, tag: &str) {
    engine
        .repo
        .set_json(
            JUDGMENT_REF,
            &paths::ledger_entry_path(sid, id),
            &entry(id, sid, tag, &[tag]),
            CommitOptions::new("alice", IntentCategory::Refine, format!("revise {id}")),
        )
        .unwrap();
}

fn append(engine: &Engine, id: &str, sid: &str) {
    let e = serde_json::from_value(entry(id, sid, "first", &[])).unwrap();
    AsgLedgerStore::from_engine(engine)
        .append_entry(&engine.ref_name, &e, "alice")
        .unwrap();
}

fn tags_of(engine: &Engine, id: &str, sid: &str) -> Value {
    engine
        .repo
        .get_json(JUDGMENT_REF, &paths::ledger_entry_path(sid, id))
        .unwrap()["tags"]
        .clone()
}

fn pull(engine: &Engine, hub: &Repository) -> PullSummary {
    hub_sync::pull(engine, "hub", &InProcessRemote::new(hub), "alice").unwrap()
}

fn push(engine: &Engine, hub: &Repository) {
    let pushed = hub_sync::push(engine, "hub", &InProcessRemote::new(hub)).unwrap();
    assert!(pushed.pushed, "{pushed:?}");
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
fn judgment_goes_from_one_machine_to_another_and_only_judgment() {
    let tmp = tempfile::tempdir().unwrap();
    let hub = hub(tmp.path());
    let (laptop, desktop) = (
        checkout(tmp.path(), "laptop"),
        checkout(tmp.path(), "desktop"),
    );

    let ns = {
        let a = open(&laptop);
        a.repo
            .set_json(
                LOCAL_REF,
                "/asd/v1/index/by-qname/app::f",
                &json!({ "sid": "sym_a" }),
                CommitOptions::new("asd", IntentCategory::Checkpoint, "index"),
            )
            .unwrap();
        append(&a, "e1", "sym_a");
        let st = hub_sync::status(&a.repo, "hub").unwrap();
        assert_eq!(st.state, "not_pushed");
        assert!(st.ahead > 0);
        push(&a, &hub);
        assert_eq!(
            hub_sync::status(&a.repo, "hub").unwrap().state,
            "up_to_date"
        );
        a.identity.as_ref().unwrap().namespace.clone()
    };

    // The hub holds the repository's judgment ref, in its namespace, and
    // nothing of the index.
    let on_hub = hub.fork_namespace(ns.clone());
    assert_eq!(ledger_ids(&on_hub, JUDGMENT_REF), ["e1"]);
    assert!(on_hub.head(LOCAL_REF).is_err(), "the index never leaves");

    // The desktop's own judgment began on its own: its first pull joins them.
    let b = open(&desktop);
    append(&b, "e2", "sym_b");
    let pulled = pull(&b, &hub);
    assert_eq!(pulled.outcome, "merged", "{pulled:?}");
    assert_eq!(ledger_ids(&b.repo, JUDGMENT_REF), ["e1", "e2"]);
    // The judgment caches caught up: reads through the store see e1.
    assert_eq!(
        AsgLedgerStore::from_engine(&b)
            .list_entries(&b.ref_name, "sym_a")
            .unwrap()
            .len(),
        1
    );
    assert_eq!(hub_sync::status(&b.repo, "hub").unwrap().state, "ahead");
    push(&b, &hub);

    let a = open(&laptop);
    assert_eq!(
        hub_sync::status(&a.repo, "hub").unwrap().state,
        "up_to_date"
    );
    let pulled = pull(&a, &hub);
    assert_eq!(pulled.outcome, "fast_forward", "{pulled:?}");
    assert_eq!(ledger_ids(&a.repo, JUDGMENT_REF), ["e1", "e2"]);
    assert_eq!(
        hub_sync::status(&a.repo, "hub").unwrap().state,
        "up_to_date"
    );
    // Nothing more to take.
    assert_eq!(pull(&a, &hub).outcome, "up_to_date");
}

#[test]
fn records_both_machines_changed_take_the_newer_revision_either_way() {
    let tmp = tempfile::tempdir().unwrap();
    let hub = hub(tmp.path());
    let (laptop, desktop) = (
        checkout(tmp.path(), "laptop"),
        checkout(tmp.path(), "desktop"),
    );
    {
        let a = open(&laptop);
        append(&a, "e1", "sym_a");
        append(&a, "e2", "sym_a");
        push(&a, &hub);
    }
    {
        let b = open(&desktop);
        pull(&b, &hub);
    }

    // Both revise e1 and e2 offline. The laptop's e1 is newer; the
    // desktop's e2 is.
    {
        let a = open(&laptop);
        revise(&a, "e1", "sym_a", "approved-at:2026-03-05T00:00:00Z");
        revise(&a, "e2", "sym_a", "approved-at:2026-03-01T00:00:00Z");
        push(&a, &hub);
    }
    let b = open(&desktop);
    revise(&b, "e1", "sym_a", "withdrawn-at:2026-03-02T00:00:00Z");
    revise(&b, "e2", "sym_a", "withdrawn-at:2026-03-06T00:00:00Z");
    append(&b, "e3", "sym_b");

    // The hub moved: the desktop's push is refused until it pulls. Status
    // doesn't ask the hub, so it shows only what the desktop has to send.
    let err = hub_sync::push(&b, "hub", &InProcessRemote::new(&hub)).unwrap_err();
    assert!(err.to_string().contains("asd pull"), "{err}");
    assert_eq!(hub_sync::status(&b.repo, "hub").unwrap().state, "ahead");

    let pulled = pull(&b, &hub);
    assert_eq!(pulled.outcome, "folded", "{pulled:?}");
    // The hub's newer e1 came in; the desktop's newer e2 stayed.
    assert_eq!(
        tags_of(&b, "e1", "sym_a"),
        json!(["approved-at:2026-03-05T00:00:00Z"])
    );
    assert_eq!(
        tags_of(&b, "e2", "sym_a"),
        json!(["withdrawn-at:2026-03-06T00:00:00Z"])
    );
    assert_eq!(ledger_ids(&b.repo, JUDGMENT_REF), ["e1", "e2", "e3"]);
    // The merge descends from the hub's head, so the push is a fast-forward.
    assert_eq!(hub_sync::status(&b.repo, "hub").unwrap().state, "ahead");
    push(&b, &hub);
    drop(b);

    let a = open(&laptop);
    assert_eq!(pull(&a, &hub).outcome, "fast_forward");
    assert_eq!(
        tags_of(&a, "e1", "sym_a"),
        json!(["approved-at:2026-03-05T00:00:00Z"])
    );
    assert_eq!(
        tags_of(&a, "e2", "sym_a"),
        json!(["withdrawn-at:2026-03-06T00:00:00Z"])
    );
    assert_eq!(ledger_ids(&a.repo, JUDGMENT_REF), ["e1", "e2", "e3"]);
    // ledger-idx follows the merged ledger.
    assert_eq!(
        a.repo
            .get_json(JUDGMENT_REF, &paths::ledger_entry_index_path("e3"))
            .unwrap(),
        "sym_b"
    );
    assert_eq!(
        hub_sync::status(&a.repo, "hub").unwrap().state,
        "up_to_date"
    );
}

#[test]
fn an_older_binary_reads_what_a_pull_brought() {
    let tmp = tempfile::tempdir().unwrap();
    let hub = hub(tmp.path());
    let (laptop, desktop) = (
        checkout(tmp.path(), "laptop"),
        checkout(tmp.path(), "desktop"),
    );
    {
        let a = open(&laptop);
        append(&a, "e1", "sym_a");
        push(&a, &hub);
    }
    // The desktop's store is one asd 1.4.x has used (its hooks still run
    // it): 1.4.x opens the namespace named after the directory and reads
    // everything on `main`.
    let older = || {
        let storage = SqliteStorage::open(db(&desktop)).unwrap();
        let repo =
            Repository::new(Box::new(storage)).with_namespace(Namespace::new("desktop").unwrap());
        repo.init().unwrap();
        repo
    };
    drop(older());
    {
        let b = open(&desktop);
        assert_eq!(pull(&b, &hub).outcome, "merged");
        // Dropping the engine keeps asd 1.4.x's namespace in step.
    }
    assert_eq!(ledger_ids(&older(), "main"), ["e1"]);
}

#[test]
fn a_hub_without_this_repositorys_judgment_has_nothing_to_pull() {
    let tmp = tempfile::tempdir().unwrap();
    let hub = hub(tmp.path());
    let a = open(&checkout(tmp.path(), "laptop"));
    let pulled = pull(&a, &hub);
    assert_eq!(pulled.outcome, "nothing_to_pull");
    assert_eq!(
        hub_sync::status(&a.repo, "hub").unwrap().state,
        "not_pushed"
    );
}
