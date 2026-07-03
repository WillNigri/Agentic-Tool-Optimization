// commands/usage_billing.rs — local usage summaries, burn-rate, and
// cost recommendations sourced from SQLite `execution_logs`.
//
// PR 3 of the commands.rs split (see COMMANDS_SPLIT_PLAN.md).
//
// Scope:
//   - `get_local_usage`                    — today / this-week /
//                                           this-month token+cost rollups
//   - `get_daily_usage`                    — UTC daily token timeline
//   - `get_burn_rate`                      — trailing-24h tokens/hour +
//                                           cost/hour
//   - `compute_cost_recommendations_local` — real recs from local_insights
//
// These commands back the desktop UsageAnalytics surface. They read the
// same local execution ledger the rest of Insights uses rather than
// returning placeholder zeros.

use chrono::{DateTime, Datelike, Duration as ChronoDuration, TimeZone, Utc};
use rusqlite::Connection;
use std::collections::HashMap;

use crate::{BurnRate, DailyUsage, UsagePeriod, UsageSummary};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct UsageWindow {
    start: DateTime<Utc>,
    end: DateTime<Utc>,
}

#[derive(Debug, Clone, Copy, PartialEq)]
struct UsageAggregate {
    input_tokens: u64,
    output_tokens: u64,
    cost_cents: u64,
}

fn start_of_utc_day(now: DateTime<Utc>) -> DateTime<Utc> {
    Utc.with_ymd_and_hms(now.year(), now.month(), now.day(), 0, 0, 0)
        .single()
        .expect("valid UTC date")
}

fn usage_windows(now: DateTime<Utc>) -> (UsageWindow, UsageWindow, UsageWindow) {
    let today_start = start_of_utc_day(now);
    let week_start =
        today_start - ChronoDuration::days(now.weekday().num_days_from_monday() as i64);
    let month_start = Utc
        .with_ymd_and_hms(now.year(), now.month(), 1, 0, 0, 0)
        .single()
        .expect("valid UTC month start");

    (
        UsageWindow {
            start: today_start,
            end: now,
        },
        UsageWindow {
            start: week_start,
            end: now,
        },
        UsageWindow {
            start: month_start,
            end: now,
        },
    )
}

fn sum_window(conn: &Connection, window: UsageWindow) -> Result<UsageAggregate, String> {
    conn.query_row(
        "SELECT
            COALESCE(SUM(tokens_in), 0)          AS input_tokens,
            COALESCE(SUM(tokens_out), 0)         AS output_tokens,
            COALESCE(SUM(cost_usd_estimated), 0) AS cost_usd
         FROM execution_logs
         WHERE datetime(created_at) >= datetime(?1)
           AND datetime(created_at) <  datetime(?2)",
        rusqlite::params![window.start.to_rfc3339(), window.end.to_rfc3339()],
        |row| {
            let input_tokens = row.get::<_, i64>(0)?;
            let output_tokens = row.get::<_, i64>(1)?;
            let cost_usd = row.get::<_, f64>(2)?;
            Ok(UsageAggregate {
                input_tokens: input_tokens.max(0) as u64,
                output_tokens: output_tokens.max(0) as u64,
                cost_cents: (cost_usd.max(0.0) * 100.0).round() as u64,
            })
        },
    )
    .map_err(|e| e.to_string())
}

fn usage_summary_from_conn_at(
    conn: &Connection,
    now: DateTime<Utc>,
) -> Result<UsageSummary, String> {
    let (today, week, month) = usage_windows(now);
    let today = sum_window(conn, today)?;
    let week = sum_window(conn, week)?;
    let month = sum_window(conn, month)?;

    Ok(UsageSummary {
        today: UsagePeriod {
            input_tokens: today.input_tokens,
            output_tokens: today.output_tokens,
            cost_cents: today.cost_cents,
        },
        week: UsagePeriod {
            input_tokens: week.input_tokens,
            output_tokens: week.output_tokens,
            cost_cents: week.cost_cents,
        },
        month: UsagePeriod {
            input_tokens: month.input_tokens,
            output_tokens: month.output_tokens,
            cost_cents: month.cost_cents,
        },
    })
}

