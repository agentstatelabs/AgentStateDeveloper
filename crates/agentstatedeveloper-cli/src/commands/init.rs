//! `asd init [--no-hooks]` — create (or reuse) an ASD repository, stamp
//! the schema-version marker, install git hooks, and update .gitignore.
//!
//! Git hooks are written to `.asd/hooks/` and activated via
//! `git config core.hooksPath .asd/hooks`. This means the hook scripts
//! travel with the repo and any contributor who runs `asd init` gets
//! them automatically. Pass `--no-hooks` to skip hook installation.

use std::fs;
// Plan N t-001 (1.1.23): Unix-only — `PermissionsExt::from_mode` is gated
// to unix targets. On Windows the chmod is a no-op (git executes hooks
// regardless of file mode), so we just skip the call rather than emulate.
#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use clap::Args;
use serde_json::json;

use agentstatedeveloper_core::{ASD_SCHEMA_VERSION, Engine, paths};
use agentstategraph::CommitOptions;
use agentstategraph_core::IntentCategory;

use crate::config::Config;

// ---------------------------------------------------------------------------
// Hook definitions — single source of truth for scripts + metadata
// ---------------------------------------------------------------------------

struct HookDef {
    filename: &'static str,
    trigger: &'static str,
    command: &'static str,
    purpose: &'static str,
    script: &'static str,
}

