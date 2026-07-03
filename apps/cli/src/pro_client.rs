// Thin client that delegates Pro-tier methodology features to the
// `ato-pro` binary (distributed only to Pro subscribers; not in the
// OSS release artifacts).
//
// Why this module exists:
//   v2.11 PR-12.8 moved the methodology diagnose + --apply
//   implementations out of this repo into the private ato-cloud Rust
//   workspace. The OSS CLI keeps the user-facing `ato evaluations
//   methodology diagnose` subcommand for muscle-memory and discovery,
//   but the implementation now subprocess-delegates to `ato-pro`.
//
// Discovery order for the Pro binary:
//   1. $ATO_PRO_PATH        (explicit override)
//   2. ~/.ato/bin/ato-pro   (default install location used by
//                            `ato pro install`)
//   3. `which ato-pro`      (in case the user dropped it on $PATH
//                            themselves)
//
// If none resolve, the customer sees a single sentence pointing them
// at the dashboard. We deliberately do not 503 silently — the gate is
// explicit so it's obvious whose job it is to fix the missing piece.

use anyhow::{anyhow, Result};
use std::path::PathBuf;
use std::process::Command;

const ATO_PRO_DOWNLOAD_URL: &str = "https://agentictool.ai/account#download-pro";

pub fn locate_pro_binary() -> Option<PathBuf> {
    if let Ok(p) = std::env::var("ATO_PRO_PATH") {
        let path = PathBuf::from(p);
        if path.exists() {
            return Some(path);
        }
    }
    let mut default = crate::db::home_dir();
    default.push(".ato");
    default.push("bin");
    default.push("ato-pro");
    if default.exists() {
        return Some(default);
    }
    which::which("ato-pro").ok()
}

pub fn require_pro_binary() -> Result<PathBuf> {
    locate_pro_binary().ok_or_else(|| {
        anyhow!(
            "This command is part of ATO Pro and requires the `ato-pro` binary, which is not installed.\n\
             \n\
             Install:    ato pro install     (downloads + verifies the binary; requires Pro subscription)\n\
             Subscribe:  {}\n\
             \n\
             What you get: codified diagnose proposals against your methodology runs, safe `--apply` with\n\
             lineage tracking, and scheduled re-runs. The OSS CLI keeps the surface; the heavy lifting\n\
             lives in the Pro binary so we can ship it without leaking the implementation.",
            ATO_PRO_DOWNLOAD_URL
        )
    })
}

/// Forward a methodology subcommand verbatim to `ato-pro`. The CLI
/// flags here are the same shape that `ato-pro --help` accepts — we
/// don't reparse, we just hand the user's args through and let the
/// Pro binary do the work.
pub fn delegate(subcommand: &str, args: &[String], db_path: &std::path::Path, human: bool, quiet: bool) -> Result<()> {
    let bin = require_pro_binary()?;
    let mut cmd = Command::new(&bin);
    cmd.arg(subcommand);
    for a in args {
        cmd.arg(a);
    }
    cmd.arg("--db").arg(db_path);
    if human {
        cmd.arg("--human");
    }
    if quiet {
        cmd.arg("--quiet");
    }
    let status = cmd
        .status()
        .map_err(|e| anyhow!("spawn ato-pro at {}: {}", bin.display(), e))?;
    if !status.success() {
        anyhow::bail!(
            "ato-pro {} failed with exit code {:?}",
            subcommand,
            status.code()
        );
    }
    Ok(())
}

pub fn delegate_capture(
    subcommand: &str,
    args: &[String],
    db_path: &std::path::Path,
) -> Result<String> {
    let bin = require_pro_binary()?;
    let mut cmd = Command::new(&bin);
    cmd.arg(subcommand);
    for a in args {
        cmd.arg(a);
    }
    cmd.arg("--db").arg(db_path);
    // --quiet (and never --human): keep stdout pure machine-JSON so the caller
    // can parse it; progress/log lines on stdout would otherwise corrupt the
    // JSON (war-room PR-4, claude/gemini).
    cmd.arg("--quiet");
    let output = cmd
        .output()
        .map_err(|e| anyhow!("spawn ato-pro at {}: {}", bin.display(), e))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
        anyhow::bail!(
            "ato-pro {} failed with exit code {:?}: {}",
            subcommand,
            output.status.code(),
            stderr
        );
    }
    Ok(String::from_utf8_lossy(&output.stdout).to_string())
}


/// Authed JSON POST to a Pro gateway endpoint (server-side tier gate — a
/// 402 comes back with the upgrade path, this client adds no gating of
/// its own). Returns the response body on 2xx.
pub fn post_pro_json(path: &str, payload: &serde_json::Value) -> anyhow::Result<String> {
    let token = crate::commands::pro::read_token()
        .ok_or_else(|| anyhow::anyhow!("Not signed in. Run `ato login` first."))?;
    let client = crate::commands::pro::http_client()
        .map_err(|e| anyhow::anyhow!(e))?;
    let url = format!("{}{}", crate::commands::pro::api_base(), path);
    let resp = client
        .post(&url)
        .bearer_auth(&token)
        .json(payload)
        .send()
        .map_err(|e| anyhow::anyhow!("POST {url}: {e}"))?;
    let status = resp.status().as_u16();
    let body = resp.text().unwrap_or_default();
    match status {
        200..=299 => Ok(body),
        402 => anyhow::bail!(
            "This is ATO Pro content — submitting to the hosted leaderboard requires a \
             Pro subscription (`ato pro enable`). Reading the board is free."
        ),
        other => anyhow::bail!("POST {url} failed: HTTP {other}: {body}"),
    }
}
