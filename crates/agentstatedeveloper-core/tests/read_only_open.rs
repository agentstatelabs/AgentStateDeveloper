//! Plan W t-008: a store opened read-only is read as it is, and opening it
//! writes nothing.

use std::path::{Path, PathBuf};

use agentstatedeveloper_core::layout::{JUDGMENT_REF, LOCAL_REF};
use agentstatedeveloper_core::{
    AsgLedgerStore, Author, AuthorKind, Engine, LedgerEntry, LedgerKind, LedgerStore, paths,
};
use agentstategraph::{CommitOptions, Repository};
use agentstategraph_core::{IntentCategory, Namespace};
use agentstategraph_storage::SqliteStorage;

fn entry(id: &str, sid: &str) -> LedgerEntry {
    let mut e = LedgerEntry::new(
        sid,
        LedgerKind::Decision,
        format!("{id} on {sid}"),
        Author {
            kind: AuthorKind::Human,
            id: "alice".into(),
        },
    );
    e.entry_id = id.into();
    e
}

fn project(root: &Path) -> PathBuf {
    let dir = root.join("App");
    std::fs::create_dir_all(&dir).unwrap();
    dir.join(".asd-state.db")
}

/// Every ref and the commit, object and cache-meta counts: what any write
/// would change.
fn fingerprint(
    db: &Path,
) -> (
    Vec<(String, String, Vec<u8>)>,
    i64,
    i64,
    Vec<(String, String)>,
) {
    let c = rusqlite::Connection::open_with_flags(db, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)
        .unwrap();
    let refs = c
        .prepare("SELECT namespace, name, target FROM refs ORDER BY namespace, name")
        .unwrap()
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
        .unwrap()
        .collect::<rusqlite::Result<Vec<_>>>()
        .unwrap();
    let commits = c
        .query_row("SELECT COUNT(*) FROM commits", [], |r| r.get(0))
        .unwrap();
    let objects = c
        .query_row("SELECT COUNT(*) FROM objects", [], |r| r.get(0))
        .unwrap();
    let meta = c
        .prepare("SELECT key, value FROM asd_index_meta ORDER BY key")
        .map(|mut s| {
            s.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
                .unwrap()
                .collect::<rusqlite::Result<Vec<_>>>()
                .unwrap()
        })
        .unwrap_or_default();
    (refs, commits, objects, meta)
}

#[test]
fn opening_a_split_store_read_only_writes_nothing() {
    let tmp = tempfile::tempdir().unwrap();
    let db = project(tmp.path());
    {
        let engine = Engine::open_sqlite(&db).unwrap();
        AsgLedgerStore::from_engine(&engine)
            .append_entry(&engine.ref_name, &entry("e1", "sym_a"), "alice")
            .unwrap();
    }
    let before = fingerprint(&db);

    let engine = Engine::open_read_only(&db).unwrap();
    assert!(engine.read_only);
    assert_eq!(engine.judgment_ref, JUDGMENT_REF);
    let ledger = AsgLedgerStore::from_engine(&engine);
    assert_eq!(
        ledger
            .list_entries(&engine.ref_name, "sym_a")
            .unwrap()
            .len(),
        1
    );
    drop(engine);
    assert_eq!(fingerprint(&db), before);
}

#[test]
fn a_store_no_build_has_split_is_read_as_it_is() {
    let tmp = tempfile::tempdir().unwrap();
    let db = project(tmp.path());
    {
        // As asd 1.4.x left it: everything on `main` of the directory namespace.
        let storage = SqliteStorage::open(&db).unwrap();
        let old = Repository::new(Box::new(storage)).with_namespace(Namespace::new("App").unwrap());
        old.init().unwrap();
        old.set_json(
            "main",
            &paths::ledger_entry_path("sym_a", "e1"),
            &serde_json::to_value(entry("e1", "sym_a")).unwrap(),
            CommitOptions::new("alice", IntentCategory::Refine, "ledger"),
        )
        .unwrap();
    }
    let before = fingerprint(&db);

    let engine = Engine::open_read_only(&db).unwrap();
    assert_eq!(engine.judgment_ref, LOCAL_REF);
    assert_eq!(
        AsgLedgerStore::from_engine(&engine)
            .list_entries(&engine.ref_name, "sym_a")
            .unwrap()
            .len(),
        1
    );
    drop(engine);
    assert_eq!(
        fingerprint(&db),
        before,
        "a read-only open must not split it"
    );
}

#[test]
fn stale_judgment_caches_are_not_read() {
    let tmp = tempfile::tempdir().unwrap();
    let db = project(tmp.path());
    {
        let engine = Engine::open_sqlite(&db).unwrap();
        AsgLedgerStore::from_engine(&engine)
            .append_entry(&engine.ref_name, &entry("e1", "sym_a"), "alice")
            .unwrap();
        // A pull lands behind the cache's back, and nothing read-write opens
        // the store before a reader does.
        engine
            .repo
            .set_json(
                JUDGMENT_REF,
                &paths::ledger_entry_path("sym_a", "pulled"),
                &serde_json::to_value(entry("pulled", "sym_a")).unwrap(),
                CommitOptions::new("hub", IntentCategory::Merge, "pulled"),
            )
            .unwrap();
    }
    let engine = Engine::open_read_only(&db).unwrap();
    let ids: Vec<String> = AsgLedgerStore::from_engine(&engine)
        .list_entries(&engine.ref_name, "sym_a")
        .unwrap()
        .into_iter()
        .map(|e| e.entry_id)
        .collect();
    assert_eq!(ids.len(), 2, "{ids:?}");
}

#[test]
fn a_missing_store_is_an_error_and_nothing_is_created() {
    let tmp = tempfile::tempdir().unwrap();
    let db = project(tmp.path());
    assert!(Engine::open_read_only(&db).is_err());
    assert!(!db.exists());
}

#[test]
fn a_reader_can_name_the_namespace() {
    let tmp = tempfile::tempdir().unwrap();
    let db = project(tmp.path());
    {
        let engine = Engine::open_sqlite(&db).unwrap();
        AsgLedgerStore::from_engine(&engine)
            .append_entry(&engine.ref_name, &entry("e1", "sym_a"), "alice")
            .unwrap();
    }
    // A hub serving a store it holds under another path names it.
    let elsewhere = tmp.path().join("hub").join("tenant-1.db");
    std::fs::create_dir_all(elsewhere.parent().unwrap()).unwrap();
    std::fs::copy(&db, &elsewhere).unwrap();
    let engine = Engine::open_read_only_in(&elsewhere, "App").unwrap();
    assert_eq!(engine.repo.namespace().as_str(), "App");
    assert!(Engine::open_read_only_in(&elsewhere, "nope").is_err());
}
