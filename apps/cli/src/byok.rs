// BYOK env-var passthrough for CLI-runtime dispatches (claude / codex /
// gemini / grok-build).
//
// Why this exists: the api-providers registry (apps/cli/src/api_dispatch.rs)
// already handles BYOK for the providers that go through direct HTTPS
// (minimax, grok, deepseek, qwen, openrouter, google). The CLI runtimes
// (claude --print, codex exec, gemini -p, grok -p) spawn a subprocess that
// does its own auth — historically via the subscription OAuth credentials
// stored in ~/.claude / ~/.codex / ~/.grok / etc. After 2026-06-15, claude
// --print counts against the Agent SDK credit instead of unlimited
// subscription; users who want predictable pay-as-you-go billing need to
// plug in an API key and have ATO pass it to the subprocess.
//
// The mechanism is dead simple: read the stored key from llm_api_keys,
// set the runtime's standard env var on the Command. The CLI subprocess
// reads the env var and authenticates against the API account directly,
// bypassing the subscription. Vendors handle the billing distinction on
// their end — we just have to honour the env-var convention each publishes.
//
// Precedence: an env var already set in ATO's process environment wins
// (so the user can `ANTHROPIC_API_KEY=sk-... ato dispatch claude ...`
// without touching the GUI). Falls back to the llm_api_keys table next.
// If nothing is configured, we don't set the env var — the subprocess
// falls through to its own OAuth credentials (subscription).
//
// Grok Build note: the CLI documents `XAI_API_KEY` as the API-key env
// var. ATO's metered API provider stores keys under provider slug `grok`
// / `GROK_API_KEY`. In api_key mode we inject `XAI_API_KEY` from the
// stored `grok` key so one key entry serves both paths. OAuth session
// tokens in ~/.grok/auth.json still take precedence over the env key
// inside Grok Build itself — if api mode appears to still hit the sub,
// run `grok logout` first.

use anyhow::{anyhow, Context, Result};
use base64::Engine;
use std::path::Path;
use std::process::Command;

/// Map a runtime slug to the env var the runtime's CLI honors plus the
/// `llm_api_keys.provider` value the desktop UI uses to store keys for
/// that vendor. Runtimes not in this map have no BYOK path (e.g. hermes,
/// openclaw — those have their own bespoke auth).
fn runtime_byok_env(runtime_name: &str) -> Option<(&'static str, &'static str)> {
    match runtime_name {
        "claude" => Some(("ANTHROPIC_API_KEY", "anthropic")),
        "codex" => Some(("OPENAI_API_KEY", "openai")),
        "gemini" => Some(("GEMINI_API_KEY", "google")),
        // Grok Build CLI reads XAI_API_KEY; stored keys live under
        // provider slug `grok` (same row as metered `ato dispatch grok`).
        "grok-build" => Some(("XAI_API_KEY", "grok")),
        _ => None,
    }
}

/// True iff this runtime has a BYOK env-var mapping at all. Used by
/// callers that want to record `auth_mode` as `None` for hermes /
/// openclaw rather than misattributing them to "subscription".
/// (claude #2)
pub fn runtime_supports_byok(runtime_name: &str) -> bool {
    runtime_byok_env(runtime_name).is_some()
}

