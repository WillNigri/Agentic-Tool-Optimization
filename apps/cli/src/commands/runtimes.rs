// v2.3.33 Phase 6.x-I — Runtime-binary health check.
//
// Why this exists: when ATO spawns a runtime CLI whose Developer ID
// cert has been revoked (or which is quarantined / unsigned), macOS
// either pops a generic malware dialog and silently kills the parent
// process (cert revocation), or refuses to exec (quarantine). The
// user sees ATO crash or a confusing error with no actionable path.
//
// This module runs `codesign --verify --verbose=2 <path>` + reads
// `com.apple.quarantine` xattr for every detected runtime, classifies
// the result, and returns a per-runtime health row with a concrete
// fix command when applicable. Agents read the JSON output; the
// desktop reads the same shape via a future Tauri command to drive
// an in-app banner.
//
// On non-macOS hosts the check is a no-op (status = "ok") since
// Gatekeeper / xattr / codesign only apply to Darwin.

use anyhow::Result;
use serde::Serialize;
use std::path::PathBuf;
use std::process::Command;

use crate::output::{emit_human, emit_json, Opts};

/// Runtimes we know how to spawn locally (api providers are excluded
/// — they're network-only and don't have a binary to verify).
const RUNTIMES: &[&str] = &["claude", "codex", "gemini", "grok-build", "hermes", "openclaw"];

#[derive(Debug, Serialize)]
pub struct HealthRow {
    pub runtime: &'static str,
    pub binary_path: Option<String>,
    /// One of: `ok`, `missing`, `revoked`, `quarantined`, `unsigned`,
    /// `unknown`. `ok` means the binary is on PATH and passes
    /// codesign / xattr checks. `unknown` covers the unlikely case
    /// where codesign itself fails to run.
    pub status: String,
    /// Human-readable detail (the relevant snippet from codesign /
    /// the xattr value). Useful for agents that want to render an
    /// explanation without re-running the check.
    pub detail: Option<String>,
    /// Shell one-liner the user can run to fix the issue. None when
    /// the runtime is healthy or when there's no canned fix (e.g.
    /// unsigned third-party CLI — the right action depends).
    pub fix_command: Option<String>,
}

/// Show or set whether a CLI runtime dispatches on its subscription
/// (default — no API billing) or the stored API key (`runtime_auth_mode.
/// <runtime>` in settings). See byok::byok_env_value for how this is read.
pub fn run_auth_mode(
    db_path: &PathBuf,
    runtime: &str,
    mode: Option<&str>,
    opts: &Opts,
) -> Result<()> {
    // CLI runtimes with a subscription-vs-key choice.
    if !matches!(runtime, "claude" | "codex" | "gemini" | "grok-build") {
        anyhow::bail!(
            "auth-mode applies to claude / codex / gemini / grok-build (CLI runtimes with a subscription); '{}' has no such choice",
            runtime
        );
    }
    let key = format!("runtime_auth_mode.{}", runtime);

    match mode {
        None => {
            // Show current (absent = subscription default).
            let conn = crate::db::open_readonly(db_path)?;
            let current: String = conn
                .query_row("SELECT value FROM settings WHERE key = ?1", [&key], |r| {
                    r.get::<_, String>(0)
                })
                .unwrap_or_else(|_| "subscription".to_string());
            if opts.human {
                emit_human(&format!("{} auth mode: {} (default is subscription)", runtime, current));
            } else {
                emit_json(&serde_json::json!({
                    "runtime": runtime,
                    "auth_mode": current,
                    "is_default": conn.query_row("SELECT 1 FROM settings WHERE key = ?1", [&key], |_| Ok(())).is_err(),
                }))?;
            }
            Ok(())
        }
        Some(raw) => {
            // Normalize: subscription | sub → subscription; api | api_key | key → api_key.
            let normalized = match raw.to_lowercase().as_str() {
                "subscription" | "sub" => "subscription",
                "api" | "api_key" | "key" => "api_key",
                other => anyhow::bail!(
                    "invalid mode '{}'. Use 'subscription' (CLI login, no API billing) or 'api' (bill your stored API key)",
                    other
                ),
            };
            let conn = crate::db::open_readwrite(db_path)?;
            conn.execute(
                "INSERT INTO settings (key, value) VALUES (?1, ?2)
                 ON CONFLICT(key) DO UPDATE SET value = excluded.value",
                rusqlite::params![key, normalized],
            )?;
            if opts.human {
                let note = if normalized == "api_key" {
                    " — dispatches will bill your stored API key (real cost)"
                } else {
                    " — dispatches use the CLI subscription (no API billing)"
                };
                emit_human(&format!("Set {} auth mode to {}{}", runtime, normalized, note));
            } else {
                emit_json(&serde_json::json!({ "runtime": runtime, "auth_mode": normalized }))?;
            }
            Ok(())
        }
    }
}

