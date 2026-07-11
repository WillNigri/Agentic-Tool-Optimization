// v2.11 PR-12.6 — Shared `ato` binary discovery.
//
// `methodology::runner::dispatch_cell` shells out to spawn `ato
// dispatch …`. Until this PR it hard-coded `std::env::current_exe()`,
// which meant a developer running ATO from a fresh `cargo build` could
// never reach API providers — the dev binary's keychain ACL on macOS
// is different from the prod-app-bundle's, so decryption of stored
// provider keys silently failed.
//
// Will's correction (2026-05-25): the keys aren't broken; the dev
// binary's identity is. Pointing the spawn at the prod binary fixes
// every API provider in one move.
//
// This module mirrors the resolution chain `commands/cron.rs` /
// `apps/desktop/src-tauri/src/commands/mod.rs` already use for cron
// jobs that dispatch headlessly. Same env-var name, same fallbacks,
// same precedence so a customer who sets ATO_CLI_PATH once gets the
// same behavior across cron, methodology runner, and diagnose.
//
// Resolution chain (first hit wins):
//   1. $ATO_CLI_PATH override.
//   2. std::env::current_exe()     (the calling binary itself, when it
//      is actually named `ato` / `ato-*` and still exists on disk).
//   3. `which("ato")` (PATH lookup).
//   4. /opt/homebrew/bin/ato       (Apple Silicon Homebrew default).
//   5. /usr/local/bin/ato          (Intel Homebrew / manual installs).
//   6. /Applications/ATO.app/Contents/MacOS/ato (macOS app bundle).
//
// Self-consistency rationale: when `ato bench` shells out to `ato dispatch`,
// bench should dispatch through the same binary that is already running unless
// the operator explicitly set $ATO_CLI_PATH. That avoids the 2026-07-11
// two-binary trap where a dev-built bench silently spawned the Homebrew prod
// binary, so dispatch-layer changes never executed and receipt schemas could
// drift mid-run. We still guard the current_exe branch by file name to avoid
// weird embedding contexts such as Cargo test harness binaries.

use anyhow::Result;
use std::path::{Path, PathBuf};

const ATO_BINARY_CANDIDATES: &[&str] = &[
    "/opt/homebrew/bin/ato",
    "/usr/local/bin/ato",
    "/Applications/ATO.app/Contents/MacOS/ato",
];

fn looks_like_ato_binary(path: &Path) -> bool {
    if !path.exists() {
        return false;
    }
    let in_cargo_test_deps_dir = path
        .components()
        .any(|component| component.as_os_str() == "deps");
    match path.file_name().and_then(|name| name.to_str()) {
        Some("ato") => true,
        Some(name) if name.starts_with("ato-") && !in_cargo_test_deps_dir => true,
        _ => false,
    }
}

fn resolve_ato_binary_with(
    env_override: Option<String>,
    current_exe: Option<PathBuf>,
    which_ato: Option<PathBuf>,
    candidates: &[&str],
) -> Result<PathBuf> {
    if let Some(p) = env_override.filter(|p| !p.is_empty()) {
        return Ok(PathBuf::from(p));
    }

    if let Some(p) = current_exe.filter(|p| looks_like_ato_binary(p)) {
        return Ok(p);
    }

    if let Some(p) = which_ato {
        return Ok(p);
    }

    for candidate in candidates {
        let path = Path::new(candidate);
        if path.exists() {
            return Ok(path.to_path_buf());
        }
    }

    anyhow::bail!("could not resolve any `ato` binary")
}

pub fn resolve_ato_binary() -> Result<PathBuf> {
    resolve_ato_binary_with(
        std::env::var("ATO_CLI_PATH").ok(),
        std::env::current_exe().ok(),
        which::which("ato").ok(),
        ATO_BINARY_CANDIDATES,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(unix)]
    use std::os::unix::fs::PermissionsExt;
    use std::sync::Mutex;

    static ENV_LOCK: Mutex<()> = Mutex::new(());

    fn with_env_vars<F: FnOnce()>(ato_cli_path: Option<&str>, path: Option<&std::path::Path>, f: F) {
        let _guard = ENV_LOCK.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        let old_ato_cli_path = std::env::var_os("ATO_CLI_PATH");
        let old_path = std::env::var_os("PATH");

        match ato_cli_path {
            Some(value) => std::env::set_var("ATO_CLI_PATH", value),
            None => std::env::remove_var("ATO_CLI_PATH"),
        }
        match path {
            Some(value) => std::env::set_var("PATH", value),
            None => std::env::remove_var("PATH"),
        }

        f();

        match old_ato_cli_path {
            Some(value) => std::env::set_var("ATO_CLI_PATH", value),
            None => std::env::remove_var("ATO_CLI_PATH"),
        }
        match old_path {
            Some(value) => std::env::set_var("PATH", value),
            None => std::env::remove_var("PATH"),
        }
    }

    fn touch(dir: &std::path::Path, name: &str) -> PathBuf {
        let path = dir.join(name);
        std::fs::write(&path, b"#!/bin/sh\n").unwrap();
        #[cfg(unix)]
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        path
    }

    #[test]
    fn ato_cli_path_env_var_takes_precedence() {
        let tmp = tempfile::tempdir().unwrap();
        let path_dir = tempfile::tempdir().unwrap();
        let path_hit = touch(path_dir.path(), "ato");
        with_env_vars(
            Some(tmp.path().join("explicit-override").to_str().unwrap()),
            Some(path_dir.path()),
            || {
                let p = resolve_ato_binary().unwrap();
                assert_eq!(p, tmp.path().join("explicit-override"));
                assert_ne!(p, path_hit);
            },
        );
    }

    #[test]
    fn current_exe_is_used_when_it_looks_like_ato() {
        let tmp = tempfile::tempdir().unwrap();
        let current = touch(tmp.path(), "ato-dev");
        let which_hit = touch(tmp.path(), "ato");
        let p = resolve_ato_binary_with(
            None,
            Some(current.clone()),
            Some(which_hit),
            &[],
        )
        .unwrap();
        assert_eq!(p, current);
    }

    #[test]
    fn non_ato_current_exe_falls_back_to_which_in_tests() {
        let path_dir = tempfile::tempdir().unwrap();
        let path_hit = touch(path_dir.path(), "ato");
        with_env_vars(Some(""), Some(path_dir.path()), || {
            let p = resolve_ato_binary().unwrap();
            // Cargo test binaries are not named `ato`, so current_exe must
            // not win here; PATH should supply the fake `ato` instead.
            assert_eq!(p, path_hit);
        });
    }

    #[test]
    fn non_ato_current_exe_falls_back_to_candidates() {
        let tmp = tempfile::tempdir().unwrap();
        let candidate = touch(tmp.path(), "ato");
        let candidate_str = candidate.to_str().unwrap().to_owned();
        let p = resolve_ato_binary_with(
            None,
            Some(tmp.path().join("cli_path-test-harness")),
            None,
            &[candidate_str.as_str()],
        )
        .unwrap();
        assert_eq!(p, candidate);
    }

    #[test]
    fn resolve_errors_when_nothing_matches() {
        let tmp = tempfile::tempdir().unwrap();
        let err = resolve_ato_binary_with(
            None,
            Some(tmp.path().join("cli_path-test-harness")),
            None,
            &[],
        )
        .unwrap_err();
        assert!(err.to_string().contains("could not resolve any `ato` binary"));
    }
}
