//! Plan W t-006: `asd remote`, `asd push`, `asd pull` and the hooks that run
//! them, against a hub served over real HTTP the way a CTXone Hub serves ASD
//! judgment: AgentStateGraph's sync router at `/asd/sync/v1/<store>`, behind
//! a bearer token. The token comes from an environment variable here (CI has
//! no keychain).

use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::Arc;

use agentstatedeveloper_core::layout::JUDGMENT_REF;
use agentstatedeveloper_core::{AsgLedgerStore, Engine, LedgerStore, paths};
use agentstategraph::Repository;
use agentstategraph_storage::SqliteStorage;
use agentstategraph_sync_http::{Rejection, Resolved, StoreResolver};
use axum::http::request::Parts;
use serde_json::{Value, json};

const TOKEN: &str = "hub-test-token";
const TOKEN_ENV: &str = "ASD_TEST_HUB_TOKEN";

/// The hub: one store, `me`, for the one token.
struct OneStore(Arc<Repository>);

impl StoreResolver for OneStore {
    async fn resolve(&self, store: &str, request: &Parts) -> Result<Resolved, Rejection> {
        let auth = request
            .headers
            .get("authorization")
            .and_then(|v| v.to_str().ok());
        if auth != Some(&format!("Bearer {TOKEN}")) {
            return Err(Rejection::Unauthorized("no good token".into()));
        }
        if store != "me" {
            return Err(Rejection::Forbidden(format!("not {store}")));
        }
        Ok(Resolved {
            repo: self.0.clone(),
            pusher: "test".into(),
        })
    }
}

/// Serve a hub on a loopback port, on a runtime of its own; returns its
/// address (without the `/asd`) and its store.
fn serve_hub(dir: &Path) -> (String, Arc<Repository>) {
    let storage = SqliteStorage::open(dir.join("hub.db")).unwrap();
    let repo = Arc::new(Repository::new(Box::new(storage)));
    repo.init().unwrap();
    let app = axum::Router::new().nest(
        "/asd",
        agentstategraph_sync_http::router(Arc::new(OneStore(repo.clone()))),
    );
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let rt = tokio::runtime::Runtime::new().unwrap();
        rt.block_on(async move {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            tx.send(listener.local_addr().unwrap()).unwrap();
            axum::serve(
                listener,
                app.into_make_service_with_connect_info::<SocketAddr>(),
            )
            .await
            .unwrap();
        });
    });
    let addr = rx.recv().unwrap();
    (format!("http://{addr}"), repo)
}

fn asd_bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_asd"))
}

/// Run `asd` in `dir` against its own store, with the hub's token set.
fn asd(dir: &Path, args: &[&str]) -> Output {
    asd_with(dir, args, Some(TOKEN))
}

fn asd_with(dir: &Path, args: &[&str], token: Option<&str>) -> Output {
    let mut cmd = Command::new(asd_bin());
    cmd.args(["--db", dir.join(".asd-state.db").to_str().unwrap()])
        .args(args)
        .current_dir(dir)
        .env_remove("ASD_DB")
        .env_remove("ASD_REPO_ID");
    match token {
        Some(t) => cmd.env(TOKEN_ENV, t),
        None => cmd.env_remove(TOKEN_ENV),
    };
    cmd.output().expect("run asd")
}

fn ok(out: &Output) -> Value {
    assert!(out.status.success(), "{out:?}");
    serde_json::from_slice(&out.stdout).unwrap_or_else(|e| panic!("{e}: {out:?}"))
}

fn git(dir: &Path, args: &[&str]) {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .env("GIT_AUTHOR_NAME", "Test")
        .env("GIT_AUTHOR_EMAIL", "test@example.com")
        .env("GIT_COMMITTER_NAME", "Test")
        .env("GIT_COMMITTER_EMAIL", "test@example.com")
        .output()
        .expect("run git");
    assert!(out.status.success(), "git {args:?}: {out:?}");
}

/// A clone of the repository on one machine, with a store.
fn checkout(root: &Path, name: &str) -> PathBuf {
    let dir = root.join(name);
    std::fs::create_dir_all(&dir).unwrap();
    git(&dir, &["init", "-q", "-b", "main"]);
    git(
        &dir,
        &[
            "remote",
            "add",
            "origin",
            "git@gitlab.example.com:team/app.git",
        ],
    );
    let out = asd(&dir, &["init", "--no-hooks"]);
    assert!(out.status.success(), "{out:?}");
    dir
}

