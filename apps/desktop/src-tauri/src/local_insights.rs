// v2.3.2 Phase 2 — Local-mode regressions + cost recommendations.
//
// Ports the cloud `/agent-traces/regressions` and
// `/agent-traces/cost-recommendations` endpoints to run over the local
// SQLite (`execution_logs` + `agent_config_changes`). Same algorithm,
// no sign-in required. The cloud endpoints stay as the source of truth
// for cross-device aggregation; this module is the offline-first
// surface.
//
// Two algorithm notes vs the cloud SQL:
//   1. SQLite has no percentile_cont. We pull the duration_ms values
//      for each window in Rust and compute p95 manually (sort + index).
//   2. Local has no agent_evaluations table (evaluators are cloud-tier).
//      We return eval_score / eval_delta_pp as None for every local
//      row. The dashboard renders "—" for those cases already.

use chrono::{Duration as ChronoDuration, Utc};
use rusqlite::Connection;
use serde::Serialize;

// The rest of the desktop crate uses Result<T, String> as the error
// shape (Tauri command convention). We follow the same here so the
// Tauri wrappers in commands.rs don't have to convert at the boundary.
type Result<T> = std::result::Result<T, String>;

fn to_string_err<E: std::fmt::Display>(e: E) -> String {
    e.to_string()
}

// ─── Regressions ─────────────────────────────────────────────────────

#[derive(Debug, Clone, Serialize)]
pub struct LocalRegressionRow {
    pub change_id: String,
    pub agent_slug: String,
    pub field: String,
    pub old_value: Option<String>,
    pub new_value: Option<String>,
    pub changed_at: String,

    pub before_runs: i64,
    pub before_ok_rate: f64,
    pub before_p95_ms: i64,
    pub before_cost_per_run: f64,
    pub before_eval_score: Option<f64>, // always None locally
    pub before_eval_count: i64,         // always 0 locally

    pub after_runs: i64,
    pub after_ok_rate: f64,
    pub after_p95_ms: i64,
    pub after_cost_per_run: f64,
    pub after_eval_score: Option<f64>,
    pub after_eval_count: i64,

    pub failing_trace_ids: Vec<String>,

    pub ok_delta_pp: f64,
    pub p95_delta_pct: f64,
    pub cost_delta_pct: f64,
    pub eval_delta_pp: Option<f64>,

    pub severity: String, // "regression" | "improvement" | "neutral"
}

#[derive(Debug, Clone, Serialize)]
pub struct LocalRegressionsResult {
    pub regressions: Vec<LocalRegressionRow>,
    pub window_hours: i64,
    pub min_samples: i64,
    pub days: i64,
    pub source: String, // "local" — distinguishes from cloud response
}

#[derive(Debug, Clone)]
struct ConfigChangeRow {
    id: String,
    agent_slug: String,
    field: String,
    old_value: Option<String>,
    new_value: Option<String>,
    changed_at: String,
}

