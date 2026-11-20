//! Plan W t-003: declared effects and runtime evidence are judgment; inferred
//! effects stay on the local ref; reads see both.

use std::path::{Path, PathBuf};
use std::process::Command;

use agentstatedeveloper_core::layout::{JUDGMENT_REF, LOCAL_REF};
use agentstatedeveloper_core::schema::{
    Effect, EffectCategory, EffectDecl, RuntimeEvidence, Verification, VerificationSource,
    VerificationStatus,
};
use agentstatedeveloper_core::{AsgEffectStore, EffectStore, Engine, paths};
use agentstategraph::{CommitOptions, Repository};
use agentstategraph_core::{IntentCategory, Namespace};
use agentstategraph_storage::SqliteStorage;
use chrono::{TimeZone, Utc};
use serde_json::{Value, json};

fn inferred(category: EffectCategory) -> Effect {
    Effect {
        adapter: Some("python".into()),
        ..Effect::new(category)
    }
}

fn by_hand(category: EffectCategory) -> Effect {
    Effect {
        note: Some("declared".into()),
        ..Effect::new(category)
    }
}

fn static_check(status: VerificationStatus, mismatches: usize) -> Verification {
    Verification {
        by: VerificationSource::StaticChecker,
        at: Utc.with_ymd_and_hms(2026, 1, 1, 0, 0, 0).unwrap(),
        status,
        mismatches: (0..mismatches)
            .map(|_| agentstatedeveloper_core::schema::Mismatch {
                kind: "declared_not_inferred".into(),
                effect: EffectCategory::IoNetOut,
                detected_in: None,
                note: None,
            })
            .collect(),
    }
}

fn decl(sid: &str, declared: Vec<Effect>, verification: Option<Verification>) -> EffectDecl {
    EffectDecl {
        symbol_id: sid.into(),
        declared,
        transitive: Vec::new(),
        verification,
        confidence: None,
        runtime: None,
        matched_policy: None,
    }
}

fn runtime() -> RuntimeEvidence {
    RuntimeEvidence {
        confirmations: 3,
        contradictions: 0,
        prior: 0.5,
        last_trace_id: Some("trc_1".into()),
        last_observed_at: Utc.with_ymd_and_hms(2026, 2, 1, 0, 0, 0).unwrap(),
    }
}

fn categories(d: &EffectDecl) -> Vec<String> {
    d.declared
        .iter()
        .map(|e| e.effect.as_str().to_string())
        .collect()
}

#[test]
fn a_declaration_is_judgment_and_inference_stays_local() {
    let engine = Engine::open_in_memory().unwrap();
    let store = AsgEffectStore::from_engine(&engine);

    // The index's inference: no judgment.
    store
        .put_effects(
            &engine.ref_name,
            "sym_a",
            &decl("sym_a", vec![inferred(EffectCategory::IoFsRead)], None),
            "index",
        )
        .unwrap();
    assert!(
        engine
            .repo
            .get_json(JUDGMENT_REF, &paths::effects_declared_path("sym_a"))
            .is_err()
    );

    // A declaration by hand: judgment, and the local record keeps all of it.
    store
        .put_effects(
            &engine.ref_name,
            "sym_a",
            &decl("sym_a", vec![by_hand(EffectCategory::IoNetOut)], None),
            "alice",
        )
        .unwrap();
    let declared = engine
        .repo
        .get_json(JUDGMENT_REF, &paths::effects_declared_path("sym_a"))
        .unwrap();
    assert_eq!(declared["declared"][0]["effect"], "io.net.out");
    assert!(
        engine
            .repo
            .get_json(LOCAL_REF, &paths::effects_path("sym_a"))
            .is_ok()
    );
    let seen = store
        .get_effects(&engine.ref_name, "sym_a")
        .unwrap()
        .unwrap();
    assert_eq!(categories(&seen), ["io.net.out"]);

    // Writing the same declaration again commits nothing to the judgment ref.
    let head = engine.repo.head(JUDGMENT_REF).unwrap();
    store
        .put_effects(
            &engine.ref_name,
            "sym_a",
            &decl("sym_a", vec![by_hand(EffectCategory::IoNetOut)], None),
            "alice",
        )
        .unwrap();
    assert_eq!(engine.repo.head(JUDGMENT_REF).unwrap(), head);
}

