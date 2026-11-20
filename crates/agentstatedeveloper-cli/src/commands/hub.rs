//! `asd push` and `asd pull`: sync this repository's judgment with its hub
//! (DESIGN.md Plan W t-006).
//!
//! Only the `judgment` ref moves (ledger, feedback, rebinds, declared effects
//! and evidence); the index never leaves the machine. Push also publishes the
//! repository's contract manifest, its endpoints, on the `contracts` ref
//! (Plan W t-009), for cross-repo impact on the hub. Push is refused when
//! the hub has moved since the last pull. Pull merges, and a record both
//! sides changed takes the newer revision.
//!
//! The git hooks run them with `--quiet`: post-commit pulls and pushes in the
//! background, post-merge and post-checkout pull. Quiet, a store with no
//! remote has nothing to do and says nothing.

use std::time::Duration;

use anyhow::{Result, bail};
use clap::Args;
use serde::Serialize;
use serde_json::json;

use agentstatedeveloper_core::Engine;
use agentstatedeveloper_core::contracts;
use agentstatedeveloper_core::hub_sync::{self, choose_remote, remotes_at};
use agentstategraph::sync::RemoteConfig;
use agentstategraph_sync_http::HttpRemote;

use crate::config::Config;
use crate::keychain;

#[derive(Debug, Args)]
pub struct PushArgs {
    /// The remote to push to: the store's only remote, or `hub`, when not
    /// named.
    pub remote: Option<String>,

    /// Say nothing on success, and do nothing when the store has no remote
    /// (how the git hooks run it).
    #[arg(long)]
    pub quiet: bool,

    /// Give up on the hub after this many seconds.
    #[arg(long, default_value_t = 300)]
    pub timeout: u64,
}

#[derive(Debug, Args)]
pub struct PullArgs {
    /// The remote to pull from: the store's only remote, or `hub`, when not
    /// named.
    pub remote: Option<String>,

    /// Say nothing on success, and do nothing when the store has no remote
    /// (how the git hooks run it).
    #[arg(long)]
    pub quiet: bool,

    /// Give up on the hub after this many seconds.
    #[arg(long, default_value_t = 300)]
    pub timeout: u64,
}

/// Where a remote's token comes from.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum TokenSource {
    /// The environment variable the remote names.
    Env(String),
    /// The OS keychain, filed under the remote's URL.
    Keychain,
    /// No token: fine for a hub on this machine that asks for none.
    None,
}

impl TokenSource {
    pub fn describe(&self) -> String {
        match self {
            Self::Env(var) => format!("${var}"),
            Self::Keychain => keychain::backend().to_string(),
            Self::None => "none".to_string(),
        }
    }
}

/// The token for `config`, and where it came from. A remote that names an
/// environment variable needs it set. Otherwise the keychain is asked; a
/// keychain that can't be read counts as holding nothing.
pub fn token_for(config: &RemoteConfig) -> Result<(Option<String>, TokenSource)> {
    if let Some(var) = &config.token_env {
        return match std::env::var(var) {
            Ok(t) if !t.is_empty() => Ok((Some(t), TokenSource::Env(var.clone()))),
            _ => bail!("set {var} to the token for {}", config.url),
        };
    }
    match keychain::load(&config.url) {
        Ok(Some(t)) => Ok((Some(t), TokenSource::Keychain)),
        Ok(None) | Err(_) => Ok((None, TokenSource::None)),
    }
}

/// The hub `config` describes, with its token.
pub fn connect(config: &RemoteConfig, timeout: Duration) -> Result<(HttpRemote, TokenSource)> {
    let (token, source) = token_for(config)?;
    let mut remote = HttpRemote::new(&config.url, &config.store).with_timeout(Some(timeout));
    if let Some(t) = token {
        remote = remote.with_token(t);
    }
    Ok((remote, source))
}

/// Explain a hub's refusal of the token.
pub fn with_hint(e: impl std::fmt::Display, name: &str, config: &RemoteConfig) -> anyhow::Error {
    let msg = e.to_string();
    if msg.contains("401") {
        anyhow::anyhow!(
            "{msg}\nthe hub wants a token this machine doesn't have: \
             `printf '%s' \"$TOKEN\" | asd remote add {name} {} --token-stdin`",
            config.url
        )
    } else {
        anyhow::anyhow!(msg)
    }
}

/// The remote to use, or `None` (quiet only) when the store has none.
fn chosen(cfg: &Config, name: Option<&str>, quiet: bool) -> Result<Option<(String, RemoteConfig)>> {
    let remotes = remotes_at(&cfg.db_path)?;
    match choose_remote(&remotes, name)? {
        Some(r) => Ok(Some(r)),
        None if quiet => Ok(None),
        None => bail!(
            "this store ({}) has no remote: `asd remote add hub <url>`",
            cfg.db_path.display()
        ),
    }
}

pub fn run_push(cfg: &Config, args: PushArgs) -> Result<()> {
    let Some((name, config)) = chosen(cfg, args.remote.as_deref(), args.quiet)? else {
        return Ok(());
    };
    let (remote, _) = connect(&config, Duration::from_secs(args.timeout))?;
    let engine = Engine::open_sqlite(&cfg.db_path)?;
    let summary =
        hub_sync::push(&engine, &name, &remote).map_err(|e| with_hint(e, &name, &config))?;
    // Plan W t-009: the contract manifest goes too, for cross-repo impact on
    // the hub. The judgment is what matters; a manifest that didn't go is
    // reported, not fatal.
    let contracts = contracts::publish(&engine, &name, &remote, &cfg.agent_id);
    let mut out = serde_json::to_value(&summary)?;
    match contracts {
        Ok(c) => out["contracts"] = serde_json::to_value(&c)?,
        Err(e) => {
            if !args.quiet {
                eprintln!("asd push: the contract manifest wasn't published: {e}");
            }
            out["contracts_error"] = json!(e.to_string());
        }
    }
    if !args.quiet {
        println!("{}", serde_json::to_string_pretty(&out)?);
    }
    Ok(())
}

pub fn run_pull(cfg: &Config, args: PullArgs) -> Result<()> {
    let Some((name, config)) = chosen(cfg, args.remote.as_deref(), args.quiet)? else {
        return Ok(());
    };
    let (remote, _) = connect(&config, Duration::from_secs(args.timeout))?;
    let engine = Engine::open_sqlite(&cfg.db_path)?;
    let summary = hub_sync::pull(&engine, &name, &remote, &cfg.agent_id)
        .map_err(|e| with_hint(e, &name, &config))?;
    if !args.quiet {
        println!("{}", serde_json::to_string_pretty(&summary)?);
    }
    Ok(())
}
