// `ato route --explain "<task>"` — the FREE open-box advisory router.
//
// Fugu-class routers decide in the dark: tokens in, model choice out, no why.
// This is the transparent alternative: given the models YOU have keys for and
// YOUR local bench evidence (receipts saved by `ato bench run`), it recommends
// a model and shows every number behind the decision — re-runnable by you.
//
// Boundaries (Will-locked open-core rule — advisory = free, automation = Pro):
//   • Ranks over LOCAL evidence ONLY. No hosted leaderboard, no curated
//     fallback — zero evidence means "run `ato bench run` (free) or upgrade
//     for ATO-curated global weights (Pro)", never a cloud read.
//   • Emits a static advisory (optionally an ato-router.toml snippet printed
//     to stdout for the user to commit manually). NEVER dispatches, never
//     persists policy, never mutates a live app.
//   • `route apply` / `route watch` (auto-dispatch, scheduled re-evaluation)
//     are Pro gates registered in tier.rs::FEATURES — automation lives in
//     ato-cloud, not here.
//
// Comparability doctrine: two pass-rates are only comparable when their
// dataset/harness/env hashes match (the receipt contract). Ranking happens
// WITHIN one hash-identical evidence group; other groups are disclosed and
// skipped, never silently mixed.

use anyhow::{bail, Context, Result};
use ato_bench::{load_receipts, wilson_interval, EvidenceGroup, ModelEvidence, Z_95};
use clap::Args;
use std::path::PathBuf;

#[derive(Args, Debug)]
pub struct RouteArgs {
    #[command(subcommand)]
    pub cmd: RouteCmd,
}

#[derive(clap::Subcommand, Debug)]
pub enum RouteCmd {
    /// Recommend the best key-available model for a task from your LOCAL
    /// bench evidence, with the full transparent WHY. Advisory only.
    Explain(ExplainArgs),
    /// Auto-apply routing decisions (Pro — ato-cloud).
    Apply,
    /// Continuous routing: re-evaluate on new evidence / on schedule (Pro —
    /// ato-cloud).
    Watch,
}

#[derive(Args, Debug)]
pub struct ExplainArgs {
    /// The task you want routed (recorded in the advisory; evidence-class
    /// aware routing grows as more suites land).
    pub task: String,

    /// Extra receipt files or directories to read, in addition to the
    /// default store (~/.ato/bench/receipts). Repeatable.
    #[arg(long)]
    pub receipts: Vec<PathBuf>,

    /// Emit the advisory as JSON (machine-readable, same content).
    #[arg(long)]
    pub json: bool,

    /// Also print a static ato-router.toml snippet you can commit manually.
    /// ATO never applies it automatically (that automation is route.apply,
    /// Pro).
    #[arg(long)]
    pub emit_toml: bool,
}

pub fn run(args: RouteArgs, db_path: &str) -> Result<()> {
    match args.cmd {
        RouteCmd::Explain(a) => explain(a, db_path),
        // The gates ARE the implementation here: automation is Pro and lives
        // in ato-cloud. A Pro-tier user is pointed at the ato-pro binary.
        RouteCmd::Apply => {
            crate::tier::require_feature("route.apply")?;
            println!("route apply is delivered via the ato-pro binary (`ato pro install`).");
            Ok(())
        }
        RouteCmd::Watch => {
            crate::tier::require_feature("route.watch")?;
            println!("route watch is delivered via the ato-pro binary (`ato pro install`).");
            Ok(())
        }
    }
}

/// The default local receipt store `ato bench run` saves into.
pub fn default_receipt_store() -> Option<PathBuf> {
    dirs::home_dir().map(|h| h.join(".ato").join("bench").join("receipts"))
}

/// One ranked candidate, with everything the decision used.
#[derive(Debug, serde::Serialize)]
struct Candidate {
    model: String,
    provider: String,
    key_available: bool,
    /// "clean" (contamination-clean) or "all_scorable" (labelled fallback).
    rate_basis: &'static str,
    passes: u64,
    n: u64,
    point: f64,
    ci_low: f64,
    ci_high: f64,
    receipts: usize,
    latest_run_date: String,
    /// USD per scorable task, when the receipts recorded run accounting.
    cost_per_task: Option<f64>,
    /// Dispatch milliseconds per scorable task, same condition.
    ms_per_task: Option<f64>,
}