pub fn compute_regressions_local(
    conn: &Connection,
    days: i64,
    window_hours: i64,
    min_samples: i64,
) -> Result<LocalRegressionsResult> {
    let days = days.clamp(1, 365);
    let window_hours = window_hours.clamp(1, 720);
    let min_samples = min_samples.max(5);

    let cutoff = (Utc::now() - ChronoDuration::days(days)).to_rfc3339();

    let mut stmt = conn
        .prepare(
            "SELECT id, agent_slug, field, old_value, new_value, changed_at
               FROM agent_config_changes
              WHERE field IN ('model', 'role_models', 'system_prompt', 'runtime')
                AND changed_at > ?1
              ORDER BY changed_at DESC",
        )
        .map_err(to_string_err)?;

    let candidate_iter = stmt
        .query_map([&cutoff], |r| {
            Ok(ConfigChangeRow {
                id: r.get(0)?,
                agent_slug: r.get(1)?,
                field: r.get(2)?,
                old_value: r.get(3)?,
                new_value: r.get(4)?,
                changed_at: r.get(5)?,
            })
        })
        .map_err(to_string_err)?;

    let candidates: Vec<ConfigChangeRow> = candidate_iter
        .collect::<std::result::Result<Vec<_>, rusqlite::Error>>()
        .map_err(to_string_err)?;

    let mut rows: Vec<LocalRegressionRow> = Vec::new();

    for cc in candidates {
        let changed_at = match chrono::DateTime::parse_from_rfc3339(&cc.changed_at) {
            Ok(t) => t.with_timezone(&Utc),
            Err(_) => continue,
        };
        let window = ChronoDuration::hours(window_hours);
        let before_start = (changed_at - window).to_rfc3339();
        let before_end = changed_at.to_rfc3339();
        let after_start = changed_at.to_rfc3339();
        let after_end = (changed_at + window).to_rfc3339();

        let before = window_stats(conn, &cc.agent_slug, &before_start, &before_end, false)?;
        let after = window_stats(conn, &cc.agent_slug, &after_start, &after_end, true)?;

        if before.runs < min_samples || after.runs < min_samples {
            continue;
        }

        let ok_delta_pp = (after.ok_rate - before.ok_rate) * 100.0;
        let p95_delta_pct = if before.p95_ms > 0 {
            (after.p95_ms - before.p95_ms) as f64 / before.p95_ms as f64 * 100.0
        } else {
            0.0
        };
        let cost_delta_pct = if before.cost_per_run > 0.0 {
            (after.cost_per_run - before.cost_per_run) / before.cost_per_run * 100.0
        } else {
            0.0
        };
        let eval_delta_pp: Option<f64> = None;

        let severity = if ok_delta_pp <= -10.0 || p95_delta_pct >= 50.0 || cost_delta_pct >= 25.0 {
            "regression"
        } else if ok_delta_pp >= 10.0 || p95_delta_pct <= -25.0 || cost_delta_pct <= -25.0 {
            "improvement"
        } else {
            "neutral"
        }
        .to_string();

        rows.push(LocalRegressionRow {
            change_id: cc.id,
            agent_slug: cc.agent_slug,
            field: cc.field,
            old_value: cc.old_value,
            new_value: cc.new_value,
            changed_at: cc.changed_at,
            before_runs: before.runs,
            before_ok_rate: before.ok_rate,
            before_p95_ms: before.p95_ms,
            before_cost_per_run: before.cost_per_run,
            before_eval_score: None,
            before_eval_count: 0,
            after_runs: after.runs,
            after_ok_rate: after.ok_rate,
            after_p95_ms: after.p95_ms,
            after_cost_per_run: after.cost_per_run,
            after_eval_score: None,
            after_eval_count: 0,
            failing_trace_ids: after.failing_trace_ids,
            ok_delta_pp,
            p95_delta_pct,
            cost_delta_pct,
            eval_delta_pp,
            severity,
        });
    }

    Ok(LocalRegressionsResult {
        regressions: rows,
        window_hours,
        min_samples,
        days,
        source: "local".to_string(),
    })
}

struct WindowStats {
    runs: i64,
    ok_rate: f64,
    p95_ms: i64,
    cost_per_run: f64,
    failing_trace_ids: Vec<String>,
}