/// Resolve the active key for a provider slug as stored in the desktop's
/// `llm_api_keys` table. Returns the base64-decoded plaintext on success.
/// v2.4.8 audit H1 — uses crate::encryption::decrypt to handle both
/// AES-GCM v1 rows and the legacy plain-base64 format pre-2.4.8.
fn read_active_key(db_path: &Path, provider: &str) -> Result<String> {
    let conn = crate::db::open_readonly(db_path)?;
    let encrypted: String = conn
        .query_row(
            "SELECT encrypted_key FROM llm_api_keys
              WHERE LOWER(provider) = ?1 AND is_active = 1
              ORDER BY updated_at DESC LIMIT 1",
            [provider],
            |r| r.get(0),
        )
        .map_err(|e| anyhow!("no active key for provider '{}': {}", provider, e))?;
    // Same hardened error context as api_dispatch::resolve_api_key — see
    // there for the full story on the 2026-05-14 master-key cliff and
    // why a metadata-only "Save" in the GUI doesn't recover orphaned rows.
    crate::encryption::decrypt(&encrypted).with_context(|| {
        // R1 codex #4 — derive the actual env-var name from the same
        // table api_dispatch uses; the prior `{PROVIDER}_API_KEY`
        // template was wrong for google (real name: GEMINI_API_KEY)
        // and qwen (DASHSCOPE_API_KEY). Keep this in sync with the
        // env_var column in packages/ato-api-providers/src/lib.rs
        // and with has_byok_key_for_provider() above.
        let env_var = match provider {
            "anthropic" => "ANTHROPIC_API_KEY",
            "openai" => "OPENAI_API_KEY",
            "google" => "GEMINI_API_KEY",
            "minimax" => "MINIMAX_API_KEY",
            "grok" => "GROK_API_KEY",
            "deepseek" => "DEEPSEEK_API_KEY",
            "qwen" => "DASHSCOPE_API_KEY",
            "openrouter" => "OPENROUTER_API_KEY",
            "zai" => "ZAI_API_KEY",
            _ => "PROVIDER_API_KEY",
        };
        format!(
            "Failed to decrypt the stored API key for '{0}'. The ciphertext is intact but \
             cannot be authenticated under the current master key — the row is an orphan \
             from before the f740381 cache-revalidation rework (2026-06-10 22:30 UTC).\n\
             \n\
             Three remedies in order of permanence:\n\
             1. Fast bypass: `export {1}=<your-key>` in your shell — the dispatch path \
                checks env vars FIRST and never touches the orphan ciphertext.\n\
             2. Auto-heal where possible: `ato master-key heal-orphans --dry-run` shows \
                which orphans can be recovered (decrypted under the retired keychain key \
                that's still present), then re-run without --dry-run to migrate them.\n\
             3. Manual re-enter: when heal-orphans reports the row is unrecoverable \
                (encrypted under a third key that no longer exists), open ATO → Settings → \
                API Keys, paste the actual key value (not just hit Save — that only bumps \
                updated_at without re-encrypting).",
            provider,
            env_var,
        )
    })
}

/// Per-runtime auth-mode preference, stored in `settings` as
/// `runtime_auth_mode.<runtime>`. "api_key" injects the stored provider
/// key into the runtime subprocess (real API billing); anything else —
/// "subscription" OR an absent row — uses the CLI's subscription and does
/// NOT inject a key. Default-subscription is deliberate: auto-injecting a
/// stored key silently bills API credits (see byok_env_value).
fn read_auth_mode_setting(db_path: &Path, runtime_name: &str) -> Option<String> {
    let conn = crate::db::open_readonly(db_path).ok()?;
    conn.query_row(
        "SELECT value FROM settings WHERE key = ?1",
        [format!("runtime_auth_mode.{}", runtime_name)],
        |r| r.get::<_, String>(0),
    )
    .ok()
}

/// Resolve the BYOK env var + key for a runtime. Returns None when the
/// runtime has no mapping, the user has explicitly chosen subscription
/// mode, the process env var is already set (so we let it inherit
/// naturally), or no stored key is found.
///
/// The CLI caller forwards this to the subprocess AND keeps a copy of
/// `key` so it can redact stderr before persisting — vendor error
/// messages sometimes echo the bad key back, and that can't reach
/// execution_logs.error_message.
pub fn byok_env_value(db_path: &Path, runtime_name: &str) -> Option<(&'static str, String)> {
    let (env_var, provider_slug) = runtime_byok_env(runtime_name)?;
    // DEFAULT = subscription. claude/codex/gemini/grok-build are CLI runtimes
    // with their own subscription auth; a key stored in ATO is for
    // api-provider dispatch (`ato dispatch openai …` / `ato dispatch grok …`),
    // NOT for hijacking the CLI's subscription.
    // The old default ("if a key is stored, inject it") silently billed API
    // credits the moment a user added an Anthropic/OpenAI key — a money
    // footgun (2026-06-18, Will hit it on alo.bot war-rooms). Only inject the
    // stored key when the user EXPLICITLY opts into api_key mode
    // (`ato runtimes auth-mode <runtime> api`). If the user exports the env
    // var themselves, the subprocess inherits it naturally (we return None and
    // don't re-apply), so that escape hatch still works.
    if read_auth_mode_setting(db_path, runtime_name).as_deref() != Some("api_key") {
        return None;
    }
    if std::env::var(env_var)
        .map(|v| !v.trim().is_empty())
        .unwrap_or(false)
    {
        return None;
    }
    let key = read_active_key(db_path, provider_slug).ok()?;
    Some((env_var, key))
}