pub fn run_health_check(opts: &Opts) -> Result<()> {
    let rows: Vec<HealthRow> = RUNTIMES.iter().map(|r| check_one(r)).collect();
    if opts.human {
        emit_human(&format!("Runtime health: {} checked", rows.len()));
        for r in &rows {
            let tag = match r.status.as_str() {
                "ok" => "✓ ok",
                "missing" => "—  not installed",
                "revoked" => "✗  cert REVOKED",
                "quarantined" => "✗  quarantined",
                "unsigned" => "?  unsigned",
                _ => "?  unknown",
            };
            emit_human(&format!(
                "  {:10} {}{}",
                r.runtime,
                tag,
                r.binary_path
                    .as_deref()
                    .map(|p| format!("  ({})", p))
                    .unwrap_or_default(),
            ));
            if let Some(d) = &r.detail {
                emit_human(&format!("             reason: {}", d));
            }
            if let Some(fix) = &r.fix_command {
                emit_human(&format!("             fix:    {}", fix));
            }
        }
    } else {
        emit_json(&rows)?;
    }
    Ok(())
}

fn check_one(runtime: &'static str) -> HealthRow {
    // Prefer resolve_runtime_cli so slugs whose binary name differs
    // (grok-build → `grok`, plus ~/.grok/bin fallback) still resolve.
    let binary = match crate::runtime::resolve_runtime_cli(runtime) {
        Ok(p) => p,
        Err(_) => {
            return HealthRow {
                runtime,
                binary_path: None,
                status: "missing".into(),
                detail: Some(format!(
                    "'{}' CLI not found (binary not on PATH{})",
                    runtime,
                    if runtime == "grok-build" {
                        " and ~/.grok/bin/grok missing"
                    } else {
                        ""
                    }
                )),
                fix_command: install_command_for(runtime).map(String::from),
            };
        }
    };

    // Non-macOS: nothing useful to check; if which() found it, call
    // it OK. Linux/Windows users don't hit Gatekeeper issues.
    if !cfg!(target_os = "macos") {
        return HealthRow {
            runtime,
            binary_path: Some(binary.display().to_string()),
            status: "ok".into(),
            detail: None,
            fix_command: None,
        };
    }

    // Quarantine xattr is the fast-fail check — if the binary was
    // downloaded by a browser / curl with the flag set, Gatekeeper
    // will block exec on first run.
    if let Some(qval) = read_quarantine_xattr(&binary) {
        return HealthRow {
            runtime,
            binary_path: Some(binary.display().to_string()),
            status: "quarantined".into(),
            detail: Some(format!("com.apple.quarantine = {}", qval)),
            fix_command: Some(format!(
                "xattr -d com.apple.quarantine {}",
                shell_quote(&binary.display().to_string())
            )),
        };
    }

    // v2.3.44 — when the runtime CLI is an npm-installed JS shim,
    // the codesign check on the shim itself returns "not signed at
    // all" because text scripts aren't signable. The Mach-O sidecar
    // bundled in the package's optional platform dependency is what
    // actually gets revoked / quarantined. Try to walk into the
    // surrounding node_modules and check THAT binary; if found, use
    // its signature status instead of the shim's.
    let effective = if is_node_shim(&binary) {
        find_node_sidecar_binary(&binary, runtime).unwrap_or(binary.clone())
    } else {
        binary.clone()
    };

    // codesign --verify catches the headline case: revoked Developer
    // ID certs (CSSMERR_TP_CERT_REVOKED). Triggered on Will's machine
    // 2026-05-11 when Apple revoked OpenAI's signing cert.
    let codesign_out = Command::new("codesign")
        .args(["--verify", "--verbose=2", &effective.display().to_string()])
        .output();
    match codesign_out {
        Ok(out) => {
            let stderr = String::from_utf8_lossy(&out.stderr).to_string();
            if stderr.contains("CSSMERR_TP_CERT_REVOKED") {
                HealthRow {
                    runtime,
                    binary_path: Some(effective.display().to_string()),
                    status: "revoked".into(),
                    detail: Some(extract_codesign_reason(&stderr)),
                    fix_command: install_command_for(runtime).map(String::from),
                }
            } else if stderr.contains("not signed at all") {
                HealthRow {
                    runtime,
                    binary_path: Some(effective.display().to_string()),
                    status: "unsigned".into(),
                    detail: Some("code object is not signed at all".into()),
                    // No automatic fix — unsigned third-party CLIs can
                    // still run; we just flag it so the user knows.
                    fix_command: None,
                }
            } else if out.status.success() {
                HealthRow {
                    runtime,
                    binary_path: Some(effective.display().to_string()),
                    status: "ok".into(),
                    detail: None,
                    fix_command: None,
                }
            } else {
                HealthRow {
                    runtime,
                    binary_path: Some(effective.display().to_string()),
                    status: "unknown".into(),
                    detail: Some(extract_codesign_reason(&stderr)),
                    fix_command: None,
                }
            }
        }
        Err(e) => HealthRow {
            runtime,
            binary_path: Some(effective.display().to_string()),
            status: "unknown".into(),
            detail: Some(format!("codesign invocation failed: {}", e)),
            fix_command: None,
        },
    }
}