const HOOKS: &[HookDef] = &[
    HookDef {
        filename: "pre-commit",
        trigger: "git commit",
        command: "asd conclusions export",
        purpose: "write committed conclusions (decisions/hazards/recipes/…) to .asd/conclusions/*.jsonl",
        script: "#!/usr/bin/env sh
# ASD pre-commit hook — installed by `asd init`
# Plan B: write the compact, byte-stable conclusion JSONL files to
# .asd/conclusions/. These files travel with the commit (kilobytes, not MB)
# and carry the expensive LLM-formed conclusions a fresh clone needs.
# The big derived cache lives at .asd/cache/ and is gitignored.
set -e
asd conclusions export --quiet
git add .asd/conclusions/ 2>/dev/null || true
",
    },
    HookDef {
        filename: "post-merge",
        trigger: "git merge / git pull",
        command: "asd pull --quiet && asd conclusions import (git mode only) && asd index .",
        purpose: "pull judgment from the hub, if any; else import committed .asd/conclusions/ into the local ledger; rebuild index",
        script: "#!/usr/bin/env sh
# ASD post-merge hook — installed by `asd init`
# Pull this repository's judgment from its hub, when it has one
# (`asd remote add`; without one, `--quiet` does nothing). Plan B: pull any
# new conclusion entries from the merged branch into the local ASG
# database, then rebuild the derived semantic index. With a hub, the hub is
# the source and import does nothing when ASD_HOOK is set.
set -e
asd pull --quiet --timeout 30 2>/dev/null || true
ASD_HOOK=post-merge asd conclusions import 2>/dev/null || true
asd index .
",
    },
    HookDef {
        filename: "post-checkout",
        trigger: "git checkout / git switch",
        command: "asd pull --quiet && asd conclusions import (git mode only) && asd index .",
        purpose: "pull judgment from the hub, if any; else sync the local ledger to the checked-out branch's conclusions",
        script: "#!/usr/bin/env sh
# ASD post-checkout hook — installed by `asd init`
# Pull this repository's judgment from its hub, when it has one
# (`asd remote add`; without one, `--quiet` does nothing). Plan B: align
# the local ledger with the checked-out branch's committed conclusions,
# then rebuild the derived semantic index. With a hub, the hub is the
# source and import does nothing when ASD_HOOK is set.
# $3 is 1 for branch checkout, 0 for file checkout — only run on branch.
[ \"$3\" = \"1\" ] || exit 0
set -e
asd pull --quiet --timeout 30 2>/dev/null || true
ASD_HOOK=post-checkout asd conclusions import 2>/dev/null || true
asd index .
",
    },
    HookDef {
        filename: "post-commit",
        trigger: "git commit",
        command: "asd annotate-commit --write HEAD && asd index . && (asd pull --quiet && asd push --quiet) &",
        purpose: "attach semantic residue from commit message to touched symbols; rebuild index; send judgment to the hub (if any) in the background",
        script: "#!/usr/bin/env sh
# ASD post-commit hook — installed by `asd init`
# Attaches semantic residue from the commit message to touched symbols
# (decisions, invariants, hazards, proofs, validation outcomes), then
# rebuilds the FTS index so queries immediately reflect the new state.
# Then, in the background and best effort, sends this repository's judgment
# to its hub, pulling first, when it has one (`asd remote add`; without
# one, `--quiet` does nothing).
SHA=$(git rev-parse HEAD 2>/dev/null)
if [ -n \"$SHA\" ]; then
    asd annotate-commit --write \"$SHA\" 2>/dev/null || true
fi
asd index . 2>/dev/null || true
( asd pull --quiet --timeout 60 && asd push --quiet --timeout 60 ) </dev/null >/dev/null 2>&1 &
",
    },
];

// ---------------------------------------------------------------------------
// Args
// ---------------------------------------------------------------------------

#[derive(Debug, Args)]
pub struct InitArgs {
    /// Skip git hook installation. Hooks can be installed later by
    /// re-running `asd init` without this flag.
    #[arg(long, default_value_t = false)]
    pub no_hooks: bool,
}

// ---------------------------------------------------------------------------
// Run
// ---------------------------------------------------------------------------

pub fn run(cfg: &Config, args: InitArgs) -> Result<()> {
    // Ensure parent directory exists for the sqlite file.
    if let Some(parent) = cfg.db_path.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent).ok();
        }
    }

    let engine = Engine::open_sqlite(&cfg.db_path)?;

    let path = paths::schema_version_path();
    let value = json!(ASD_SCHEMA_VERSION);
    let opts = CommitOptions::new(
        &cfg.agent_id,
        IntentCategory::Checkpoint,
        format!("stamp asd schema-version {}", ASD_SCHEMA_VERSION),
    );
    engine
        .repo
        .set_json(&engine.ref_name, &path, &value, opts)?;

    println!("initialized at {}", cfg.db_path.display());

    // Locate the project root (directory containing the db file, or cwd).
    let project_root = cfg
        .db_path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .map(|p| p.to_path_buf())
        .unwrap_or_else(|| std::env::current_dir().unwrap_or_default());

    // Update .gitignore.
    update_gitignore(&project_root)?;

    // Ensure `.asd/conclusions/*.jsonl` use the union merge driver so
    // concurrent branches never raise a textual conflict on the sidecar.
    update_gitattributes(&project_root)?;

    // Plan B t-006: scaffold the two new sidecar subdirs.
    // `.asd/conclusions/` is the committed compact-JSONL home.
    // `.asd/cache/` is the gitignored derived-cache home (call graph, etc.).
    scaffold_sidecar_dirs(&project_root)?;

    // Install hooks unless --no-hooks.
    if args.no_hooks {
        println!("\ngit hooks: skipped (--no-hooks). Re-run `asd init` to install.");
    } else {
        install_hooks(&project_root)?;
    }

    // Plan W t-007: say how this repository's judgment travels.
    println!(
        "\n  judgment {}",
        agentstatedeveloper_core::hub_sync::SyncMode::of(&cfg.db_path).describe()
    );

    Ok(())
}

// ---------------------------------------------------------------------------
// .gitignore management
// ---------------------------------------------------------------------------