/// The auth mode a dispatch will ACTUALLY use, for honest labeling:
///   "api_key"      — the stored key will be injected (api_key mode), OR the
///                    env var is already exported (subprocess inherits it →
///                    real API billing even though ATO doesn't inject it).
///   "subscription" — runtime supports BYOK but neither of the above applies.
///   None           — runtime has no BYOK mapping (hermes / openclaw).
/// Mirrors the desktop's effective_auth_mode_from_path so both surfaces label
/// billing identically.
pub fn resolve_auth_mode(db_path: &Path, runtime_name: &str) -> Option<&'static str> {
    let (env_var, _) = runtime_byok_env(runtime_name)?;
    let env_present = std::env::var(env_var)
        .map(|v| !v.trim().is_empty())
        .unwrap_or(false);
    if env_present || byok_env_value(db_path, runtime_name).is_some() {
        Some("api_key")
    } else {
        Some("subscription")
    }
}

/// Canonical billing_surface for a dispatch row, derived from the
/// (runtime, auth_mode) pair. Vocabulary mirrors schema.rs:529 +
/// commands/subagent.rs BILLING_SURFACE_VOCAB — anything else renders
/// as "Other"/excluded in the cost-split UI, which is how the entire
/// 2026-07 bench spend ($14+) vanished from Insights: api dispatches
/// wrote NULL here. None for runtimes with no billing concept
/// (hermes / openclaw / unknown remotes).
pub fn billing_surface_for(
    runtime_name: &str,
    auth_mode: Option<&str>,
) -> Option<&'static str> {
    match (runtime_name, auth_mode) {
        // API-provider slugs (direct HTTP dispatch) — always API billing.
        ("anthropic", _) => Some("anthropic_api"),
        ("openai", _) => Some("openai_api"),
        ("google" | "gemini-api", _) => Some("gemini_api"),
        // CLI runtimes: split by the auth path the dispatch actually took.
        ("claude", Some("api_key")) => Some("anthropic_api"),
        ("claude", Some("subscription")) => Some("claude_code_subscription"),
        ("codex", Some("api_key")) => Some("openai_api"),
        ("codex", Some("subscription")) => Some("codex_cli_subscription"),
        ("gemini", Some("api_key")) => Some("gemini_api"),
        ("gemini", Some("subscription")) => Some("gemini_cli_subscription"),
        ("grok-build", Some("api_key")) => Some("grok_api"),
        ("grok-build", Some("subscription")) => Some("grok_build_subscription"),
        // Metered xAI API provider slug (direct HTTPS).
        ("grok", _) => Some("grok_api"),
        ("ollama", _) => Some("ollama_local"),
        _ => None,
    }
}

/// Convenience: set the env var if BYOK applies. Most callers want
/// `byok_env_value` instead so they can capture the key for redaction.
#[allow(dead_code)] // kept for callers that don't need to redact stderr
pub fn apply_byok_env(cmd: &mut Command, db_path: &Path, runtime_name: &str) {
    if let Some((env_var, key)) = byok_env_value(db_path, runtime_name) {
        cmd.env(env_var, key);
    }
}

/// True iff a BYOK key is configured for an API PROVIDER slug (not the
/// runtime name — that's `has_byok_key` below). Recognized provider slugs:
/// `anthropic`, `openai`, `google`, `minimax`, `grok`, `deepseek`, `qwen`,
/// `openrouter` (must stay in sync with packages/ato-api-providers).
/// Used by the post-retry fallback chain to skip candidates that have no
/// usable auth — otherwise the chain would attempt them and crash on
/// "No active API key for X".
///
/// QA-found 2026-06-13: during the dev-team build, gemini's google 503
/// triggered the chain → anthropic, which had no key, ending the
/// dispatch entirely. The chain should walk past providers with no auth.
/// Row-existence variant: TRUE iff an active key row is STORED for the
/// provider (or its env var is set) — WITHOUT attempting decryption.
///
/// Route's advisory group ranking needs "is a key configured", not "can
/// THIS process decrypt it right now": a dev/CI binary without keychain
/// access (or ATO_MASTER_KEY_B64) fails decryption for every stored key,
/// which silently demoted every non-env provider to unkeyed and made
/// `route explain` pick a stale evidence group whose models happened to
/// ride an env var (2026-07-04 grid-pilot mispick). Dispatch-eligibility
/// checks must keep using has_byok_key_for_provider — there,
/// decryptability IS the question.
pub fn has_stored_key_for_provider(db_path: &Path, provider_slug: &str) -> bool {
    if provider_env_var(provider_slug)
        .map(|v| std::env::var(v).map(|s| !s.trim().is_empty()).unwrap_or(false))
        .unwrap_or(false)
    {
        return true;
    }
    let Ok(conn) = crate::db::open_readonly(db_path) else {
        return false;
    };
    conn.query_row(
        "SELECT 1 FROM llm_api_keys
          WHERE LOWER(provider) = ?1 AND is_active = 1
          LIMIT 1",
        [provider_slug],
        |_| Ok(()),
    )
    .is_ok()
}