fn append(dir: &Path, id: &str, sid: &str) {
    let engine = Engine::open_sqlite(&dir.join(".asd-state.db")).unwrap();
    let entry = serde_json::from_value(json!({
        "entry_id": id,
        "symbol_id": sid,
        "kind": "decision",
        "summary": format!("{id} on {}", dir.display()),
        "author": { "kind": "human", "id": "alice" },
        "created_at": "2026-01-01T00:00:00Z",
        "tags": [],
    }))
    .unwrap();
    AsgLedgerStore::from_engine(&engine)
        .append_entry(&engine.ref_name, &entry, "alice")
        .unwrap();
}

fn has_entry(dir: &Path, id: &str, sid: &str) -> bool {
    let engine = Engine::open_sqlite(&dir.join(".asd-state.db")).unwrap();
    engine
        .repo
        .get(JUDGMENT_REF, &paths::ledger_entry_path(sid, id))
        .is_ok()
}

fn add_remote(dir: &Path, url: &str) -> Value {
    ok(&asd(
        dir,
        &["remote", "add", "hub", url, "--token-env", TOKEN_ENV],
    ))
}

#[test]
fn push_and_pull_move_judgment_between_machines_through_the_hub() {
    let tmp = tempfile::tempdir().unwrap();
    let (url, hub) = serve_hub(tmp.path());
    let laptop = checkout(tmp.path(), "laptop");
    let desktop = checkout(tmp.path(), "desktop");

    // Before a remote: quiet does nothing; loud says what to do.
    let quiet = asd(&laptop, &["push", "--quiet"]);
    assert!(
        quiet.status.success() && quiet.stdout.is_empty(),
        "{quiet:?}"
    );
    let loud = asd(&laptop, &["push"]);
    assert!(!loud.status.success());
    assert!(
        String::from_utf8_lossy(&loud.stderr).contains("asd remote add"),
        "{loud:?}"
    );

    let added = add_remote(&laptop, &url);
    assert_eq!(added["url"], format!("{url}/asd"));
    assert_eq!(added["store"], "me");
    assert_eq!(added["token"], format!("${TOKEN_ENV}"));
    assert_eq!(added["reachable"], true, "{added}");
    let listed = ok(&asd(&laptop, &["remote", "list"]));
    assert_eq!(listed["remotes"][0]["remote"], "hub");
    // No token anywhere in what the store or the command shows.
    assert!(!listed.to_string().contains(TOKEN));

    append(&laptop, "e1", "sym_a");
    let pushed = ok(&asd(&laptop, &["push"]));
    assert_eq!(pushed["pushed"], true, "{pushed}");
    // No endpoints indexed: no contract manifest to publish (Plan W t-009).
    assert_eq!(pushed["contracts"]["outcome"], "none", "{pushed}");

    // The hub has the judgment in the repository's namespace, and no index.
    let ns = hub
        .list_namespaces()
        .unwrap()
        .into_iter()
        .find(|n| n.as_str().starts_with("app-"))
        .expect("the repository's namespace on the hub");
    let on_hub = hub.fork_namespace(ns);
    assert!(
        on_hub
            .get(JUDGMENT_REF, &paths::ledger_entry_path("sym_a", "e1"))
            .is_ok()
    );
    assert!(on_hub.head("main").is_err(), "the index never leaves");

    add_remote(&desktop, &url);
    append(&desktop, "e2", "sym_b");
    let pulled = ok(&asd(&desktop, &["pull"]));
    assert_eq!(pulled["outcome"], "merged", "{pulled}");
    assert!(has_entry(&desktop, "e1", "sym_a"));

    let status = ok(&asd(&desktop, &["status", "--json"]));
    assert_eq!(status["hub"]["remote"], "hub", "{status}");
    assert_eq!(status["hub"]["judgment"]["state"], "ahead", "{status}");
    ok(&asd(&desktop, &["push"]));
    let pulled = ok(&asd(&laptop, &["pull"]));
    assert_eq!(pulled["outcome"], "fast_forward", "{pulled}");
    assert!(has_entry(&laptop, "e2", "sym_b"));
}

#[test]
fn a_missing_or_wrong_token_is_explained() {
    let tmp = tempfile::tempdir().unwrap();
    let (url, _hub) = serve_hub(tmp.path());
    let laptop = checkout(tmp.path(), "laptop");
    add_remote(&laptop, &url);

    let unset = asd_with(&laptop, &["push"], None);
    assert!(!unset.status.success());
    assert!(
        String::from_utf8_lossy(&unset.stderr).contains(&format!("set {TOKEN_ENV}")),
        "{unset:?}"
    );

    let wrong = asd_with(&laptop, &["pull"], Some("not-the-token"));
    assert!(!wrong.status.success());
    let err = String::from_utf8_lossy(&wrong.stderr);
    assert!(
        err.contains("401") && err.contains("--token-stdin"),
        "{err}"
    );

    // A remote kept with the wrong token says so when it's added.
    let added = ok(&asd_with(
        &laptop,
        &["remote", "add", "hub", &url, "--token-env", TOKEN_ENV],
        Some("not-the-token"),
    ));
    assert_eq!(added["reachable"], false);
    assert!(added["error"].as_str().unwrap().contains("401"), "{added}");

    let removed = ok(&asd(&laptop, &["remote", "remove", "hub"]));
    assert_eq!(removed["removed"], true);
    let listed = ok(&asd(&laptop, &["remote", "list"]));
    assert_eq!(listed["remotes"], json!([]));
}