fn read_quarantine_xattr(path: &PathBuf) -> Option<String> {
    let out = Command::new("xattr")
        .args(["-p", "com.apple.quarantine", &path.display().to_string()])
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let v = String::from_utf8_lossy(&out.stdout).trim().to_string();
    if v.is_empty() {
        None
    } else {
        Some(v)
    }
}

/// Pull the most informative line out of codesign's stderr. Falls
/// back to the whole blob trimmed to ~200 chars if no specific marker
/// is present.
fn extract_codesign_reason(stderr: &str) -> String {
    for line in stderr.lines() {
        let l = line.trim();
        if l.contains("CSSMERR_") || l.starts_with("Sealed Resources") || l.contains("invalid") {
            return l.to_string();
        }
    }
    let trimmed = stderr.trim();
    if trimmed.len() > 200 {
        format!("{}…", &trimmed[..200])
    } else {
        trimmed.to_string()
    }
}

/// Canned install/reinstall command per runtime. Used as the fix
/// suggestion for both `missing` and `revoked`, since both are
/// resolved by reinstalling from npm (which pulls a freshly-signed
/// binary).
/// True when the file is a `#!/usr/bin/env node` (or similar) text
/// script. We read the first 16 bytes and look for a shebang +
/// "node" mention. Lets us tell an npm-installed JS shim apart from
/// a real Mach-O binary.
fn is_node_shim(path: &PathBuf) -> bool {
    use std::io::Read;
    let mut f = match std::fs::File::open(path) {
        Ok(f) => f,
        Err(_) => return false,
    };
    let mut buf = [0u8; 32];
    let n = f.read(&mut buf).unwrap_or(0);
    if n < 3 || &buf[..2] != b"#!" {
        return false;
    }
    let head = String::from_utf8_lossy(&buf[..n]).to_string();
    head.contains("node")
}