/// Env-var name for a provider slug; single source for both key checks.
fn provider_env_var(provider_slug: &str) -> Option<&'static str> {
    Some(match provider_slug {
        "anthropic" => "ANTHROPIC_API_KEY",
        "openai" => "OPENAI_API_KEY",
        "google" => "GEMINI_API_KEY",
        "minimax" => "MINIMAX_API_KEY",
        "grok" => "GROK_API_KEY",
        "deepseek" => "DEEPSEEK_API_KEY",
        "qwen" => "DASHSCOPE_API_KEY",
        "openrouter" => "OPENROUTER_API_KEY",
        "zai" => "ZAI_API_KEY",
        _ => return None,
    })
}

pub fn has_byok_key_for_provider(db_path: &Path, provider_slug: &str) -> bool {
    // Codex 2026-06-13: map must stay in sync with the env_var column
    // of every provider in packages/ato-api-providers/src/lib.rs. If a
    // provider here returns false, the post-retry fallback walk will
    // skip it even when a key IS configured — silent ineligibility bug.
    let Some(env_var) = provider_env_var(provider_slug) else {
        return false;
    };
    if std::env::var(env_var)
        .map(|v| !v.trim().is_empty())
        .unwrap_or(false)
    {
        return true;
    }
    read_active_key(db_path, provider_slug).is_ok()
}

/// True iff a BYOK key is configured for the given runtime (either via
/// env var or stored in llm_api_keys). Used by UI badges and `ato
/// runtimes status` to surface auth mode without exposing the key.
#[allow(dead_code)] // wired in follow-up commit alongside per-runtime badge
pub fn has_byok_key(db_path: &Path, runtime_name: &str) -> bool {
    let Some((env_var, provider_slug)) = runtime_byok_env(runtime_name) else {
        return false;
    };
    if std::env::var(env_var)
        .map(|v| !v.trim().is_empty())
        .unwrap_or(false)
    {
        return true;
    }
    read_active_key(db_path, provider_slug).is_ok()
}