#[test]
fn hooks_pull_on_checkout_once_a_remote_is_added() {
    let tmp = tempfile::tempdir().unwrap();
    let (url, _hub) = serve_hub(tmp.path());
    let laptop = checkout(tmp.path(), "laptop");
    add_remote(&laptop, &url);
    append(&laptop, "e1", "sym_a");
    ok(&asd(&laptop, &["push"]));

    let desktop = checkout(tmp.path(), "desktop");
    // Hooks installed by an older asd: they never pull.
    let out = asd(&desktop, &["init"]);
    assert!(out.status.success(), "{out:?}");
    let hook = desktop.join(".asd/hooks/post-checkout");
    std::fs::write(
        &hook,
        "#!/usr/bin/env sh\n[ \"$3\" = \"1\" ] || exit 0\nasd conclusions import 2>/dev/null || true\n",
    )
    .unwrap();
    // Adding the remote brings them up to date.
    let added = add_remote(&desktop, &url);
    assert_eq!(added["hooks_updated"], true, "{added}");
    assert!(
        std::fs::read_to_string(&hook)
            .unwrap()
            .contains("asd pull --quiet")
    );

    // A branch checkout runs the hook, which pulls.
    std::fs::write(desktop.join("README.md"), "hi\n").unwrap();
    git(&desktop, &["add", "README.md"]);
    git(
        &desktop,
        &[
            "-c",
            "core.hooksPath=/dev/null",
            "commit",
            "-q",
            "-m",
            "one",
        ],
    );
    assert!(!has_entry(&desktop, "e1", "sym_a"));
    let path = format!(
        "{}:{}",
        asd_bin().parent().unwrap().display(),
        std::env::var("PATH").unwrap_or_default()
    );
    let out = Command::new("git")
        .arg("-C")
        .arg(&desktop)
        .args(["checkout", "-q", "-b", "feature"])
        .env("PATH", path)
        .env(TOKEN_ENV, TOKEN)
        .env_remove("ASD_DB")
        .env_remove("ASD_REPO_ID")
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    assert!(has_entry(&desktop, "e1", "sym_a"), "{out:?}");
}

#[test]
fn outside_a_repository_nothing_reaches_the_registrys_active_repo() {
    let tmp = tempfile::tempdir().unwrap();
    let (url, _hub) = serve_hub(tmp.path());
    // Another project, the registry's active repo.
    let other = checkout(tmp.path(), "other");
    let registry = tmp.path().join("repos.toml");
    std::fs::write(
        &registry,
        format!(
            "version = 1\n\n[active]\nrepo = \"other\"\n\n[repos.other]\npath = \"{}\"\n",
            other.join(".asd-state.db").display()
        ),
    )
    .unwrap();
    let elsewhere = tmp.path().join("elsewhere");
    std::fs::create_dir_all(&elsewhere).unwrap();
    let run = |args: &[&str]| {
        Command::new(asd_bin())
            .args(args)
            .current_dir(&elsewhere)
            .env("ASD_REGISTRY", &registry)
            .env(TOKEN_ENV, TOKEN)
            .env_remove("ASD_DB")
            .env_remove("ASD_REPO_ID")
            .output()
            .unwrap()
    };
    for args in [
        &[
            "remote",
            "add",
            "hub",
            url.as_str(),
            "--token-env",
            TOKEN_ENV,
        ][..],
        &["push"][..],
        &["pull"][..],
    ] {
        let out = run(args);
        assert!(!out.status.success(), "{args:?}: {out:?}");
        let err = String::from_utf8_lossy(&out.stderr);
        assert!(
            err.contains("no ASD store") || err.contains("has no remote"),
            "{args:?}: {err}"
        );
    }
    let listed = ok(&asd(&other, &["remote", "list"]));
    assert_eq!(
        listed["remotes"],
        json!([]),
        "the active repo was left alone"
    );
    assert!(!elsewhere.join(".asd-state.db").exists());
}