fn window_stats(
    conn: &Connection,
    agent_slug: &str,
    start: &str,
    end: &str,
    collect_failing: bool,
) -> Result<WindowStats> {
    let mut stmt = conn
        .prepare(
            // 2026-05-19 war-room synthesis: filter dispatch_kind='active'.
            // Passive-observation rows from Claude Code CLI won't carry
            // an ATO agent_slug in practice, but the safety shouldn't be
            // load-bearing on that coincidence.
            "SELECT duration_ms, status, COALESCE(cost_usd_estimated, 0)
               FROM execution_logs
              WHERE agent_slug = ?1
                AND created_at >= ?2
                AND created_at <  ?3
                AND dispatch_kind = 'active'",
        )
        .map_err(to_string_err)?;
    let rows: Vec<(Option<i64>, String, f64)> = stmt
        .query_map([agent_slug, start, end], |r| {
            Ok((
                r.get::<_, Option<i64>>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, f64>(2)?,
            ))
        })
        .map_err(to_string_err)?
        .collect::<std::result::Result<Vec<_>, rusqlite::Error>>()
        .map_err(to_string_err)?;

    let runs = rows.len() as i64;
    if runs == 0 {
        return Ok(WindowStats {
            runs: 0,
            ok_rate: 0.0,
            p95_ms: 0,
            cost_per_run: 0.0,
            failing_trace_ids: vec![],
        });
    }

    let oks = rows.iter().filter(|(_, s, _)| s == "success").count() as f64;
    let ok_rate = oks / (runs as f64);

    let mut durations: Vec<i64> = rows.iter().filter_map(|(d, _, _)| *d).collect();
    durations.sort_unstable();
    let p95_ms = if durations.is_empty() {
        0
    } else {
        // Nearest-rank percentile (close enough for human-readable diff).
        let idx = ((durations.len() as f64 * 0.95).ceil() as usize).saturating_sub(1);
        *durations.get(idx).unwrap_or(&0)
    };

    let total_cost: f64 = rows.iter().map(|(_, _, c)| *c).sum();
    let cost_per_run = total_cost / (runs as f64);

    let failing_trace_ids = if collect_failing {
        // Bind the statement + the iterator separately so both live
        // long enough for the collect to drain rows. Chaining
        // .query_map().collect() directly off the prepare result
        // dropped the Statement too early.
        let mut s = conn
            .prepare(
                "SELECT COALESCE(cloud_trace_id, id)
                   FROM execution_logs
                  WHERE agent_slug = ?1
                    AND status != 'success'
                    AND created_at >= ?2
                    AND created_at <  ?3
                    AND dispatch_kind = 'active'
                  ORDER BY created_at DESC
                  LIMIT 10",
            )
            .map_err(to_string_err)?;
        let iter = s
            .query_map([agent_slug, start, end], |r| r.get::<_, String>(0))
            .map_err(to_string_err)?;
        let v: Vec<String> = iter
            .collect::<std::result::Result<Vec<_>, rusqlite::Error>>()
            .map_err(to_string_err)?;
        v
    } else {
        vec![]
    };

    Ok(WindowStats {
        runs,
        ok_rate,
        p95_ms,
        cost_per_run,
        failing_trace_ids,
    })
}

// ─── Cost recommendations ─────────────────────────────────────────────

#[derive(Debug, Clone, Serialize)]
pub struct LocalCostRecRow {
    pub agent_slug: String,
    pub current_runtime: String,
    pub current_runs: i64,
    pub current_cost_per_run: f64,
    pub current_ok_rate: f64,
    pub current_eval_score: Option<f64>,
    pub suggested_runtime: String,
    pub suggested_runs: i64,
    pub suggested_cost_per_run: f64,
    pub suggested_ok_rate: f64,
    pub suggested_eval_score: Option<f64>,
    pub savings_per_run_usd: f64,
    pub savings_window_usd: f64,
    pub savings_pct: f64,
    pub projected_monthly_usd: f64,
}

#[derive(Debug, Clone, Serialize)]
pub struct LocalCostRecsResult {
    pub recommendations: Vec<LocalCostRecRow>,
    pub days: i64,
    pub min_runs: i64,
    pub source: String, // "local"
}

#[derive(Clone)]
struct Combo {
    agent_slug: String,
    runtime: String,
    runs: i64,
    cost_per_run: f64,
    ok_rate: f64,
}

