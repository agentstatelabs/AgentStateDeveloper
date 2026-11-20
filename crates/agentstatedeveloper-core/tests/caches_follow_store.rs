//! Plan W t-005: the judgment caches follow the store.

use agentstatedeveloper_core::caches::{self, key};
use agentstatedeveloper_core::layout::{JUDGMENT_REF, LOCAL_REF};
use agentstatedeveloper_core::{
    AsgLedgerStore, Author, AuthorKind, Engine, LedgerEntry, LedgerKind, LedgerStore, SearchFtsDb,
    paths,
};
use agentstategraph::CommitOptions;
use agentstategraph_core::IntentCategory;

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

/// A write that bypasses the caches, as a pull or another tool would.
fn write_behind_the_cache(engine: &Engine, e: &LedgerEntry) {
    engine
        .repo
        .set_json(
            JUDGMENT_REF,
            &paths::ledger_entry_path(&e.symbol_id, &e.entry_id),
            &serde_json::to_value(e).unwrap(),
            CommitOptions::new("hub", IntentCategory::Merge, "pulled"),
        )
        .unwrap();
}

fn cached_ids(fts: &SearchFtsDb, engine: &Engine) -> Vec<String> {
    let mut ids = fts
        .ledger_cache_entry_ids(&key(&engine.repo, JUDGMENT_REF))
        .unwrap();
    ids.sort();
    ids
}

fn open(dir: &tempfile::TempDir) -> (Engine, std::path::PathBuf) {
    let db = dir.path().join("App").join(".asd-state.db");
    std::fs::create_dir_all(db.parent().unwrap()).unwrap();
    (Engine::open_sqlite(&db).unwrap(), db)
}

#[test]
fn caches_are_keyed_by_namespace_and_ref() {
    let dir = tempfile::tempdir().unwrap();
    let (engine, db) = open(&dir);
    AsgLedgerStore::from_engine(&engine)
        .append_entry(&engine.ref_name, &entry("e1", "sym_a"), "alice")
        .unwrap();
    let fts = SearchFtsDb::open(&db).unwrap();
    assert_eq!(key(&engine.repo, JUDGMENT_REF), "App:judgment");
    assert_eq!(cached_ids(&fts, &engine), ["e1"]);
    // Nothing under the bare ref names older binaries use.
    assert!(fts.ledger_cache_entry_ids(JUDGMENT_REF).unwrap().is_empty());
}

#[test]
fn catching_up_follows_writes_the_cache_never_saw() {
    let dir = tempfile::tempdir().unwrap();
    let (engine, db) = open(&dir);
    let fts = SearchFtsDb::open(&db).unwrap();
    let ledger = AsgLedgerStore::from_engine(&engine);
    ledger
        .append_entry(&engine.ref_name, &entry("kept", "sym_a"), "alice")
        .unwrap();
    ledger
        .append_entry(&engine.ref_name, &entry("doomed", "sym_a"), "alice")
        .unwrap();
    caches::catch_up(&engine.repo, &fts, LOCAL_REF).unwrap();

    // Behind the cache's back: an entry added, one deleted, one moved.
    write_behind_the_cache(&engine, &entry("pulled", "sym_b"));
    engine
        .repo
        .delete(
            JUDGMENT_REF,
            &paths::ledger_entry_path("sym_a", "doomed"),
            CommitOptions::new("hub", IntentCategory::Merge, "pulled"),
        )
        .unwrap();
    engine
        .repo
        .delete(
            JUDGMENT_REF,
            &paths::ledger_entry_path("sym_a", "kept"),
            CommitOptions::new("hub", IntentCategory::Merge, "moved"),
        )
        .unwrap();
    write_behind_the_cache(&engine, &entry("kept", "sym_c"));

    let sync = caches::catch_up(&engine.repo, &fts, LOCAL_REF).unwrap();
    assert!(!sync.full && !sync.current, "{sync:?}");
    assert_eq!(sync.symbols, 3, "{sync:?}");
    assert_eq!(cached_ids(&fts, &engine), ["kept", "pulled"]);
    // The reads the cache answers see the same.
    assert_eq!(
        ledger
            .list_entries(&engine.ref_name, "sym_c")
            .unwrap()
            .len(),
        1
    );
    assert!(
        ledger
            .list_entries(&engine.ref_name, "sym_a")
            .unwrap()
            .is_empty()
    );
    // And again: nothing to do.
    assert!(
        caches::catch_up(&engine.repo, &fts, LOCAL_REF)
            .unwrap()
            .current
    );
}

#[test]
fn a_rebuild_drops_rows_the_tree_no_longer_holds() {
    let dir = tempfile::tempdir().unwrap();
    let (engine, db) = open(&dir);
    let fts = SearchFtsDb::open(&db).unwrap();
    AsgLedgerStore::from_engine(&engine)
        .append_entry(&engine.ref_name, &entry("live", "sym_a"), "alice")
        .unwrap();
    // Drift, as the add-only cache gathered it: a row for nothing.
    fts.upsert_ledger_entry(&entry("ghost", "sym_x"), &key(&engine.repo, JUDGMENT_REF))
        .unwrap();
    // An older binary's row stays theirs.
    fts.upsert_ledger_entry(&entry("theirs", "sym_y"), LOCAL_REF)
        .unwrap();

    let sync = caches::rebuild(&engine.repo, &fts, LOCAL_REF).unwrap();
    assert!(sync.full);
    assert_eq!(cached_ids(&fts, &engine), ["live"]);
    assert_eq!(fts.ledger_cache_entry_ids(LOCAL_REF).unwrap(), ["theirs"]);
}

#[test]
fn ledger_idx_is_rebuilt_from_the_ledger() {
    let engine = Engine::open_in_memory().unwrap();
    let ledger = AsgLedgerStore::from_engine(&engine);
    ledger
        .append_entry(&engine.ref_name, &entry("e1", "sym_a"), "alice")
        .unwrap();
    // Point e1 at the wrong symbol, and leave an index record for nothing.
    for (id, sid) in [("e1", "sym_wrong"), ("ghost", "sym_x")] {
        engine
            .repo
            .set_json(
                JUDGMENT_REF,
                &paths::ledger_entry_index_path(id),
                &serde_json::json!(sid),
                CommitOptions::new("t", IntentCategory::Refine, "corrupt"),
            )
            .unwrap();
    }
    assert_eq!(
        caches::rebuild_ledger_idx(&engine.repo, JUDGMENT_REF).unwrap(),
        2
    );
    let idx = engine
        .repo
        .get_json(JUDGMENT_REF, &paths::ledger_index_root())
        .unwrap();
    assert_eq!(idx, serde_json::json!({ "e1": "sym_a" }));
    assert_eq!(
        caches::rebuild_ledger_idx(&engine.repo, JUDGMENT_REF).unwrap(),
        0
    );
}

#[test]
fn opening_a_store_catches_its_caches_up() {
    let dir = tempfile::tempdir().unwrap();
    let db = {
        let (engine, db) = open(&dir);
        write_behind_the_cache(&engine, &entry("pulled", "sym_b"));
        db
    };
    let fts = SearchFtsDb::open(&db).unwrap();
    let engine = Engine::open_sqlite(&db).unwrap();
    assert_eq!(cached_ids(&fts, &engine), ["pulled"]);
}