fn candidate_from(ev: &ModelEvidence, key_available: bool) -> Candidate {
    // Contamination-clean is the headline basis; when no clean tasks exist
    // the all-scorable rate is used and LABELLED — never silently.
    let (basis, passes, n): (&'static str, u64, u64) = if ev.clean_n > 0 {
        ("clean", ev.clean_passes, ev.clean_n)
    } else {
        ("all_scorable", ev.all_passes, ev.all_n)
    };
    let w = wilson_interval(passes, n, Z_95);
    let per_task = |v: f64| -> Option<f64> {
        (ev.all_n > 0).then(|| v / ev.all_n as f64)
    };
    Candidate {
        model: ev.model.clone(),
        provider: ev.provider.clone(),
        key_available,
        rate_basis: basis,
        passes,
        n,
        point: w.point,
        ci_low: w.low,
        ci_high: w.high,
        receipts: ev.receipts,
        latest_run_date: ev.latest_run_date.clone(),
        cost_per_task: ev.totals.as_ref().and_then(|t| per_task(t.cost_usd)),
        ms_per_task: ev.totals.as_ref().and_then(|t| per_task(t.dispatch_ms as f64)),
    }
}

fn explain(args: ExplainArgs, db_path: &str) -> Result<()> {
    // 1. Gather receipt paths: default store + user extras. Local files only.
    let mut paths: Vec<PathBuf> = Vec::new();
    if let Some(store) = default_receipt_store() {
        if store.exists() {
            paths.push(store);
        }
    }
    paths.extend(args.receipts.iter().cloned());

    let load = load_receipts(&paths);
    for (p, why) in &load.skipped {
        eprintln!("note: skipped unreadable receipt {}: {why}", p.display());
    }
    if load.groups.is_empty() {
        bail!(
            "no local bench evidence — run `ato bench run` first (free), or upgrade for \
             ATO-curated global weights (Pro)."
        );
    }

    // 2. Key availability per provider slug (env var or the desktop's
    //    llm_api_keys table — same check the dispatch fallback chain uses).
    let db = PathBuf::from(db_path);
    let keyed = |provider: &str| crate::byok::has_byok_key_for_provider(&db, provider);

    // 3. Pick the evidence group with the most distinct KEY-AVAILABLE models
    //    (tie: latest run_date). Only hash-identical receipts are comparable.
    let group_score = |g: &EvidenceGroup| -> (usize, String) {
        let models = g.model_evidence();
        let keyed_count = models.iter().filter(|m| keyed(&m.provider)).count();
        let latest = models
            .iter()
            .map(|m| m.latest_run_date.clone())
            .max()
            .unwrap_or_default();
        (keyed_count, latest)
    };
    let chosen = load
        .groups
        .iter()
        .max_by_key(|g| group_score(g))
        .context("no evidence groups")?;
    let skipped_groups = load.groups.len() - 1;
    let skipped_receipts: usize = load
        .groups
        .iter()
        .filter(|g| {
            g.dataset_hash != chosen.dataset_hash || g.harness_hash != chosen.harness_hash
        })
        .map(|g| g.scorecards.len())
        .sum();

    // 4. Rank: keyed candidates by point estimate; CI-overlap between the top
    //    two is declared and broken by cost, then latency. Unkeyed models in
    //    the evidence are shown but not eligible.
    let evidence = chosen.model_evidence();
    let mut candidates: Vec<Candidate> = evidence
        .iter()
        .map(|ev| candidate_from(ev, keyed(&ev.provider)))
        .collect();
    candidates.sort_by(|a, b| {
        b.key_available
            .cmp(&a.key_available)
            .then(b.point.partial_cmp(&a.point).unwrap_or(std::cmp::Ordering::Equal))
            .then_with(|| {
                let cost = |c: &Candidate| c.cost_per_task.unwrap_or(f64::INFINITY);
                cost(a).partial_cmp(&cost(b)).unwrap_or(std::cmp::Ordering::Equal)
            })
            .then_with(|| {
                let ms = |c: &Candidate| c.ms_per_task.unwrap_or(f64::INFINITY);
                ms(a).partial_cmp(&ms(b)).unwrap_or(std::cmp::Ordering::Equal)
            })
    });

    let eligible: Vec<&Candidate> = candidates.iter().filter(|c| c.key_available).collect();
    if eligible.is_empty() {
        bail!(
            "local evidence exists for {} model(s), but you have no API key for any of them — \
             add a key (Settings → API Keys) or bench a model you have a key for.",
            candidates.len()
        );
    }
    let winner = eligible[0];
    let tie_with_runner_up = eligible.get(1).map(|second| {
        let overlap = winner.ci_low <= second.ci_high && second.ci_low <= winner.ci_high;
        (second.model.clone(), overlap)
    });

    // 5. Emit.
    if args.json {
        let out = serde_json::json!({
            "task": args.task,
            "evidence_class": "code-generation (LiveCodeBench-style)",
            "decision": winner.model,
            "provider": winner.provider,
            "tie_broken_by_cost": tie_with_runner_up.as_ref().map(|(_, o)| *o).unwrap_or(false),
            "candidates": candidates,
            "evidence": {
                "dataset_hash": chosen.dataset_hash,
                "harness_hash": chosen.harness_hash,
                "env_hash": chosen.env_hash,
                "receipts_used": chosen.scorecards.len(),
                "incomparable_groups_skipped": skipped_groups,
                "incomparable_receipts_skipped": skipped_receipts,
            },
        });
        println!("{}", serde_json::to_string_pretty(&out)?);
    } else {
        print_advisory(
            &args.task,
            winner,
            &candidates,
            chosen,
            skipped_groups,
            skipped_receipts,
            &tie_with_runner_up,
        );
    }
    if args.emit_toml {
        print_toml(&args.task, winner, chosen);
    }
    Ok(())
}