#[test]
fn runtime_evidence_is_judgment() {
    let engine = Engine::open_in_memory().unwrap();
    let store = AsgEffectStore::from_engine(&engine);
    let mut d = decl("sym_a", vec![inferred(EffectCategory::IoFsRead)], None);
    d.runtime = Some(runtime());
    d.verification = Some(Verification {
        by: VerificationSource::RuntimeTracer,
        at: Utc.with_ymd_and_hms(2026, 2, 1, 0, 0, 0).unwrap(),
        status: VerificationStatus::Ok,
        mismatches: Vec::new(),
    });
    d.confidence = Some(0.8);
    store
        .put_effects(&engine.ref_name, "sym_a", &d, "trace")
        .unwrap();
    let ev = engine
        .repo
        .get_json(JUDGMENT_REF, &paths::effect_evidence_path("sym_a"))
        .unwrap();
    assert_eq!(ev["runtime"]["confirmations"], 3);
    assert_eq!(ev["verification"]["by"], "runtime-tracer");
    assert_eq!(ev["confidence"], 0.8);
    // No declaration: the effects were inferred.
    assert!(
        engine
            .repo
            .get_json(JUDGMENT_REF, &paths::effects_declared_path("sym_a"))
            .is_err()
    );
}

#[test]
fn judgment_from_elsewhere_shows_over_the_local_record() {
    // Another machine's declaration arrives on the judgment ref (a fold, a
    // pull); this machine's record holds only its inference.
    let engine = Engine::open_in_memory().unwrap();
    engine
        .repo
        .set_json(
            LOCAL_REF,
            &paths::effects_path("sym_a"),
            &serde_json::to_value(decl(
                "sym_a",
                vec![inferred(EffectCategory::IoFsRead)],
                None,
            ))
            .unwrap(),
            CommitOptions::new("index", IntentCategory::Checkpoint, "index"),
        )
        .unwrap();
    engine
        .repo
        .set_json(
            JUDGMENT_REF,
            &paths::effects_declared_path("sym_a"),
            &json!({
                "symbol_id": "sym_a",
                "declared": [{ "effect": "io.net.out", "note": "from bob" }],
                "at": "2026-03-01T00:00:00Z",
            }),
            CommitOptions::new("bob", IntentCategory::Refine, "pulled"),
        )
        .unwrap();
    // And a symbol this machine hasn't indexed at all.
    engine
        .repo
        .set_json(
            JUDGMENT_REF,
            &paths::effect_evidence_path("sym_b"),
            &json!({
                "symbol_id": "sym_b",
                "runtime": serde_json::to_value(runtime()).unwrap(),
                "at": "2026-02-01T00:00:00Z",
            }),
            CommitOptions::new("bob", IntentCategory::Refine, "pulled"),
        )
        .unwrap();

    let store = AsgEffectStore::new(&engine.repo);
    let a = store
        .get_effects(&engine.ref_name, "sym_a")
        .unwrap()
        .unwrap();
    assert_eq!(categories(&a), ["io.net.out"]);
    let b = store
        .get_effects(&engine.ref_name, "sym_b")
        .unwrap()
        .unwrap();
    assert_eq!(b.runtime.unwrap().confirmations, 3);

    let all: std::collections::BTreeMap<String, EffectDecl> =
        agentstatedeveloper_core::list_all_effect_decls(&engine.repo, &engine.ref_name)
            .unwrap()
            .into_iter()
            .collect();
    assert_eq!(categories(&all["sym_a"]), ["io.net.out"]);
    assert!(all.contains_key("sym_b"));
}

fn git(dir: &Path, args: &[&str]) {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .output()
        .expect("run git");
    assert!(out.status.success(), "git {args:?}: {out:?}");
}

fn older_binary(project: &Path) -> Repository {
    let name = project.file_name().unwrap().to_str().unwrap();
    let storage = SqliteStorage::open(&project.join(".asd-state.db")).unwrap();
    let repo = Repository::new(Box::new(storage)).with_namespace(Namespace::new(name).unwrap());
    repo.init().unwrap();
    repo
}

fn older_put(repo: &Repository, d: &EffectDecl) {
    repo.set_json(
        "main",
        &paths::effects_path(&d.symbol_id),
        &serde_json::to_value(d).unwrap(),
        CommitOptions::new("old", IntentCategory::Refine, "effects"),
    )
    .unwrap();
}

/// A store as asd 1.4.x left it: unstamped inference, a declaration the
/// index has checked, runtime evidence, and edge evidence under `index/`.
fn older_store(project: &Path) {
    let old = older_binary(project);
    // Inference from before stamping: its check found nothing to report.
    older_put(
        &old,
        &decl(
            "sym_inferred",
            vec![Effect::new(EffectCategory::IoFsRead)],
            Some(static_check(VerificationStatus::Ok, 0)),
        ),
    );
    // A declaration the index disagrees with.
    older_put(
        &old,
        &decl(
            "sym_declared",
            vec![by_hand(EffectCategory::IoNetOut)],
            Some(static_check(VerificationStatus::Mismatch, 1)),
        ),
    );
    let mut traced = decl("sym_traced", vec![inferred(EffectCategory::IoFsRead)], None);
    traced.runtime = Some(runtime());
    older_put(&old, &traced);
    old.set_json(
        "main",
        &paths::edge_evidence_path(&paths::legacy_edge_evidence_root(), "sym_a", "sym_b"),
        &json!({
            "from_symbol_id": "sym_a", "to_symbol_id": "sym_b", "static_known": true,
            "confirmations": 2, "prior": 0.7,
            "last_observed_at": "2026-02-01T00:00:00Z",
        }),
        CommitOptions::new("old", IntentCategory::Explore, "edge"),
    )
    .unwrap();
}