/// Walk into the package's `node_modules/` looking for a platform
/// sidecar Mach-O. Vendors typically use the pattern
/// `node_modules/@<scope>/<pkg>-darwin-<arch>/<runtime>` (anthropic
/// / openai / google all do this). We look up two levels because
/// the shim lives at `<prefix>/bin/<runtime>` and the package root
/// is `<prefix>/lib/node_modules/<pkg>` or `<prefix>/node_modules/<pkg>`.
fn find_node_sidecar_binary(shim: &PathBuf, runtime: &str) -> Option<PathBuf> {
    let arch = if cfg!(target_arch = "aarch64") {
        "arm64"
    } else {
        "x64"
    };
    let target_dir_suffix = format!("darwin-{}", arch);

    // The shim's parent is .../bin; walk up to .../lib (or sibling)
    // and search node_modules trees. Bounded to 4 levels up to keep
    // the search cheap for nvm / brew / fnm layouts.
    let mut cursor = shim.parent()?.to_path_buf();
    for _ in 0..4 {
        // Direct sibling: <prefix>/lib/node_modules/<...>
        let nm = cursor.join("lib").join("node_modules");
        if nm.exists() {
            if let Some(found) = scan_node_modules(&nm, runtime, &target_dir_suffix) {
                return Some(found);
            }
        }
        // Or <prefix>/node_modules/<...> directly
        let nm2 = cursor.join("node_modules");
        if nm2.exists() {
            if let Some(found) = scan_node_modules(&nm2, runtime, &target_dir_suffix) {
                return Some(found);
            }
        }
        cursor = match cursor.parent() {
            Some(p) => p.to_path_buf(),
            None => return None,
        };
    }
    None
}

fn scan_node_modules(nm: &std::path::Path, runtime: &str, target_suffix: &str) -> Option<PathBuf> {
    // Look for `*-darwin-<arch>` package directories. Some layouts
    // hoist them to the top of node_modules (anthropic claude-code);
    // others nest them inside the parent package's own node_modules
    // (openai codex: @openai/codex/node_modules/@openai/codex-darwin-arm64).
    // Recurse one level into each package + each `node_modules`
    // sub-tree to find both shapes.
    let top = std::fs::read_dir(nm).ok()?;
    for entry in top.flatten() {
        let p = entry.path();
        let name = entry.file_name().to_string_lossy().to_string();
        if !p.is_dir() {
            continue;
        }
        if name.starts_with('@') {
            // Scoped — recurse one level: @vendor/<pkg>
            let inner = match std::fs::read_dir(&p) {
                Ok(it) => it,
                Err(_) => continue,
            };
            for sub in inner.flatten() {
                let subp = sub.path();
                let subname = sub.file_name().to_string_lossy().to_string();
                if !subp.is_dir() {
                    continue;
                }
                if subname.ends_with(target_suffix) {
                    if let Some(found) = walk_for_macho(&subp, runtime, 4) {
                        return Some(found);
                    }
                }
                // Nested-node_modules layout: @vendor/<pkg>/node_modules/...
                let nested = subp.join("node_modules");
                if nested.exists() {
                    if let Some(found) = scan_node_modules(&nested, runtime, target_suffix) {
                        return Some(found);
                    }
                }
            }
        } else if name.ends_with(target_suffix) {
            if let Some(found) = walk_for_macho(&p, runtime, 4) {
                return Some(found);
            }
        } else if p.is_dir() {
            // Unscoped package with possibly its own node_modules.
            let nested = p.join("node_modules");
            if nested.exists() {
                if let Some(found) = scan_node_modules(&nested, runtime, target_suffix) {
                    return Some(found);
                }
            }
        }
    }
    None
}