fn update_gitignore(root: &Path) -> Result<()> {
    let gi_path = root.join(".gitignore");
    let existing = if gi_path.exists() {
        fs::read_to_string(&gi_path).unwrap_or_default()
    } else {
        String::new()
    };

    let mut lines: Vec<String> = existing.lines().map(|l| l.to_string()).collect();
    let mut changed = false;

    // A blanket `.asd/` (or `.asd`) ignore would also hide `.asd/conclusions/`,
    // which is committed under Plan B. Strip it; the specific derived-state
    // entries below keep only the regenerable caches ignored.
    let before = lines.len();
    lines.retain(|l| {
        let t = l.trim();
        t != ".asd/" && t != ".asd"
    });
    if lines.len() != before {
        changed = true;
    }

    // Ensure the SQLite db is ignored.
    if !lines.iter().any(|l| l.trim() == ".asd-state.db") {
        lines.push(".asd-state.db".to_string());
        changed = true;
    }

    // Plan A t-003: derived sidecar (tens of MB) — regenerable, stays local.
    if !lines.iter().any(|l| l.trim() == ".asd/v1/") {
        lines.push(".asd/v1/".to_string());
        changed = true;
    }

    // Plan B t-006: derived cache (call graph, effects-rev, etc.). Same
    // principle — regenerable from source, stays local. `.asd/conclusions/`
    // (the committed compact JSONL) is intentionally NOT ignored.
    if !lines.iter().any(|l| l.trim() == ".asd/cache/") {
        lines.push(".asd/cache/".to_string());
        changed = true;
    }

    if changed {
        let content = lines.join("\n") + "\n";
        fs::write(&gi_path, content)
            .with_context(|| format!("failed to write {}", gi_path.display()))?;
        println!(
            ".gitignore: updated (.asd-state.db and .asd/v1/ ignored — both are local derived state)"
        );
    }

    // If the sidecar is already tracked from a prior install, tell the user
    // how to untrack it. Don't run `git rm` ourselves — destructive ops belong
    // to the user.
    let sidecar_tracked = std::process::Command::new("git")
        .args(["ls-files", "--error-unmatch", ".asd/v1"])
        .current_dir(root)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false);
    if sidecar_tracked {
        println!();
        println!("  NOTE: .asd/v1/ is currently tracked in git from a prior install.");
        println!("  To untrack it without deleting your local copy, run:");
        println!("      git rm -r --cached .asd/v1");
        println!("      git commit -m 'stop tracking .asd/v1/ sidecar (regenerable cache)'");
    }

    Ok(())
}

// ---------------------------------------------------------------------------
// .gitattributes management (conclusions merge driver)
// ---------------------------------------------------------------------------

/// Marker line binding the committed conclusions JSONL to the union merge
/// driver registered by [`install_hooks`]. `.gitattributes` is committed so the
/// binding travels to every clone; the driver itself is registered per-clone in
/// git config (a fresh clone gets it on its own `asd init`).
const CONCLUSIONS_MERGE_ATTR: &str = ".asd/conclusions/*.jsonl merge=asdconclusions";

fn update_gitattributes(root: &Path) -> Result<()> {
    let ga_path = root.join(".gitattributes");
    let existing = if ga_path.exists() {
        fs::read_to_string(&ga_path).unwrap_or_default()
    } else {
        String::new()
    };
    if existing.lines().any(|l| l.trim() == CONCLUSIONS_MERGE_ATTR) {
        return Ok(());
    }
    let mut content = existing;
    if !content.is_empty() && !content.ends_with('\n') {
        content.push('\n');
    }
    content.push_str(CONCLUSIONS_MERGE_ATTR);
    content.push('\n');
    fs::write(&ga_path, content)
        .with_context(|| format!("failed to write {}", ga_path.display()))?;
    println!(".gitattributes: conclusions JSONL bound to the `asdconclusions` union merge driver");
    Ok(())
}

// ---------------------------------------------------------------------------
// Plan B sidecar scaffolding
// ---------------------------------------------------------------------------

