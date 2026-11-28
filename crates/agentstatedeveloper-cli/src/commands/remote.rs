//! `asd remote add | remove | list`: the hub this repository's judgment
//! syncs with (DESIGN.md Plan W t-006).
//!
//! A remote is kept in the store, so each store has its own: a URL and a
//! store name on the hub. A CTXone Hub serves ASD judgment at
//! `<hub>/asd/sync/v1/<store>`; `asd remote add hub https://hub.example.com`
//! fills in the `/asd`, and the store defaults to `me` (the token's own).
//! The token goes to the OS keychain (`--token-stdin`), filed under the URL,
//! or stays in an environment variable the remote names (`--token-env`). It
//! is never written to the store or the repository.

use std::io::Read;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use clap::{Args, Subcommand};
use serde_json::json;

use agentstatedeveloper_core::Engine;
use agentstatedeveloper_core::hub_sync::{OWN_STORE, hub_base_url, remotes_at};
use agentstategraph::sync::{Remote, RemoteConfig};

use crate::commands::hub::{TokenSource, connect, token_for};
use crate::commands::init::{find_project_root, refresh_hooks};
use crate::config::Config;
use crate::keychain;

#[derive(Debug, Subcommand)]
pub enum RemoteCmd {
    /// Connect this repository's store to a hub, or change where a remote
    /// points. Updates installed git hooks so they push and pull.
    Add(RemoteAddArgs),
    /// Disconnect a remote.
    Remove(RemoteRemoveArgs),
    /// List the store's remotes and where each one's token comes from.
    List,
}

#[derive(Debug, Args)]
pub struct RemoteAddArgs {
    /// The remote's name (`hub` by convention).
    pub name: String,

    /// The hub's address, `https://hub.example.com`. A CTXone Hub serves ASD
    /// judgment below it at `/asd`, which is added when the URL has no path.
    pub url: String,

    /// The store on the hub: `me` (the token's own), or a tenant's name.
    #[arg(long, default_value = OWN_STORE)]
    pub store: String,

    /// Read the hub's token from stdin and keep it in the OS keychain, filed
    /// under the hub's URL. Every repository connected to the hub uses it.
    #[arg(long, conflicts_with = "token_env")]
    pub token_stdin: bool,

    /// Read the token from this environment variable whenever the remote is
    /// used, instead of the keychain (for CI, or a machine with none).
    #[arg(long)]
    pub token_env: Option<String>,
}

#[derive(Debug, Args)]
pub struct RemoteRemoveArgs {
    pub name: String,

    /// Also remove the token kept in the keychain for the remote's URL.
    /// Other repositories connected to the same hub use it too.
    #[arg(long)]
    pub forget_token: bool,
}

pub fn run(cfg: &Config, cmd: RemoteCmd) -> Result<()> {
    match cmd {
        RemoteCmd::Add(args) => add(cfg, args),
        RemoteCmd::Remove(args) => remove(cfg, args),
        RemoteCmd::List => list(cfg),
    }
}

fn require_store(cfg: &Config) -> Result<()> {
    if !cfg.db_path.exists() {
        bail!(
            "no ASD store at {}: run `asd init` (or `asd index .`) in the repository first",
            cfg.db_path.display()
        );
    }
    Ok(())
}

fn add(cfg: &Config, args: RemoteAddArgs) -> Result<()> {
    require_store(cfg)?;
    let config = RemoteConfig {
        url: hub_base_url(&args.url)?,
        store: args.store,
        token_env: args.token_env,
    };
    if args.token_stdin {
        let mut token = String::new();
        std::io::stdin()
            .read_to_string(&mut token)
            .context("read the token from stdin")?;
        let token = token.trim();
        if token.is_empty() {
            bail!("--token-stdin read no token");
        }
        keychain::store(&config.url, token)?;
    }

    let engine = Engine::open_sqlite(&cfg.db_path)?;
    engine.repo.set_remote(&args.name, &config)?;
    let namespace = engine
        .identity
        .as_ref()
        .map(|i| i.namespace.as_str().to_string());
    drop(engine);

    // Reach the hub once, so a wrong URL or token shows now, not at the
    // first commit. The remote is kept either way.
    let (reachable, token) = match connect(&config, Duration::from_secs(15)) {
        Ok((remote, source)) => (
            remote.list_refs().map(|_| ()).map_err(|e| e.to_string()),
            source,
        ),
        Err(e) => (Err(e.to_string()), TokenSource::None),
    };
    let hooks = refresh_hooks(&find_project_root(&cfg.db_path))?;

    println!(
        "{}",
        serde_json::to_string_pretty(&json!({
            "remote": args.name,
            "url": config.url,
            "store": config.store,
            "token": token.describe(),
            "db": cfg.db_path.display().to_string(),
            "namespace": namespace,
            "reachable": reachable.is_ok(),
            "error": reachable.err(),
            "hooks_updated": hooks,
            "judgment": agentstatedeveloper_core::hub_sync::SyncMode::of(&cfg.db_path).describe(),
            "next": "asd pull, then asd push (the git hooks do both from now on)",
        }))?
    );
    Ok(())
}

fn remove(cfg: &Config, args: RemoteRemoveArgs) -> Result<()> {
    require_store(cfg)?;
    let config = remotes_at(&cfg.db_path)?.remove(&args.name);
    let engine = Engine::open_sqlite(&cfg.db_path)?;
    let removed = engine.repo.remove_remote(&args.name)?;
    drop(engine);
    let mut forgot = false;
    if args.forget_token
        && let Some(c) = &config
        && c.token_env.is_none()
    {
        forgot = keychain::forget(&c.url)?;
    }
    println!(
        "{}",
        serde_json::to_string_pretty(&json!({
            "remote": args.name,
            "removed": removed,
            "token_forgotten": forgot,
            "judgment": agentstatedeveloper_core::hub_sync::SyncMode::of(&cfg.db_path).describe(),
        }))?
    );
    Ok(())
}

fn list(cfg: &Config) -> Result<()> {
    let remotes = remotes_at(&cfg.db_path)?;
    let rows: Vec<_> = remotes
        .iter()
        .map(|(name, c)| {
            let token = match token_for(c) {
                Ok((_, source)) => source.describe(),
                Err(e) => e.to_string(),
            };
            json!({
                "remote": name,
                "url": c.url,
                "store": c.store,
                "token": token,
            })
        })
        .collect();
    println!(
        "{}",
        serde_json::to_string_pretty(&json!({
            "db": cfg.db_path.display().to_string(),
            "remotes": rows,
        }))?
    );
    Ok(())
}