fn walk_for_macho(root: &std::path::Path, runtime: &str, depth_budget: usize) -> Option<PathBuf> {
    if depth_budget == 0 {
        return None;
    }
    // First check the obvious case: a file directly named after the
    // runtime at this directory level.
    let direct = root.join(runtime);
    if direct.is_file() && is_macho(&direct) {
        return Some(direct);
    }
    // Otherwise recurse into immediate child directories. Bounded by
    // depth_budget so we don't walk into transitive deps if a package
    // layout is unusual.
    let it = std::fs::read_dir(root).ok()?;
    for entry in it.flatten() {
        let p = entry.path();
        if p.is_dir() {
            if let Some(found) = walk_for_macho(&p, runtime, depth_budget - 1) {
                return Some(found);
            }
        }
    }
    None
}

fn is_macho(path: &std::path::Path) -> bool {
    use std::io::Read;
    let mut f = match std::fs::File::open(path) {
        Ok(f) => f,
        Err(_) => return false,
    };
    let mut buf = [0u8; 4];
    if f.read(&mut buf).unwrap_or(0) < 4 {
        return false;
    }
    // Mach-O magic numbers: 0xfeedface (32-bit), 0xfeedfacf (64-bit),
    // 0xcafebabe (fat binary). Little-endian flavors flip the bytes;
    // accept both orderings.
    matches!(
        buf,
        [0xfe, 0xed, 0xfa, 0xce]
            | [0xfe, 0xed, 0xfa, 0xcf]
            | [0xce, 0xfa, 0xed, 0xfe]
            | [0xcf, 0xfa, 0xed, 0xfe]
            | [0xca, 0xfe, 0xba, 0xbe]
            | [0xbe, 0xba, 0xfe, 0xca]
    )
}

fn install_command_for(runtime: &str) -> Option<&'static str> {
    match runtime {
        "claude" => Some("npm install -g @anthropic-ai/claude-code@latest"),
        "codex" => Some("npm install -g @openai/codex@latest"),
        "gemini" => Some("npm install -g @google/gemini-cli@latest"),
        "grok-build" => Some("curl -fsSL https://x.ai/cli/install.sh | bash"),
        // Hermes / OpenClaw aren't on npm; users install via their
        // own docs. Leaving fix_command None nudges them to the
        // upstream README rather than running a wrong-shape command.
        _ => None,
    }
}

fn shell_quote(s: &str) -> String {
    if s.chars().all(|c| {
        c.is_ascii_alphanumeric()
            || matches!(c, '/' | '.' | '_' | '-' | '~')
    }) {
        s.to_string()
    } else {
        format!("'{}'", s.replace('\'', "'\\''"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn install_commands_for_known_runtimes() {
        assert!(install_command_for("claude").unwrap().contains("claude-code"));
        assert!(install_command_for("codex").unwrap().contains("codex"));
        assert!(install_command_for("gemini").unwrap().contains("gemini-cli"));
        assert!(install_command_for("grok-build")
            .unwrap()
            .contains("x.ai/cli/install.sh"));
        assert!(install_command_for("hermes").is_none());
        assert!(install_command_for("openclaw").is_none());
    }

    #[test]
    fn extracts_revoked_cert_line() {
        let stderr = "/usr/local/bin/codex: code is signed but…\n\
                      /usr/local/bin/codex: CSSMERR_TP_CERT_REVOKED";
        assert!(extract_codesign_reason(stderr).contains("CSSMERR_TP_CERT_REVOKED"));
    }

    #[test]
    fn shell_quote_passes_simple_paths_through() {
        assert_eq!(shell_quote("/usr/local/bin/codex"), "/usr/local/bin/codex");
    }

    #[test]
    fn shell_quote_wraps_spaces() {
        let q = shell_quote("/path with space/bin");
        assert_eq!(q, "'/path with space/bin'");
    }
}
