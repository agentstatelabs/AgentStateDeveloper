//! Plan W t-007: with a hub remote, the git sidecar is export-only. The hooks
//! keep exporting `.asd/conclusions` but stop importing it; without a
//! remote, nothing changes. `asd init` and `asd status` say which mode a
//! repository is in.

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use serde_json::Value;

fn asd_bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_asd"))
}

/// Run `asd` in `dir` against its own store, as a hook (`ASD_HOOK`) or as a
/// person.
fn asd(dir: &Path, args: &[&str], hook: Option<&str>) -> Output {
    let mut cmd = Command::new(asd_bin());
    cmd.args(["--db", dir.join(".asd-state.db").to_str().unwrap()])
        .args(args)
        .current_dir(dir)
        .env_remove("ASD_DB")
        .env_remove("ASD_REPO_ID")
        .env_remove("ASD_HOOK");
    if let Some(h) = hook {
        cmd.env("ASD_HOOK", h);
    }
    cmd.output().expect("run asd")
}

fn ok(out: &Output) -> String {
    assert!(out.status.success(), "{out:?}");
    String::from_utf8_lossy(&out.stdout).into_owned()
}

fn json(out: &Output) -> Value {
    serde_json::from_str(&ok(out)).unwrap_or_else(|e| panic!("{e}: {out:?}"))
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

/// A clone of the sample repository, indexed, with its own store.
fn checkout(root: &Path, name: &str) -> PathBuf {
    let src = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../examples/sample-py-repo");
    let dir = root.join(name);
    std::fs::create_dir_all(&dir).unwrap();
    for entry in std::fs::read_dir(&src).unwrap() {
        let p = entry.unwrap().path();
        if p.extension().is_some_and(|e| e == "py") {
            std::fs::copy(&p, dir.join(p.file_name().unwrap())).unwrap();
        }
    }
    git(&dir, &["init", "-q"]);
    git(
        &dir,
        &[
            "remote",
            "add",
            "origin",
            "git@gitlab.example.com:team/sample.git",
        ],
    );
    ok(&asd(&dir, &["init", "--no-hooks"], None));
    ok(&asd(&dir, &["index", "."], None));
    dir
}

fn copy_conclusions(from: &Path, to: &Path) {
    let (src, dst) = (from.join(".asd/conclusions"), to.join(".asd/conclusions"));
    std::fs::create_dir_all(&dst).unwrap();
    for entry in std::fs::read_dir(&src).unwrap() {
        let p = entry.unwrap().path();
        std::fs::copy(&p, dst.join(p.file_name().unwrap())).unwrap();
    }
}

fn knows_decision(dir: &Path) -> bool {
    ok(&asd(dir, &["read", "greetings.hello"], None)).contains("hello stays ASCII")
}

#[test]
fn with_a_hub_the_hooks_export_but_do_not_import() {
    let tmp = tempfile::tempdir().unwrap();
    let a = checkout(tmp.path(), "a");
    ok(&asd(
        &a,
        &[
            "ledger",
            "append",
            "greetings.hello",
            "--kind",
            "decision",
            "--summary",
            "hello stays ASCII",
        ],
        None,
    ));
    ok(&asd(&a, &["conclusions", "export"], None));

    // No remote: git mode, and a hook's import imports, as before.
    let b = checkout(tmp.path(), "b");
    copy_conclusions(&a, &b);
    let status = json(&asd(&b, &["status", "--json"], None));
    assert_eq!(status["judgment_sync"]["mode"], "git", "{status}");
    let init = ok(&asd(&b, &["init", "--no-hooks"], None));
    assert!(init.contains("judgment travels in git"), "{init}");
    let imported = json(&asd(&b, &["conclusions", "import"], Some("post-merge")));
    assert!(
        imported["total_imported"].as_u64().unwrap() >= 1,
        "{imported}"
    );
    assert!(knows_decision(&b));

    // A remote: hub mode. A hook's import stands down.
    let c = checkout(tmp.path(), "c");
    copy_conclusions(&a, &c);
    ok(&asd(
        &c,
        &[
            "remote",
            "add",
            "hub",
            "http://127.0.0.1:9",
            "--token-env",
            "ASD_TEST_UNSET_TOKEN",
        ],
        None,
    ));
    let status = json(&asd(&c, &["status", "--json"], None));
    assert_eq!(status["judgment_sync"]["mode"], "hub", "{status}");
    assert_eq!(status["judgment_sync"]["remote"], "hub", "{status}");
    let init = ok(&asd(&c, &["init", "--no-hooks"], None));
    assert!(init.contains("judgment syncs through hub `hub`"), "{init}");

    let skipped = json(&asd(&c, &["conclusions", "import"], Some("post-checkout")));
    assert_eq!(skipped["skipped"], "hub", "{skipped}");
    assert!(!knows_decision(&c));

    // Export goes on, so judgment still shows in git.
    std::fs::remove_dir_all(c.join(".asd/conclusions")).unwrap();
    ok(&asd(&c, &["conclusions", "export"], Some("pre-commit")));
    assert!(
        std::fs::read_dir(c.join(".asd/conclusions"))
            .unwrap()
            .any(|e| e.unwrap().path().extension().is_some_and(|x| x == "jsonl")),
        "pre-commit still exports"
    );

    // A person running import still imports.
    copy_conclusions(&a, &c);
    let imported = json(&asd(&c, &["conclusions", "import"], None));
    assert!(
        imported["total_imported"].as_u64().unwrap() >= 1,
        "{imported}"
    );
    assert!(knows_decision(&c));

    // Removing the remote puts the repository back in git mode.
    ok(&asd(&c, &["remote", "remove", "hub"], None));
    let status = json(&asd(&c, &["status", "--json"], None));
    assert_eq!(status["judgment_sync"]["mode"], "git", "{status}");
}

#[test]
fn status_warns_when_hooks_still_import_with_a_hub() {
    let tmp = tempfile::tempdir().unwrap();
    let c = checkout(tmp.path(), "c");
    ok(&asd(&c, &["init"], None));
    let hook = std::fs::read_to_string(c.join(".asd/hooks/post-merge")).unwrap();
    assert!(
        hook.contains("ASD_HOOK=post-merge asd conclusions import"),
        "{hook}"
    );
    ok(&asd(
        &c,
        &[
            "remote",
            "add",
            "hub",
            "http://127.0.0.1:9",
            "--token-env",
            "ASD_TEST_UNSET_TOKEN",
        ],
        None,
    ));
    let status = json(&asd(&c, &["status", "--json"], None));
    assert!(status["judgment_sync"].get("warning").is_none(), "{status}");

    // A hook an older `asd init` wrote imports on every run.
    std::fs::write(
        c.join(".asd/hooks/post-merge"),
        "#!/usr/bin/env sh\nasd conclusions import 2>/dev/null || true\n",
    )
    .unwrap();
    let status = json(&asd(&c, &["status", "--json"], None));
    let warning = status["judgment_sync"]["warning"].as_str().unwrap_or("");
    assert!(
        warning.contains("post-merge") && warning.contains("asd init"),
        "{status}"
    );
}