/// Create `.asd/conclusions/` and `.asd/cache/`. Drop a small README in
/// conclusions/ so git tracks the directory before any JSONL is exported.
fn scaffold_sidecar_dirs(root: &Path) -> Result<()> {
    let conclusions = root.join(".asd/conclusions");
    let cache = root.join(".asd/cache");
    fs::create_dir_all(&conclusions).ok();
    fs::create_dir_all(&cache).ok();

    let readme = conclusions.join("README.md");
    if !readme.exists() {
        let body = "# .asd/conclusions/\n\n\
Compact JSONL home for ASD's six conclusion classes: decisions,\n\
classifications, mappings, hazards, recipes, followups.\n\n\
Files here travel with the git repo. They are written by\n\
`asd conclusions export` (pre-commit) and read back by\n\
`asd conclusions import` (post-merge / post-checkout).\n\n\
Target size: kilobytes per project, not megabytes. The big derived\n\
cache (call graph, effects-rev, symbol blobs) lives at `.asd/cache/`\n\
which is gitignored.\n";
        let _ = fs::write(&readme, body);
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Hook installation
// ---------------------------------------------------------------------------

fn install_hooks(root: &Path) -> Result<()> {
    let hooks_dir = root.join(".asd/hooks");
    fs::create_dir_all(&hooks_dir)
        .with_context(|| format!("failed to create {}", hooks_dir.display()))?;

    let mut installed: Vec<&HookDef> = Vec::new();

    for hook in HOOKS {
        let path = hooks_dir.join(hook.filename);
        fs::write(&path, hook.script)
            .with_context(|| format!("failed to write hook {}", path.display()))?;
        // Make executable (owner + group + other execute bits).
        // Windows: no-op — Git for Windows ignores file mode and runs
        // hooks via the configured shell regardless.
        #[cfg(unix)]
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755))
            .with_context(|| format!("failed to chmod {}", path.display()))?;
        installed.push(hook);
    }

    // Point git at our hooks directory.
    let status = std::process::Command::new("git")
        .args(["config", "core.hooksPath", ".asd/hooks"])
        .current_dir(root)
        .status();

    let hooks_path_set = matches!(status, Ok(s) if s.success());

    // Register the conclusions union merge driver referenced by
    // `.gitattributes` (merge=asdconclusions). git config is per-clone, so this
    // runs on every `asd init` — a fresh clone gets the driver here even though
    // the `.gitattributes` binding arrived with the checkout.
    let driver_set = register_merge_driver(root);

    // Print the hook table.
    println!("\nASD git hooks installed (.asd/hooks/):\n");
    for hook in &installed {
        println!("  {:<16} trigger:  {}", hook.filename, hook.trigger);
        println!("  {:<16} command:  {}", "", hook.command);
        println!("  {:<16} purpose:  {}", "", hook.purpose);
        println!();
    }

    if hooks_path_set {
        println!("  core.hooksPath → .asd/hooks  (hooks are now active)");
    } else {
        println!("  WARNING: could not set core.hooksPath automatically.");
        println!("  Run manually: git config core.hooksPath .asd/hooks");
    }

    if driver_set {
        println!("  merge.asdconclusions → asd conclusions merge  (sidecar auto-unions on merge)");
    } else {
        println!("  WARNING: could not register the conclusions merge driver automatically.");
        println!("  Run manually:");
        println!("      git config merge.asdconclusions.name 'ASD conclusions union merge'");
        println!("      git config merge.asdconclusions.driver 'asd conclusions merge %O %A %B'");
    }

    println!("\n  To skip hook installation: asd init --no-hooks");
    println!("  To review hooks later:     asd hooks");

    Ok(())
}

/// Rewrite the hooks `asd init` installed in `root` with this build's, when
/// they're installed and active and any differs, so a change in what the
/// hooks do (a hub remote added, Plan W t-006) reaches a repository without
/// another `asd init`. Returns whether any hook was rewritten.
pub fn refresh_hooks(root: &Path) -> Result<bool> {
    let hooks_dir = root.join(".asd/hooks");
    if !hooks_dir.is_dir() || !hooks_path_is_set(root) {
        return Ok(false);
    }
    let mut changed = false;
    for hook in HOOKS {
        let path = hooks_dir.join(hook.filename);
        if fs::read_to_string(&path).is_ok_and(|s| s == hook.script) {
            continue;
        }
        fs::write(&path, hook.script)
            .with_context(|| format!("failed to write hook {}", path.display()))?;
        #[cfg(unix)]
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755))
            .with_context(|| format!("failed to chmod {}", path.display()))?;
        changed = true;
    }
    Ok(changed)
}

/// Register the `asdconclusions` git merge driver in the repo's local git
/// config. Returns whether both config writes succeeded.
fn register_merge_driver(root: &Path) -> bool {
    let set = |key: &str, val: &str| -> bool {
        std::process::Command::new("git")
            .args(["config", key, val])
            .current_dir(root)
            .status()
            .map(|s| s.success())
            .unwrap_or(false)
    };
    let name_ok = set("merge.asdconclusions.name", "ASD conclusions union merge");
    let driver_ok = set(
        "merge.asdconclusions.driver",
        "asd conclusions merge %O %A %B",
    );
    name_ok && driver_ok
}

// ---------------------------------------------------------------------------
// Helper used by `asd hooks` to read installed hook status
// ---------------------------------------------------------------------------

pub struct HookStatus {
    pub filename: &'static str,
    pub trigger: &'static str,
    pub command: &'static str,
    pub purpose: &'static str,
    pub installed: bool,
}