fn daily_usage_from_conn_at(
    conn: &Connection,
    days: u32,
    now: DateTime<Utc>,
) -> Result<Vec<DailyUsage>, String> {
    let days = days.clamp(1, 365) as i64;
    let end_day = start_of_utc_day(now) + ChronoDuration::days(1);
    let start_day = end_day - ChronoDuration::days(days);

    let mut stmt = conn
        .prepare(
            "SELECT
                date(datetime(created_at)) AS day,
                COALESCE(SUM(tokens_in), 0)  AS input_tokens,
                COALESCE(SUM(tokens_out), 0) AS output_tokens
             FROM execution_logs
             WHERE datetime(created_at) >= datetime(?1)
               AND datetime(created_at) <  datetime(?2)
             GROUP BY day",
        )
        .map_err(|e| e.to_string())?;

    let rows = stmt
        .query_map(
            rusqlite::params![start_day.to_rfc3339(), end_day.to_rfc3339()],
            |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, i64>(1)?,
                    row.get::<_, i64>(2)?,
                ))
            },
        )
        .map_err(|e| e.to_string())?;

    let mut by_day: HashMap<String, (u64, u64)> = HashMap::new();
    for row in rows {
        let (day, input_tokens, output_tokens) = row.map_err(|e| e.to_string())?;
        by_day.insert(
            day,
            (input_tokens.max(0) as u64, output_tokens.max(0) as u64),
        );
    }

    let mut out = Vec::with_capacity(days as usize);
    for offset in 0..days {
        let day = start_day + ChronoDuration::days(offset);
        let day_key = day.format("%Y-%m-%d").to_string();
        let (input_tokens, output_tokens) = by_day.get(&day_key).copied().unwrap_or((0, 0));
        out.push(DailyUsage {
            date: day_key,
            input_tokens,
            output_tokens,
        });
    }

    Ok(out)
}

