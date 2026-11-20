//! Plan W t-004: the judged-symbol table, and judgment that resolves without
//! (or despite) the local index.

use std::collections::HashMap;

use agentstatedeveloper_core::judged::{self, judged_symbols_root, read_table};
use agentstatedeveloper_core::layout::JUDGMENT_REF;
use agentstatedeveloper_core::schema::{Position, Symbol, SymbolKind};
use agentstatedeveloper_core::{
    AsgEffectStore, AsgIndexStore, AsgLedgerStore, Author, AuthorKind, Engine, IndexStore,
    LedgerEntry, LedgerKind, LedgerStore, assemble_symbol_context, paths,
};
use agentstategraph::CommitOptions;
use agentstategraph_core::IntentCategory;
use serde_json::json;

fn symbol(id: &str, qname: &str, file: &str) -> Symbol {
    Symbol {
        symbol_id: id.into(),
        symbol_fp: format!("fp_{id}"),
        qname: qname.into(),
        language: "python".into(),
        kind: SymbolKind::Function,
        file: file.into(),
        start: Position { line: 1, col: 0 },
        end: Position { line: 2, col: 0 },
        signature: None,
        doc: None,
    }
}

fn note(engine: &Engine, sid: &str, summary: &str) -> LedgerEntry {
    let e = LedgerEntry::new(
        sid,
        LedgerKind::Decision,
        summary,
        Author {
            kind: AuthorKind::Human,
            id: "alice".into(),
        },
    );
    AsgLedgerStore::from_engine(engine)
        .append_entry(&engine.ref_name, &e, "alice")
        .unwrap();
    e
}

#[test]
fn the_table_records_each_judged_symbol_the_index_holds() {
    let engine = Engine::open_in_memory().unwrap();
    let index = AsgIndexStore::from_engine(&engine);
    let judged = symbol("sym_a", "m.a", "m.py");
    index.put_symbol(&engine.ref_name, &judged, "t").unwrap();
    index
        .put_symbol(&engine.ref_name, &symbol("sym_b", "m.b", "m.py"), "t")
        .unwrap();
    let e = note(&engine, "sym_a", "a is load-bearing");
    // Judgment about a symbol this index doesn't hold gets no record here.
    note(&engine, "sym_elsewhere", "about a symbol on another branch");

    let counts = judged::refresh_from_index(&engine.repo, &engine.ref_name).unwrap();
    assert_eq!(counts.added, 1);
    let table = read_table(&engine.repo, JUDGMENT_REF);
    assert_eq!(table.keys().collect::<Vec<_>>(), ["sym_a"]);
    assert_eq!(table["sym_a"].qname, "m.a");
    assert_eq!(table["sym_a"].file, "m.py");

    // Unchanged: no commit.
    let head = engine.repo.head(JUDGMENT_REF).unwrap();
    judged::refresh_from_index(&engine.repo, &engine.ref_name).unwrap();
    assert_eq!(engine.repo.head(JUDGMENT_REF).unwrap(), head);

    // The symbol moved file: its record follows.
    index
        .put_symbol(&engine.ref_name, &symbol("sym_a", "m.a", "pkg/m.py"), "t")
        .unwrap();
    let counts = judged::refresh_from_index(&engine.repo, &engine.ref_name).unwrap();
    assert_eq!(counts.updated, 1);
    assert_eq!(
        read_table(&engine.repo, JUDGMENT_REF)["sym_a"].file,
        "pkg/m.py"
    );

    // Its judgment gone, the record goes too.
    engine
        .repo
        .delete(
            JUDGMENT_REF,
            &paths::ledger_entry_path("sym_a", &e.entry_id),
            CommitOptions::new("t", IntentCategory::Refine, "rm"),
        )
        .unwrap();
    let counts = judged::refresh_from_index(&engine.repo, &engine.ref_name).unwrap();
    assert_eq!(counts.removed, 1);
    assert!(read_table(&engine.repo, JUDGMENT_REF).is_empty());
}

/// Judgment another machine filed under its own id for `m.a`, whose
/// first index saw it in another file.
fn judgment_from_elsewhere(engine: &Engine) -> (Symbol, LedgerEntry) {
    let local = symbol("sym_here", "m.a", "m.py");
    AsgIndexStore::from_engine(engine)
        .put_symbol(&engine.ref_name, &local, "t")
        .unwrap();
    let e = note(engine, "sym_there", "decided on another machine");
    engine
        .repo
        .set_json(
            JUDGMENT_REF,
            &format!("{}/sym_there", judged_symbols_root()),
            &json!({
                "symbol_id": "sym_there", "qname": "m.a", "file": "old/m.py",
                "kind": "function", "language": "python",
                "at": "2026-01-01T00:00:00Z",
            }),
            CommitOptions::new("bob", IntentCategory::Refine, "pulled"),
        )
        .unwrap();
    (local, e)
}

#[test]
fn judgment_filed_under_another_id_shows_by_qname() {
    let engine = Engine::open_in_memory().unwrap();
    let (local, e) = judgment_from_elsewhere(&engine);

    assert_eq!(
        judged::aliases_of(&engine.repo, &engine.ref_name, JUDGMENT_REF, &local),
        ["sym_there"]
    );
    let id_map: HashMap<String, Symbol> = [(local.symbol_id.clone(), local.clone())].into();
    let ctx = assemble_symbol_context(
        &engine,
        &AsgIndexStore::from_engine(&engine),
        &AsgEffectStore::from_engine(&engine),
        &AsgLedgerStore::from_engine(&engine),
        &local,
        &id_map,
        false,
        None,
        None,
    )
    .unwrap();
    let text = ctx.to_string();
    assert!(text.contains(&e.summary), "{text}");

    // Conclusions export carries it, under the local qname.
    let gathered = agentstatedeveloper_core::conclusions_export::gather(&engine).unwrap();
    let exported: Vec<_> = gathered
        .buckets
        .values()
        .flatten()
        .filter(|r| r.id == e.entry_id)
        .collect();
    assert_eq!(exported.len(), 1);
    assert_eq!(exported[0].qname, "m.a");
    assert_eq!(exported[0].file, "m.py");
}

#[test]
fn judgment_filed_under_another_id_is_not_orphaned() {
    let engine = Engine::open_in_memory().unwrap();
    let (_, e) = judgment_from_elsewhere(&engine);
    // And one that really is orphaned, for contrast.
    let gone = note(&engine, "sym_gone", "its symbol is gone");

    let tagged =
        agentstatedeveloper_core::detect_orphaned_entries(&engine.repo, &engine.ref_name, "t")
            .unwrap();
    assert_eq!(tagged, 1);
    let ledger = AsgLedgerStore::from_engine(&engine);
    let kept = ledger.list_entries(&engine.ref_name, "sym_there").unwrap();
    assert!(
        !kept[0].tags.iter().any(|t| t == "orphaned"),
        "{:?}",
        kept[0].tags
    );
    assert_eq!(kept[0].entry_id, e.entry_id);
    let orphan = ledger.list_entries(&engine.ref_name, "sym_gone").unwrap();
    assert!(orphan[0].tags.iter().any(|t| t == "orphaned"));
    assert_eq!(orphan[0].entry_id, gone.entry_id);
}