/// Redact any BYOK secret material from a string before it lands in a
/// log / DB row / UI surface. Two sources are checked: the key we just
/// forwarded via `apply_byok_env` (caller passes it in via `applied_key`),
/// and the env var the user may have set in ATO's shell. We redact
/// exact-substring matches only — no regex on prefixes — to keep the
/// blast radius narrow and avoid mangling unrelated bytes that happen
/// to look like a key. (minimax #1, HIGH)
pub fn redact_byok_secrets(text: &str, runtime_name: &str, applied_key: Option<&str>) -> String {
    let mut out = text.to_string();
    if let Some(k) = applied_key {
        if !k.trim().is_empty() {
            out = out.replace(k, "[REDACTED:API_KEY]");
        }
    }
    if let Some((env_var, _)) = runtime_byok_env(runtime_name) {
        if let Ok(v) = std::env::var(env_var) {
            if !v.trim().is_empty() && Some(v.as_str()) != applied_key {
                out = out.replace(&v, "[REDACTED:API_KEY]");
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn runtime_byok_env_known_runtimes() {
        assert_eq!(
            runtime_byok_env("claude"),
            Some(("ANTHROPIC_API_KEY", "anthropic"))
        );
        assert_eq!(
            runtime_byok_env("codex"),
            Some(("OPENAI_API_KEY", "openai"))
        );
        assert_eq!(
            runtime_byok_env("gemini"),
            Some(("GEMINI_API_KEY", "google"))
        );
        assert_eq!(
            runtime_byok_env("grok-build"),
            Some(("XAI_API_KEY", "grok"))
        );
    }

    /// The 2026-07-04 grid-pilot regression: a stored key row whose
    /// ciphertext THIS process cannot decrypt must still count as
    /// "configured" for the advisory check — and must NOT for the
    /// dispatch-eligibility check.
    #[test]
    fn stored_key_row_counts_without_decryptability() {
        let dir = std::env::temp_dir().join(format!("ato-byok-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let db_path = dir.join("test.db");
        {
            let conn = rusqlite::Connection::open(&db_path).unwrap();
            conn.execute_batch(
                "CREATE TABLE llm_api_keys (
                    id TEXT PRIMARY KEY,
                    provider TEXT NOT NULL,
                    encrypted_key TEXT NOT NULL,
                    is_active INTEGER NOT NULL DEFAULT 1,
                    updated_at TEXT NOT NULL DEFAULT ''
                );
                INSERT INTO llm_api_keys (id, provider, encrypted_key, is_active)
                VALUES ('k1', 'deepseek', 'v1:not-decryptable-by-this-process', 1);",
            )
            .unwrap();
        }
        // Positive: the stored row alone counts (a DEEPSEEK_API_KEY env
        // var would only make this MORE true — no env mutation here;
        // remove_var in parallel test threads is a flake factory).
        assert!(has_stored_key_for_provider(&db_path, "deepseek"));
        // Negatives use an unknown slug: no env mapping, no row —
        // deterministic regardless of the developer's shell env.
        assert!(!has_stored_key_for_provider(&db_path, "not-a-provider"));
        // The dispatch-eligibility check must REMAIN strict for an
        // undecryptable row (codex R1 pinned both sides). Only
        // assertable when the env-var bypass isn't active on this
        // machine — skip silently rather than flake.
        if std::env::var("DEEPSEEK_API_KEY").is_err() {
            assert!(!has_byok_key_for_provider(&db_path, "deepseek"));
        }
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn runtime_byok_env_unknown_returns_none() {
        assert_eq!(runtime_byok_env("hermes"), None);
        assert_eq!(runtime_byok_env("openclaw"), None);
        assert_eq!(runtime_byok_env(""), None);
    }

    #[test]
    fn redact_strips_applied_key() {
        let text = "auth failed: invalid key sk-ant-abc123 try again";
        let redacted = redact_byok_secrets(text, "claude", Some("sk-ant-abc123"));
        assert!(!redacted.contains("sk-ant-abc123"));
        assert!(redacted.contains("[REDACTED:API_KEY]"));
    }

    #[test]
    fn redact_handles_empty_applied_key() {
        // Empty key shouldn't cause `String::replace("", ...)` chaos
        // (which would expand to insert between every char).
        let text = "no key here";
        let redacted = redact_byok_secrets(text, "claude", Some(""));
        assert_eq!(redacted, text);
    }

    #[test]
    fn redact_no_op_for_unknown_runtime() {
        let text = "boring text";
        let redacted = redact_byok_secrets(text, "hermes", None);
        assert_eq!(redacted, text);
    }

    #[test]
    fn runtime_supports_byok_truth_table() {
        // Lock in the None-for-non-BYOK contract that the
        // credit-burn meter depends on. Changing this means changing
        // historical attribution and would need a data migration.
        assert!(runtime_supports_byok("claude"));
        assert!(runtime_supports_byok("codex"));
        assert!(runtime_supports_byok("gemini"));
        assert!(runtime_supports_byok("grok-build"));
        assert!(!runtime_supports_byok("hermes"));
        assert!(!runtime_supports_byok("openclaw"));
        assert!(!runtime_supports_byok(""));
        assert!(!runtime_supports_byok("CLAUDE")); // case-sensitive
    }

    #[test]
    fn billing_surface_grok_build_split() {
        assert_eq!(
            billing_surface_for("grok-build", Some("subscription")),
            Some("grok_build_subscription")
        );
        assert_eq!(
            billing_surface_for("grok-build", Some("api_key")),
            Some("grok_api")
        );
        assert_eq!(billing_surface_for("grok", Some("api_key")), Some("grok_api"));
    }
}
