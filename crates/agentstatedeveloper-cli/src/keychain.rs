//! A hub's token, kept in the OS keychain (DESIGN.md Plan W t-006).
//!
//! The token never goes into the store or the repository. It's filed under
//! the remote's URL, so every repository connected to one hub uses the token
//! stored once. Where there's no keychain (a headless Linux box, CI), a
//! remote names an environment variable instead (`asd remote add
//! --token-env`).
//!
//! - macOS: the login Keychain; Windows: the Credential Manager (through
//!   `keyring`).
//! - Linux and the rest: the Secret Service, through libsecret's
//!   `secret-tool`, which reads the token on stdin, so it never shows in a
//!   process list.

use anyhow::Result;

/// The service the tokens are filed under.
pub const SERVICE: &str = "asd-hub";

/// Where tokens go on this machine, for messages.
pub fn backend() -> &'static str {
    imp::BACKEND
}

/// Keep `token` for the hub at `url`, replacing any token kept for it.
pub fn store(url: &str, token: &str) -> Result<()> {
    imp::store(url, token)
}

/// The token kept for the hub at `url`, if any.
pub fn load(url: &str) -> Result<Option<String>> {
    imp::load(url)
}

/// Forget the token kept for the hub at `url`. Returns whether there was one.
pub fn forget(url: &str) -> Result<bool> {
    imp::forget(url)
}

#[cfg(any(target_os = "macos", target_os = "windows"))]
mod imp {
    use anyhow::{Context, Result};
    use keyring::{Entry, Error};

    use super::SERVICE;

    #[cfg(target_os = "macos")]
    pub const BACKEND: &str = "the macOS Keychain";
    #[cfg(target_os = "windows")]
    pub const BACKEND: &str = "the Windows Credential Manager";

    fn entry(url: &str) -> Result<Entry> {
        Entry::new(SERVICE, url).with_context(|| format!("open {BACKEND}"))
    }

    pub fn store(url: &str, token: &str) -> Result<()> {
        entry(url)?
            .set_password(token)
            .with_context(|| format!("keep the token in {BACKEND}"))
    }

    pub fn load(url: &str) -> Result<Option<String>> {
        match entry(url)?.get_password() {
            Ok(token) => Ok(Some(token)),
            Err(Error::NoEntry) => Ok(None),
            Err(e) => Err(e).with_context(|| format!("read the token from {BACKEND}")),
        }
    }

    pub fn forget(url: &str) -> Result<bool> {
        match entry(url)?.delete_credential() {
            Ok(()) => Ok(true),
            Err(Error::NoEntry) => Ok(false),
            Err(e) => Err(e).with_context(|| format!("remove the token from {BACKEND}")),
        }
    }
}

#[cfg(not(any(target_os = "macos", target_os = "windows")))]
mod imp {
    use std::io::Write;
    use std::process::{Command, Stdio};

    use anyhow::{Context, Result, bail};

    use super::SERVICE;

    pub const BACKEND: &str = "the Secret Service (secret-tool)";

    fn attrs(url: &str) -> [&str; 4] {
        ["service", SERVICE, "account", url]
    }

    fn missing(e: std::io::Error) -> anyhow::Error {
        anyhow::anyhow!(
            "there's no keychain to keep the token in ({e}): install libsecret's `secret-tool` \
             and run a Secret Service, or name an environment variable with --token-env"
        )
    }

    pub fn store(url: &str, token: &str) -> Result<()> {
        let mut child = Command::new("secret-tool")
            .arg("store")
            .arg(format!("--label=asd hub token for {url}"))
            .args(attrs(url))
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(missing)?;
        child
            .stdin
            .take()
            .context("secret-tool's stdin")?
            .write_all(token.as_bytes())
            .context("send the token to secret-tool")?;
        let out = child.wait_with_output().context("run secret-tool")?;
        if !out.status.success() {
            bail!(
                "secret-tool couldn't keep the token: {}",
                String::from_utf8_lossy(&out.stderr).trim()
            );
        }
        Ok(())
    }

    pub fn load(url: &str) -> Result<Option<String>> {
        let out = Command::new("secret-tool")
            .arg("lookup")
            .args(attrs(url))
            .stdin(Stdio::null())
            .output()
            .map_err(missing)?;
        // Not found exits 1 with nothing on stdout.
        let token = String::from_utf8_lossy(&out.stdout).trim().to_string();
        Ok((out.status.success() && !token.is_empty()).then_some(token))
    }

    pub fn forget(url: &str) -> Result<bool> {
        let had = load(url)?.is_some();
        if had {
            let out = Command::new("secret-tool")
                .arg("clear")
                .args(attrs(url))
                .stdin(Stdio::null())
                .output()
                .map_err(missing)?;
            if !out.status.success() {
                bail!(
                    "secret-tool couldn't remove the token: {}",
                    String::from_utf8_lossy(&out.stderr).trim()
                );
            }
        }
        Ok(had)
    }
}