fn judgment_keys(engine: &Engine, dir: &str) -> Vec<String> {
    let mut keys: Vec<String> = engine
        .repo
        .get_tree(&engine.judgment_ref, &format!("/asd/v1/{dir}"))
        .ok()
        .and_then(|t| t.as_object().map(|m| m.keys().cloned().collect()))
        .unwrap_or_default();
    keys.sort();
    keys
}

#[test]
fn an_older_store_splits_its_effects_judgment_out() {
    let tmp = tempfile::tempdir().unwrap();
    let project = tmp.path().join("App");
    std::fs::create_dir_all(&project).unwrap();
    older_store(&project);

    let engine = Engine::open_sqlite(&project.join(".asd-state.db")).unwrap();
    assert_eq!(judgment_keys(&engine, "effects-declared"), ["sym_declared"]);
    assert_eq!(judgment_keys(&engine, "evidence"), ["sym_traced"]);
    assert_eq!(judgment_keys(&engine, "edge-evidence"), ["sym_a"]);
    // Reads are what they were.
    let store = AsgEffectStore::from_engine(&engine);
    let declared = store
        .get_effects(&engine.ref_name, "sym_declared")
        .unwrap()
        .unwrap();
    assert_eq!(categories(&declared), ["io.net.out"]);
    let inferred = store
        .get_effects(&engine.ref_name, "sym_inferred")
        .unwrap()
        .unwrap();
    assert_eq!(categories(&inferred), ["io.fs.read"]);
    // Edge evidence is read from its new place.
    let (at, root) =
        agentstatedeveloper_core::layout::edge_evidence_root(&engine.repo, &engine.ref_name);
    assert_eq!(at, JUDGMENT_REF);
    assert!(
        engine
            .repo
            .get_json(at, &paths::edge_evidence_path(&root, "sym_a", "sym_b"))
            .is_ok()
    );
}

/// Effects an older binary declares after the split arrive in the judgment
/// ref, and effects this build declares reach the older binary's records.
fn effects_round_trip(project: &Path) {
    older_store(project);
    drop(Engine::open_sqlite(&project.join(".asd-state.db")).unwrap());

    {
        let old = older_binary(project);
        older_put(
            &old,
            &decl(
                "sym_old_decl",
                vec![by_hand(EffectCategory::IoDbWrite)],
                Some(static_check(VerificationStatus::Mismatch, 1)),
            ),
        );
    }
    {
        let engine = Engine::open_sqlite(&project.join(".asd-state.db")).unwrap();
        assert!(
            judgment_keys(&engine, "effects-declared").contains(&"sym_old_decl".to_string()),
            "an older binary's declaration must reach the judgment ref"
        );
        AsgEffectStore::from_engine(&engine)
            .put_effects(
                &engine.ref_name,
                "sym_new_decl",
                &decl(
                    "sym_new_decl",
                    vec![by_hand(EffectCategory::IoFsWrite)],
                    None,
                ),
                "bob",
            )
            .unwrap();
    }
    let old = older_binary(project);
    let record = old
        .get_json("main", &paths::effects_path("sym_new_decl"))
        .unwrap();
    assert_eq!(record["declared"][0]["effect"], "io.fs.write");
}

#[test]
fn effects_stay_in_step_with_an_older_binary_sharing_main() {
    let tmp = tempfile::tempdir().unwrap();
    let project = tmp.path().join("App");
    std::fs::create_dir_all(&project).unwrap();
    effects_round_trip(&project);
}

#[test]
fn effects_stay_in_step_with_an_older_binary_in_the_directory_namespace() {
    let tmp = tempfile::tempdir().unwrap();
    let project: PathBuf = tmp.path().join("App");
    std::fs::create_dir_all(&project).unwrap();
    git(&project, &["init", "-q"]);
    git(
        &project,
        &[
            "remote",
            "add",
            "origin",
            "git@gitlab.example.com:team/app.git",
        ],
    );
    effects_round_trip(&project);
    // The store's own local ref keeps no edge evidence once it moved.
    let engine = Engine::open_sqlite(&project.join(".asd-state.db")).unwrap();
    assert!(
        engine
            .repo
            .get_tree(LOCAL_REF, &paths::legacy_edge_evidence_root())
            .is_err()
    );
    let _: Value = engine
        .repo
        .get_json(&engine.judgment_ref, &paths::edge_evidence_root())
        .unwrap();
}