fn burn_rate_from_conn_at(conn: &Connection, now: DateTime<Utc>) -> Result<BurnRate, String> {
    let start = now - ChronoDuration::hours(24);
    let (tokens_in, tokens_out, cost_usd): (i64, i64, f64) = conn
        .query_row(
            "SELECT
                COALESCE(SUM(tokens_in), 0),
                COALESCE(SUM(tokens_out), 0),
                COALESCE(SUM(cost_usd_estimated), 0)
             FROM execution_logs
             WHERE datetime(created_at) >= datetime(?1)
               AND datetime(created_at) <  datetime(?2)",
            rusqlite::params![start.to_rfc3339(), now.to_rfc3339()],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .map_err(|e| e.to_string())?;

    let total_tokens = (tokens_in.max(0) + tokens_out.max(0)) as f64;
    Ok(BurnRate {
        tokens_per_hour: (total_tokens / 24.0).round() as u64,
        cost_per_hour: cost_usd.max(0.0) / 24.0,
        estimated_hours_to_limit: None,
        limit: Some(200000),
    })
}

#[tauri::command]
pub fn get_local_usage() -> Result<UsageSummary, String> {
    let db_path = crate::get_db_path();
    let conn = Connection::open(&db_path).map_err(|e| e.to_string())?;
    usage_summary_from_conn_at(&conn, Utc::now())
}

#[tauri::command]
pub fn get_daily_usage(days: u32) -> Result<Vec<DailyUsage>, String> {
    let db_path = crate::get_db_path();
    let conn = Connection::open(&db_path).map_err(|e| e.to_string())?;
    daily_usage_from_conn_at(&conn, days, Utc::now())
}

#[tauri::command]
pub fn get_burn_rate() -> Result<BurnRate, String> {
    let db_path = crate::get_db_path();
    let conn = Connection::open(&db_path).map_err(|e| e.to_string())?;
    burn_rate_from_conn_at(&conn, Utc::now())
}

#[tauri::command]
pub fn compute_cost_recommendations_local(
    days: Option<i64>,
    min_runs: Option<i64>,
) -> Result<crate::local_insights::LocalCostRecsResult, String> {
    let db_path = crate::get_db_path();
    let conn = rusqlite::Connection::open(&db_path).map_err(|e| e.to_string())?;
    crate::local_insights::compute_cost_recommendations_local(
        &conn,
        days.unwrap_or(30),
        min_runs.unwrap_or(10),
    )
    .map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn init_in_memory() -> Connection {
        let conn = Connection::open_in_memory().expect("open in-memory db");
        crate::schema::init_database(&conn);
        conn
    }

    fn insert_execution_log(
        conn: &Connection,
        id: &str,
        created_at: &str,
        tokens_in: i64,
        tokens_out: i64,
        cost_usd_estimated: Option<f64>,
    ) {
        conn.execute(
            "INSERT INTO execution_logs (
                id, runtime, status, created_at, tokens_in, tokens_out, cost_usd_estimated
             ) VALUES (
                ?1, 'codex', 'success', ?2, ?3, ?4, ?5
             )",
            rusqlite::params![id, created_at, tokens_in, tokens_out, cost_usd_estimated],
        )
        .expect("insert execution_log");
    }

    #[test]
    fn usage_summary_uses_utc_today_week_and_month_windows() {
        let conn = init_in_memory();
        let now = Utc.with_ymd_and_hms(2026, 7, 3, 12, 0, 0).single().unwrap();

        insert_execution_log(
            &conn,
            "today-1",
            "2026-07-03T01:00:00Z",
            100,
            40,
            Some(0.111),
        );
        insert_execution_log(&conn, "today-2", "2026-07-03T08:00:00Z", 60, 20, None);
        insert_execution_log(&conn, "week-1", "2026-06-30T12:00:00Z", 80, 10, Some(0.225));
        insert_execution_log(&conn, "month-1", "2026-07-01T05:00:00Z", 50, 5, Some(0.10));
        insert_execution_log(
            &conn,
            "prior-month",
            "2026-06-28T10:00:00Z",
            999,
            999,
            Some(9.99),
        );

        let summary = usage_summary_from_conn_at(&conn, now).expect("usage summary");

        assert_eq!(summary.today.input_tokens, 160);
        assert_eq!(summary.today.output_tokens, 60);
        assert_eq!(summary.today.cost_cents, 11);

        assert_eq!(summary.week.input_tokens, 290);
        assert_eq!(summary.week.output_tokens, 75);
        assert_eq!(summary.week.cost_cents, 44);

        assert_eq!(summary.month.input_tokens, 210);
        assert_eq!(summary.month.output_tokens, 65);
        assert_eq!(summary.month.cost_cents, 21);
    }

    #[test]
    fn daily_usage_returns_dense_utc_series() {
        let conn = init_in_memory();
        let now = Utc.with_ymd_and_hms(2026, 7, 3, 12, 0, 0).single().unwrap();

        insert_execution_log(&conn, "d1-a", "2026-07-01T10:00:00Z", 100, 20, Some(0.01));
        insert_execution_log(&conn, "d1-b", "2026-07-01T18:00:00Z", 50, 10, Some(0.02));
        insert_execution_log(&conn, "d3", "2026-07-03T09:00:00Z", 70, 30, Some(0.03));

        let daily = daily_usage_from_conn_at(&conn, 3, now).expect("daily usage");

        assert_eq!(daily.len(), 3);
        assert_eq!(daily[0].date, "2026-07-01");
        assert_eq!(daily[0].input_tokens, 150);
        assert_eq!(daily[0].output_tokens, 30);
        assert_eq!(daily[1].date, "2026-07-02");
        assert_eq!(daily[1].input_tokens, 0);
        assert_eq!(daily[1].output_tokens, 0);
        assert_eq!(daily[2].date, "2026-07-03");
        assert_eq!(daily[2].input_tokens, 70);
        assert_eq!(daily[2].output_tokens, 30);
    }

    #[test]
    fn burn_rate_uses_trailing_24_hours_only() {
        let conn = init_in_memory();
        let now = Utc.with_ymd_and_hms(2026, 7, 3, 12, 0, 0).single().unwrap();

        insert_execution_log(
            &conn,
            "in-window-a",
            "2026-07-02T12:30:00Z",
            120,
            60,
            Some(1.20),
        );
        insert_execution_log(
            &conn,
            "in-window-b",
            "2026-07-03T11:00:00Z",
            24,
            36,
            Some(0.48),
        );
        insert_execution_log(
            &conn,
            "too-old",
            "2026-07-02T11:59:59Z",
            999,
            999,
            Some(9.99),
        );

        let burn = burn_rate_from_conn_at(&conn, now).expect("burn rate");

        assert_eq!(burn.tokens_per_hour, 10);
        assert!((burn.cost_per_hour - 0.07).abs() < 0.000_001);
        assert_eq!(burn.estimated_hours_to_limit, None);
        assert_eq!(burn.limit, Some(200000));
    }
}