pub fn compute_cost_recommendations_local(
    conn: &Connection,
    days: i64,
    min_runs: i64,
) -> Result<LocalCostRecsResult> {
    let days = days.clamp(1, 365);
    let min_runs = min_runs.max(5);

    let cutoff = (Utc::now() - ChronoDuration::days(days)).to_rfc3339();

    let mut stmt = conn
        .prepare(
            // 2026-05-19 war-room synthesis: filter dispatch_kind='active'
            // so cost recommendations don't fold in passive-observation
            // rows (which carry zero ATO-attributable cost anyway).
            "SELECT agent_slug, runtime,
                    COUNT(*) AS runs,
                    AVG(cost_usd_estimated) AS cost_per_run,
                    AVG(CASE WHEN status = 'success' THEN 1.0 ELSE 0.0 END) AS ok_rate
               FROM execution_logs
              WHERE agent_slug IS NOT NULL
                AND created_at > ?1
                AND cost_usd_estimated IS NOT NULL
                AND dispatch_kind = 'active'
              GROUP BY agent_slug, runtime
             HAVING COUNT(*) >= ?2",
        )
        .map_err(to_string_err)?;
    let combos: Vec<Combo> = stmt
        .query_map(rusqlite::params![&cutoff, min_runs], |r| {
            Ok(Combo {
                agent_slug: r.get(0)?,
                runtime: r.get(1)?,
                runs: r.get(2)?,
                cost_per_run: r.get(3)?,
                ok_rate: r.get(4)?,
            })
        })
        .map_err(to_string_err)?
        .collect::<std::result::Result<Vec<_>, rusqlite::Error>>()
        .map_err(to_string_err)?;

    let mut by_slug: std::collections::HashMap<String, Vec<Combo>> =
        std::collections::HashMap::new();
    for c in combos {
        by_slug.entry(c.agent_slug.clone()).or_default().push(c);
    }

    let mut recommendations: Vec<LocalCostRecRow> = Vec::new();
    for combos in by_slug.values() {
        for baseline in combos {
            if baseline.cost_per_run <= 0.0 {
                continue;
            }
            for alt in combos {
                if alt.runtime == baseline.runtime {
                    continue;
                }
                let cheaper_enough = alt.cost_per_run < baseline.cost_per_run * 0.7;
                let quality_close = alt.ok_rate >= baseline.ok_rate - 0.10;
                if !cheaper_enough || !quality_close {
                    continue;
                }
                let savings_per_run = baseline.cost_per_run - alt.cost_per_run;
                let savings_window = savings_per_run * (baseline.runs as f64);
                let savings_pct = (savings_per_run / baseline.cost_per_run) * 100.0;
                let projected_monthly = (savings_window / (days as f64)) * 30.0;
                recommendations.push(LocalCostRecRow {
                    agent_slug: baseline.agent_slug.clone(),
                    current_runtime: baseline.runtime.clone(),
                    current_runs: baseline.runs,
                    current_cost_per_run: baseline.cost_per_run,
                    current_ok_rate: baseline.ok_rate,
                    current_eval_score: None,
                    suggested_runtime: alt.runtime.clone(),
                    suggested_runs: alt.runs,
                    suggested_cost_per_run: alt.cost_per_run,
                    suggested_ok_rate: alt.ok_rate,
                    suggested_eval_score: None,
                    savings_per_run_usd: savings_per_run,
                    savings_window_usd: savings_window,
                    savings_pct,
                    projected_monthly_usd: projected_monthly,
                });
            }
        }
    }

    recommendations.sort_by(|a, b| {
        b.projected_monthly_usd
            .partial_cmp(&a.projected_monthly_usd)
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    recommendations.truncate(25);

    Ok(LocalCostRecsResult {
        recommendations,
        days,
        min_runs,
        source: "local".to_string(),
    })
}

// ─── v2.6 PR-A — billing-surface summary ─────────────────────────────
//
// Powers the "Last 7 days at a glance" header card and the
// by-billing-surface group-by toggle in CostBenchmarksPanel. The
// persisted `billing_surface` column is authoritative when present,
// but active rows from older desktop builds can have it NULL (or
// the literal "unknown") while still carrying `auth_mode`. In those
// cases we fall back to the same `(runtime, auth_mode)` mapping the
// active-dispatch writer uses, so API spend doesn't disappear just
// because the row predates the stamp fix. Two numbers the user
// actually cares about:
//   - subscription hours: how long the user has *been on* CLIs that
//     bill by month, not by token. Drawn from `duration_ms` on rows
//     where billing_surface is *_subscription.
//   - API spend: sum of `cost_usd_estimated` on rows that landed on
//     a per-token billing surface.
// Plus a per-surface breakdown so the toggle can render rows.
//
// Honesty stance: we report "—" for surfaces that don't surface
// per-call cost (subscriptions), and we always render the blind-spot
// caveat in the UI for the surfaces we *can't* observe at all (phone
// apps, claude.ai web on consumer plans).

#[derive(Debug, Clone, Serialize)]
pub struct BillingSurfaceRow {
    pub billing_surface: String,
    pub dispatch_kind: String,
    pub runs: i64,
    pub tokens_in: i64,
    pub tokens_out: i64,
    /// USD spend on this surface. Always 0 for subscription rows
    /// (we don't fake an API-equivalent here — that lives elsewhere).
    pub cost_usd: f64,
    /// Total wall-clock duration on this surface in seconds. Useful
    /// for subscriptions where call-count + duration matter and
    /// dollars don't.
    pub duration_seconds: i64,
}

#[derive(Debug, Clone, Serialize)]
pub struct BillingSurfaceSummary {
    pub days: i64,
    pub rows: Vec<BillingSurfaceRow>,
    /// Sum of `duration_seconds` over subscription rows, exposed as
    /// hours for the glance card's "Subscription hours" stat.
    pub subscription_hours: f64,
    /// Sum of `cost_usd` over API rows, dollars.
    pub api_spend_usd: f64,
    /// Total observed runs (passive + active) in the window. Used
    /// for the third glance stat.
    pub total_runs: i64,
    /// "local" — same convention as the other local_insights results.
    pub source: String,
}

pub fn compute_billing_surface_summary(
    conn: &Connection,
    days: i64,
) -> Result<BillingSurfaceSummary> {
    let days = days.clamp(1, 365);
    let since = Utc::now() - ChronoDuration::days(days);
    let since_str = since.to_rfc3339();

    let mut stmt = conn
        .prepare(
            "SELECT \
                CASE \
                    WHEN billing_surface IS NOT NULL AND billing_surface != 'unknown' THEN billing_surface \
                    WHEN auth_mode = 'api_key' AND runtime IN ('claude', 'anthropic') THEN 'anthropic_api' \
                    WHEN auth_mode = 'api_key' AND runtime IN ('codex', 'openai') THEN 'openai_api' \
                    WHEN auth_mode = 'api_key' AND runtime IN ('gemini', 'google', 'gemini-api') THEN 'gemini_api' \
                    WHEN auth_mode = 'subscription' AND runtime = 'claude' THEN 'claude_code_subscription' \
                    WHEN auth_mode = 'subscription' AND runtime = 'codex' THEN 'codex_cli_subscription' \
                    WHEN auth_mode = 'subscription' AND runtime = 'gemini' THEN 'gemini_cli_subscription' \
                    WHEN runtime = 'ollama' THEN 'ollama_local' \
                    ELSE 'unknown' \
                END                                  AS surface, \
                COALESCE(dispatch_kind, 'active')    AS kind, \
                COUNT(*)                             AS runs, \
                COALESCE(SUM(tokens_in), 0)          AS t_in, \
                COALESCE(SUM(tokens_out), 0)         AS t_out, \
                COALESCE(SUM(cost_usd_estimated), 0) AS cost, \
                COALESCE(SUM(duration_ms), 0)        AS dur \
              FROM execution_logs \
              WHERE created_at >= ?1 \
              GROUP BY surface, kind",
        )
        .map_err(to_string_err)?;

    let mut rows: Vec<BillingSurfaceRow> = Vec::new();
    let mut iter = stmt
        .query_map([&since_str], |r| {
            Ok(BillingSurfaceRow {
                billing_surface: r.get::<_, String>(0)?,
                dispatch_kind: r.get::<_, String>(1)?,
                runs: r.get::<_, i64>(2)?,
                tokens_in: r.get::<_, i64>(3)?,
                tokens_out: r.get::<_, i64>(4)?,
                cost_usd: r.get::<_, f64>(5)?,
                duration_seconds: r.get::<_, i64>(6)? / 1000,
            })
        })
        .map_err(to_string_err)?;
    while let Some(row) = iter.next() {
        if let Ok(r) = row {
            rows.push(r);
        }
    }

    // Subscription bucket = anything ending in _subscription OR
    // ollama_local (free local inference is conceptually a flat-rate
    // surface — no per-call $). API bucket = everything else with a
    // surface value, excluding "unknown".
    let mut subscription_seconds: i64 = 0;
    let mut api_spend: f64 = 0.0;
    let mut total_runs: i64 = 0;
    for row in &rows {
        total_runs += row.runs;
        let is_subscription =
            row.billing_surface.ends_with("_subscription") || row.billing_surface == "ollama_local";
        if is_subscription {
            subscription_seconds += row.duration_seconds;
        } else if row.billing_surface != "unknown" {
            api_spend += row.cost_usd;
        }
    }

    // Stable ordering for UI: subscriptions first (the dominant slice
    // for most users), then API surfaces, then unknown last.
    rows.sort_by(|a, b| {
        let bucket = |s: &str| -> u8 {
            if s.ends_with("_subscription") || s == "ollama_local" {
                0
            } else if s == "unknown" {
                2
            } else {
                1
            }
        };
        bucket(&a.billing_surface)
            .cmp(&bucket(&b.billing_surface))
            .then(b.runs.cmp(&a.runs))
    });

    Ok(BillingSurfaceSummary {
        days,
        rows,
        subscription_hours: subscription_seconds as f64 / 3600.0,
        api_spend_usd: api_spend,
        total_runs,
        source: "local".to_string(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn init_in_memory() -> Connection {
        let conn = Connection::open_in_memory().expect("open in-memory db");
        crate::schema::init_database(&conn);
        conn
    }

    #[test]
    fn billing_surface_summary_falls_back_from_unknown_and_null() {
        let conn = init_in_memory();
        let now = Utc::now().to_rfc3339();

        conn.execute(
            "INSERT INTO execution_logs (
                id, runtime, status, created_at, auth_mode, billing_surface, cost_usd_estimated, duration_ms
             ) VALUES (
                'api-null', 'claude', 'success', ?1, 'api_key', NULL, 1.25, 1000
             )",
            rusqlite::params![&now],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO execution_logs (
                id, runtime, status, created_at, auth_mode, billing_surface, cost_usd_estimated, duration_ms
             ) VALUES (
                'sub-unknown', 'codex', 'success', ?1, 'subscription', 'unknown', 0.00, 7200000
             )",
            rusqlite::params![&now],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO execution_logs (
                id, runtime, status, created_at, auth_mode, billing_surface, cost_usd_estimated, duration_ms
             ) VALUES (
                'truly-unknown', 'openclaw', 'success', ?1, NULL, NULL, 9.99, 5000
             )",
            rusqlite::params![&now],
        )
        .unwrap();

        let summary = compute_billing_surface_summary(&conn, 7).expect("billing summary");

        assert!((summary.api_spend_usd - 1.25).abs() < 0.000_001);
        assert!((summary.subscription_hours - 2.0).abs() < 0.000_001);
        assert_eq!(summary.total_runs, 3);

        assert!(summary.rows.iter().any(|row| {
            row.billing_surface == "anthropic_api"
                && row.runs == 1
                && (row.cost_usd - 1.25).abs() < 0.000_001
        }));
        assert!(summary
            .rows
            .iter()
            .any(|row| { row.billing_surface == "codex_cli_subscription" && row.runs == 1 }));
        assert!(summary
            .rows
            .iter()
            .any(|row| { row.billing_surface == "unknown" && row.runs == 1 }));
    }
}
