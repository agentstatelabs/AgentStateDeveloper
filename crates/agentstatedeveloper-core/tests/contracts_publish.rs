//! Plan W t-009: each repository publishes its contract manifest to the hub,
//! so cross-repo impact can be matched from the hub's store alone, with no
//! repository's index there.

use std::path::{Path, PathBuf};
use std::process::Command;

use agentstatedeveloper_core::Engine;
use agentstatedeveloper_core::contracts::{self, CONTRACTS_REF};
use agentstatedeveloper_core::cross_service::{
    Direction, ServiceEndpoint, Transport, contract_hash, federated_edges,
};
use agentstatedeveloper_core::layout::LOCAL_REF;
use agentstategraph::sync::InProcessRemote;
use agentstategraph::{CommitOptions, Repository};
use agentstategraph_core::IntentCategory;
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

fn checkout(root: &Path, name: &str, origin: &str) -> PathBuf {
    let dir = root.join(name);
    std::fs::create_dir_all(&dir).unwrap();
    git(&dir, &["init", "-q"]);
    git(&dir, &["remote", "add", "origin", origin]);
    dir
}

fn open(project: &Path) -> Engine {
    Engine::open_sqlite(&project.join(".asd-state.db")).unwrap()
}

fn hub(root: &Path) -> Repository {
    let repo = Repository::new(Box::new(SqliteStorage::open(root.join("hub.db")).unwrap()));
    repo.init().unwrap();
    repo
}

/// Index an endpoint the way `asd index` files one, on the local ref: the
/// whole `contract_hash → repo_id → symbol_id` tree in one write (a repo id
/// holds `/`, so it's a key, never a path).
fn index_endpoint(engine: &Engine, direction: Direction, contract: &str, qname: &str) {
    let repo_id = engine.identity.as_ref().unwrap().store_id.clone();
    let sid = format!("sym_{}", qname.replace('.', "_"));
    let ep = ServiceEndpoint {
        transport: Transport::Http,
        direction,
        contract: contract.to_string(),
        repo_id: repo_id.clone(),
        symbol_id: sid.clone(),
        qname: qname.to_string(),
        file: format!("{qname}.py"),
        line: 3,
        confidence: 0.9,
        note: None,
    };
    let root = "/asd/v1/index/endpoints";
    let mut tree = engine
        .repo
        .get_tree(LOCAL_REF, root)
        .ok()
        .and_then(|t| t.as_object().cloned())
        .unwrap_or_default();
    tree.entry(contract_hash(contract))
        .or_insert_with(|| json!({}))
        .as_object_mut()
        .unwrap()
        .entry(repo_id)
        .or_insert_with(|| json!({}))
        .as_object_mut()
        .unwrap()
        .insert(sid, serde_json::to_value(&ep).unwrap());
    engine
        .repo
        .set_json(
            LOCAL_REF,
            root,
            &Value::Object(tree),
            CommitOptions::new("asd", IntentCategory::Checkpoint, "index"),
        )
        .unwrap();
}

fn publish(engine: &Engine, hub: &Repository) -> &'static str {
    contracts::publish(engine, "hub", &InProcessRemote::new(hub), "asd")
        .unwrap()
        .outcome
}

#[test]
fn the_hub_matches_contracts_across_repositories_without_their_indexes() {
    let tmp = tempfile::tempdir().unwrap();
    let hub = hub(tmp.path());
    let web = open(&checkout(
        tmp.path(),
        "web",
        "git@gitlab.example.com:shop/web.git",
    ));
    let api = open(&checkout(
        tmp.path(),
        "api",
        "git@gitlab.example.com:shop/api.git",
    ));
    index_endpoint(
        &web,
        Direction::Outbound,
        "http:GET /orders/{}",
        "web.client.order",
    );
    index_endpoint(
        &web,
        Direction::Outbound,
        "http:GET /nobody/serves/this",
        "web.client.ghost",
    );
    index_endpoint(
        &api,
        Direction::Inbound,
        "http:GET /orders/{}",
        "api.routes.order",
    );
    assert_eq!(publish(&web, &hub), "published");
    assert_eq!(publish(&api, &hub), "published");
    // Nothing changed: nothing new to send.
    assert_eq!(publish(&api, &hub), "unchanged");

    let published = contracts::published(&hub).unwrap();
    assert_eq!(published.len(), 2, "{published:?}");
    let api_manifest = &published
        .iter()
        .find(|(_, m)| m.repo_id.ends_with("shop/api"))
        .unwrap()
        .1;
    assert_eq!(api_manifest.endpoints.len(), 1);
    let manifests: Vec<_> = published
        .iter()
        .map(|(_, m)| m.service_manifest())
        .collect();
    let edges = federated_edges(&manifests, true);
    assert_eq!(edges.len(), 1, "{edges:?}");
    assert_eq!(edges[0].from.qname, "web.client.order");
    assert_eq!(edges[0].to.qname, "api.routes.order");

    // The hub holds each repository's contracts and judgment, never an index.
    for ns in hub.list_namespaces().unwrap() {
        let at = hub.fork_namespace(ns.clone());
        if at.head(CONTRACTS_REF).is_ok() {
            assert!(at.head(LOCAL_REF).is_err(), "no index in {ns}");
        }
    }
}

#[test]
fn the_latest_publisher_wins_without_a_merge() {
    let tmp = tempfile::tempdir().unwrap();
    let hub = hub(tmp.path());
    let origin = "git@gitlab.example.com:shop/api.git";
    let laptop = open(&checkout(tmp.path(), "laptop", origin));
    let desktop = open(&checkout(tmp.path(), "desktop", origin));
    index_endpoint(
        &laptop,
        Direction::Inbound,
        "http:GET /orders/{}",
        "api.routes.order",
    );
    assert_eq!(publish(&laptop, &hub), "published");

    // The desktop, on another branch, serves a different route: its
    // manifest replaces the laptop's.
    index_endpoint(
        &desktop,
        Direction::Inbound,
        "http:POST /refunds",
        "api.routes.refund",
    );
    assert_eq!(publish(&desktop, &hub), "published");
    let contracts_of = |hub: &Repository| -> Vec<String> {
        contracts::published(hub).unwrap()[0]
            .1
            .endpoints
            .iter()
            .map(|e| e.contract.clone())
            .collect()
    };
    assert_eq!(contracts_of(&hub), ["http:POST /refunds"]);

    // The laptop publishes again, after the desktop: it builds on the hub's
    // copy and wins in turn, with no rejected push.
    index_endpoint(
        &laptop,
        Direction::Inbound,
        "http:DELETE /orders/{}",
        "api.routes.cancel",
    );
    assert_eq!(publish(&laptop, &hub), "published");
    assert_eq!(
        contracts_of(&hub),
        ["http:DELETE /orders/{}", "http:GET /orders/{}"]
    );
}

#[test]
fn a_repository_with_no_endpoints_publishes_nothing() {
    let tmp = tempfile::tempdir().unwrap();
    let hub = hub(tmp.path());
    let repo = open(&checkout(
        tmp.path(),
        "lib",
        "git@gitlab.example.com:shop/lib.git",
    ));
    assert_eq!(publish(&repo, &hub), "none");
    assert!(contracts::published(&hub).unwrap().is_empty());
}