pub fn hook_statuses(root: &Path) -> Vec<HookStatus> {
    HOOKS
        .iter()
        .map(|h| HookStatus {
            filename: h.filename,
            trigger: h.trigger,
            command: h.command,
            purpose: h.purpose,
            installed: root.join(".asd/hooks").join(h.filename).exists(),
        })
        .collect()
}

pub fn hooks_path_is_set(root: &Path) -> bool {
    std::process::Command::new("git")
        .args(["config", "--get", "core.hooksPath"])
        .current_dir(root)
        .output()
        .map(|o| {
            let val = String::from_utf8_lossy(&o.stdout);
            val.trim() == ".asd/hooks"
        })
        .unwrap_or(false)
}

/// With a hub (Plan W t-007), the post-merge and post-checkout hooks
/// installed in `root` that still import `.asd/conclusions` on every run: an
/// older `asd init` wrote them, without the `ASD_HOOK` that tells import to
/// stand down.
pub fn hooks_importing_despite_hub(root: &Path) -> Vec<&'static str> {
    ["post-merge", "post-checkout"]
        .into_iter()
        .filter(|name| {
            fs::read_to_string(root.join(".asd/hooks").join(name)).is_ok_and(|script| {
                script.lines().any(|l| {
                    !l.trim_start().starts_with('#')
                        && l.contains("asd conclusions import")
                        && !l.contains("ASD_HOOK=")
                })
            })
        })
        .collect()
}

pub fn find_project_root(db_path: &PathBuf) -> PathBuf {
    db_path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .map(|p| p.to_path_buf())
        .unwrap_or_else(|| std::env::current_dir().unwrap_or_default())
}

#[cfg(test)]
mod gitignore_tests {
    //! Regression probe for Plan A t-003: the `.asd/v1/` sidecar must be
    //! gitignored, not tracked. If this test fails, init has reverted to the
    //! pre-Plan-A "ride sidecar in git" model.

    use super::update_gitignore;
    use tempfile::tempdir;

    #[test]
    fn fresh_repo_gets_sidecar_and_db_ignored() {
        let tmp = tempdir().unwrap();
        update_gitignore(tmp.path()).unwrap();
        let gi = std::fs::read_to_string(tmp.path().join(".gitignore")).unwrap();
        assert!(gi.lines().any(|l| l.trim() == ".asd-state.db"));
        assert!(gi.lines().any(|l| l.trim() == ".asd/v1/"));
        // Plan B t-006: cache also ignored; conclusions/ intentionally not.
        assert!(gi.lines().any(|l| l.trim() == ".asd/cache/"));
        assert!(!gi.lines().any(|l| l.trim() == ".asd/conclusions/"));
    }

    #[test]
    fn pre_existing_gitignore_is_preserved() {
        let tmp = tempdir().unwrap();
        std::fs::write(tmp.path().join(".gitignore"), "node_modules/\n*.log\n").unwrap();
        update_gitignore(tmp.path()).unwrap();
        let gi = std::fs::read_to_string(tmp.path().join(".gitignore")).unwrap();
        assert!(gi.contains("node_modules/"));
        assert!(gi.contains("*.log"));
        assert!(gi.lines().any(|l| l.trim() == ".asd/v1/"));
    }

    #[test]
    fn idempotent_on_already_correct_gitignore() {
        let tmp = tempdir().unwrap();
        let initial = ".asd-state.db\n.asd/v1/\n.asd/cache/\n";
        std::fs::write(tmp.path().join(".gitignore"), initial).unwrap();
        update_gitignore(tmp.path()).unwrap();
        let gi = std::fs::read_to_string(tmp.path().join(".gitignore")).unwrap();
        assert_eq!(gi, initial);
    }

    #[test]
    fn scaffold_creates_conclusions_and_cache_dirs() {
        // Plan B t-006: init creates both subdirs; conclusions/ gets a
        // tracked README so git follows the directory.
        let tmp = tempdir().unwrap();
        super::scaffold_sidecar_dirs(tmp.path()).unwrap();
        assert!(tmp.path().join(".asd/conclusions").is_dir());
        assert!(tmp.path().join(".asd/cache").is_dir());
        assert!(tmp.path().join(".asd/conclusions/README.md").exists());
    }
}