fn print_advisory(
    task: &str,
    winner: &Candidate,
    candidates: &[Candidate],
    group: &EvidenceGroup,
    skipped_groups: usize,
    skipped_receipts: usize,
    tie: &Option<(String, bool)>,
) {
    println!("──────── OPEN-BOX ROUTE (advisory) ────────");
    println!("task:      {task}");
    println!("evidence:  code-generation (LiveCodeBench-style); task-type-aware routing arrives with more suites");
    println!("\nDECISION:  {} ({})", winner.model, winner.provider);
    if let Some((second, overlap)) = tie {
        if *overlap {
            println!(
                "           ⚠ statistically indistinguishable from {second} at 95% (CIs overlap; n too small to separate) — tie broken by cost, then latency."
            );
        }
    }
    println!("\ncandidates (ranked):");
    for c in candidates {
        let key = if c.key_available { " " } else { "✗" };
        let basis = if c.rate_basis == "clean" {
            "clean"
        } else {
            "all-scorable (no contamination-clean tasks)"
        };
        let cost = c
            .cost_per_task
            .map(|v| format!("${v:.4}/task"))
            .unwrap_or_else(|| "cost n/a".into());
        let ms = c
            .ms_per_task
            .map(|v| format!("{v:.0} ms/task"))
            .unwrap_or_else(|| "latency n/a".into());
        println!(
            "  {key} {:<26} {:>5.1}%  95% CI [{:.1}%, {:.1}%]  ({}/{} {basis})  {cost}  {ms}  [{} receipt(s), latest {}]",
            c.model,
            c.point * 100.0,
            c.ci_low * 100.0,
            c.ci_high * 100.0,
            c.passes,
            c.n,
            c.receipts,
            c.latest_run_date,
        );
        if !c.key_available {
            println!("      ✗ no API key configured — not eligible (evidence shown for transparency)");
        }
        if c.n < 10 {
            println!("      ⚠ weak evidence (n={}) — consider `ato bench run` over more problems", c.n);
        }
    }
    println!("\nevidence group (only hash-identical receipts are comparable):");
    println!("  dataset_hash: {}", group.dataset_hash);
    println!("  harness_hash: {}", group.harness_hash);
    println!("  env_hash:     {}", group.env_hash);
    if skipped_groups > 0 {
        println!(
            "  note: {skipped_receipts} receipt(s) in {skipped_groups} other hash group(s) were NOT comparable and NOT used."
        );
    }
    println!("\nre-run the evidence yourself: ato bench run --dataset-file <your pinned jsonl> --models {}",
        candidates.iter().map(|c| c.model.as_str()).collect::<Vec<_>>().join(","));
    println!("advisory only — ATO did not dispatch anything. Auto-apply/continuous routing = `route apply`/`route watch` (Pro).");
    println!("───────────────────────────────────────────");
}

fn print_toml(task: &str, winner: &Candidate, group: &EvidenceGroup) {
    println!("\n# ato-router.toml — static advisory snippet (commit this yourself;");
    println!("# ATO never applies it automatically — that automation is route.apply, Pro)");
    println!("[route.\"{}\"]", task.replace('"', "'"));
    println!("model = \"{}\"", winner.model);
    println!("provider = \"{}\"", winner.provider);
    println!("evidence_dataset_hash = \"{}\"", group.dataset_hash);
    println!("evidence_harness_hash = \"{}\"", group.harness_hash);
    println!(
        "evidence = \"{}/{} pass ({} basis), {} receipt(s), latest {}\"",
        winner.passes, winner.n, winner.rate_basis, winner.receipts, winner.latest_run_date
    );
}
