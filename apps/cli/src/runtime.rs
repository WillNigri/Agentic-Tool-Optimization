// Runtime CLI resolution + pricing helpers.
//
// Mirrors the equivalent code in apps/desktop/src-tauri/src/commands.rs
// (pricing_for_model, default_model_for_runtime, estimate_text_tokens).
// Keeping them duplicated for Phase 1 — the right long-term shape is a
// shared `crates/ato-core` lib both desktop and CLI depend on, but
// premature extraction would slow Phase 1.

use anyhow::{anyhow, Result};
use std::path::PathBuf;

/// Find the CLI binary for a runtime on the user's PATH. Mirrors
/// `which_claude` / `which_cli` from the desktop crate.
///
/// `grok-build` is the SuperGrok / X Premium+ subscription CLI (Grok
/// Build). Binary name is `grok` (not `grok-build`); the slug is
/// distinct from the metered `grok` API provider so `ato dispatch grok`
/// keeps meaning "xAI HTTPS API" and `ato dispatch grok-build` means
/// "spawn the subscription CLI" — same vendor-vs-CLI split as
/// anthropic/claude, openai/codex, google/gemini.
pub fn resolve_runtime_cli(runtime: &str) -> Result<PathBuf> {
    if runtime == "grok-build" {
        return resolve_grok_build_cli();
    }
    let cand = match runtime {
        "claude" => "claude",
        "codex" => "codex",
        "gemini" => "gemini",
        "openclaw" => "openclaw",
        "hermes" => "hermes",
        _ => {
            return Err(anyhow!(
                "Unknown runtime '{}'. Supported: claude, codex, gemini, grok-build, openclaw, hermes.",
                runtime
            ))
        }
    };
    which::which(cand).map_err(|_| {
        anyhow!(
            "Runtime CLI for '{}' not found on PATH. Install it first (Claude Code, Codex, Gemini CLI, Grok Build, etc.).",
            runtime
        )
    })
}

/// Resolve the Grok Build CLI binary.
///
/// Order: PATH (`which grok`) → `~/.grok/bin/grok` (official install
/// location) → common Homebrew prefixes. Install:
/// `curl -fsSL https://x.ai/cli/install.sh | bash`
fn resolve_grok_build_cli() -> Result<PathBuf> {
    if let Ok(p) = which::which("grok") {
        return Ok(p);
    }
    let home = crate::db::home_dir();
    let user_bin = home.join(".grok").join("bin").join("grok");
    if user_bin.is_file() {
        return Ok(user_bin);
    }
    for candidate in &["/opt/homebrew/bin/grok", "/usr/local/bin/grok"] {
        let p = PathBuf::from(candidate);
        if p.is_file() {
            return Ok(p);
        }
    }
    Err(anyhow!(
        "Grok Build CLI not found. Install with: curl -fsSL https://x.ai/cli/install.sh | bash\n\
         (requires SuperGrok or X Premium+; then sign in via `grok login`)\n\
         For metered xAI API instead, use: ato dispatch grok \"...\" with a GROK_API_KEY."
    ))
}

// Pricing primitives live in `packages/ato-pricing` (extracted 2026-05-17).
// Full re-export preserves the historical `runtime::pricing_for_model`
// / `runtime::billing_mode` surface for any caller that imports through
// this module — silent breakage on a refactor would be worse than a
// few unused imports.
pub use ato_pricing::{
    all_providers, billing_mode, cheaper_cross_provider, cheaper_same_provider,
    cost_from_tokens, estimate_cost_usd, estimate_text_tokens, models_for_provider,
    pricing_for_model, provider_for_model, BillingMode,
};

/// CLI-runtime default model. Distinct from `pricing_for_model` — the
/// latter is keyed by provider model id (e.g. "claude-sonnet-4-6"); this
/// is keyed by runtime slug (e.g. "claude"). Lives in runtime.rs (not
/// the shared pricing crate) because the CLI runtime list is specific
/// to the dispatch CLI, not a generic pricing concern.
pub fn default_model_for_runtime(runtime: &str) -> Option<&'static str> {
    match runtime {
        "claude" => Some("claude-sonnet-4-6"),
        "codex" => Some("gpt-4.1"),
        "gemini" => Some("gemini-2.0-flash"),
        // Grok Build subscription default — keep in sync with xAI's
        // current SuperGrok coding model when it moves.
        "grok-build" => Some("grok-4.5"),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_model_covers_grok_build() {
        assert_eq!(default_model_for_runtime("grok-build"), Some("grok-4.5"));
    }

    #[test]
    fn resolve_runtime_cli_rejects_unknown() {
        let err = resolve_runtime_cli("not-a-runtime").unwrap_err().to_string();
        assert!(err.contains("Unknown runtime"), "got: {err}");
        assert!(err.contains("grok-build"), "error should list grok-build: {err}");
    }
}
