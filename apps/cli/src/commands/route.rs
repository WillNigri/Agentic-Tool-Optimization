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
        //
        // Boundary note (war-room F4): `require_feature` uses the standard
        // tier mechanism, which may refresh the cached tier via the auth API
        // — the same as every other Pro gate (e.g. diagnose --apply). The
        // "local evidence only" boundary applies to ROUTING EVIDENCE:
        // `route explain` performs zero network reads of any kind; the gate
        // check reads auth state, never evidence.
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
#[derive(Debug, Clone, serde::Serialize)]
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

fn all_providers_keyed(providers: &str, keyed: impl Fn(&str) -> bool) -> bool {
    let mut saw_provider = false;
    for part in providers.split(',') {
        let provider = part.trim();
        if provider.is_empty() {
            return false;
        }
        saw_provider = true;
        if !keyed(provider) {
            return false;
        }
    }
    saw_provider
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
        let keyed_count = models
            .iter()
            .filter(|m| all_providers_keyed(&m.provider, &keyed))
            .count();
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
    // Comparability is the FULL hash triple — a group differing only by
    // env_hash is just as incomparable as one with a different dataset
    // (war-room F3).
    let skipped_receipts: usize = load
        .groups
        .iter()
        .filter(|g| {
            g.dataset_hash != chosen.dataset_hash
                || g.harness_hash != chosen.harness_hash
                || g.env_hash != chosen.env_hash
        })
        .map(|g| g.scorecards.len())
        .sum();

    // 4. Rank. The DECLARED policy is the IMPLEMENTED policy (war-room F1):
    //    a) order eligible candidates by point estimate;
    //    b) candidates whose CI overlaps the front-runner's CI are
    //       statistically indistinguishable from it at 95% — within that
    //       set, accuracy cannot honestly decide, so COST does (then
    //       latency, then point as the final formality);
    //    c) unkeyed models are shown for transparency but never eligible.
    let evidence = chosen.model_evidence();
    let mut candidates: Vec<Candidate> = evidence
        .iter()
        .map(|ev| candidate_from(ev, all_providers_keyed(&ev.provider, &keyed)))
        .collect();
    let by_point = |a: &Candidate, b: &Candidate| {
        b.point
            .partial_cmp(&a.point)
            .unwrap_or(std::cmp::Ordering::Equal)
    };

    // Order everything by point for DISPLAY (eligible first).
    candidates.sort_by(|a, b| b.key_available.cmp(&a.key_available).then(by_point(a, b)));
    let eligible: Vec<Candidate> = candidates
        .iter()
        .filter(|c| c.key_available)
        .cloned()
        .collect();
    if eligible.is_empty() {
        bail!(
            "local evidence exists for {} model(s) in the selected group, but you have no API \
             key for any of them — add a key (Settings → API Keys, or the provider env var, \
             e.g. GEMINI_API_KEY) or bench a model you have a key for.",
            candidates.len()
        );
    }
    let (winner, tie_broken_by_cost, tie_note) = pick_winner(&eligible);
    // Candidates on different rate bases (contamination-clean vs
    // all-scorable) aren't measuring quite the same thing — rank them, but
    // say so loudly (war-room F3).
    let mixed_bases = eligible
        .iter()
        .any(|c| c.rate_basis != eligible[0].rate_basis);

    // 5. Emit. With --json the TOML snippet rides INSIDE the JSON (a mixed
    //    stdout stream would be parseable by neither consumer).
    if args.json {
        let mut out = serde_json::json!({
            "task": args.task,
            "evidence_class": "code-generation (LiveCodeBench-style)",
            "decision": winner.model,
            "provider": winner.provider,
            "tie_broken_by_cost": tie_broken_by_cost,
            "statistically_tied_with": tie_note,
            "mixed_rate_bases": mixed_bases,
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
        if args.emit_toml {
            out["router_toml"] = serde_json::json!(toml_snippet(&args.task, &winner, chosen));
        }
        println!("{}", serde_json::to_string_pretty(&out)?);
    } else {
        print_advisory(
            &args.task,
            &winner,
            &candidates,
            chosen,
            skipped_groups,
            skipped_receipts,
            &tie_note,
            tie_broken_by_cost,
            mixed_bases,
        );
        if args.emit_toml {
            println!("\n{}", toml_snippet(&args.task, &winner, chosen));
        }
    }
    Ok(())
}

/// The decision rule, pure and testable (war-room R3 note): callers pass the
/// ELIGIBLE candidates ordered by point estimate descending. Everyone whose
/// CI overlaps the front-runner's forms the statistically-indistinguishable
/// set; within it accuracy cannot honestly decide, so cost, then latency,
/// then point pick the winner. Unknown cost/latency sorts last (∞ — a known
/// number beats an unknown one). Returns (winner, tie_broken_by_cost,
/// names-of-tied-others).
fn pick_winner(eligible: &[Candidate]) -> (Candidate, bool, Option<String>) {
    let front = &eligible[0];
    let overlaps_front = |c: &Candidate| c.ci_low <= front.ci_high && front.ci_low <= c.ci_high;
    let cost = |c: &Candidate| c.cost_per_task.unwrap_or(f64::INFINITY);
    let ms = |c: &Candidate| c.ms_per_task.unwrap_or(f64::INFINITY);
    let mut tied: Vec<Candidate> = eligible.iter().filter(|c| overlaps_front(c)).cloned().collect();
    // "Broken by cost" is only claimed when cost/latency data EXISTS to break
    // it — an all-n/a tied set falls through to the point estimate and the
    // messaging must not pretend otherwise.
    let tie_broken_by_cost = tied.len() > 1
        && tied
            .iter()
            .any(|c| c.cost_per_task.is_some() || c.ms_per_task.is_some());
    tied.sort_by(|a, b| {
        cost(a)
            .partial_cmp(&cost(b))
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| ms(a).partial_cmp(&ms(b)).unwrap_or(std::cmp::Ordering::Equal))
            .then_with(|| {
                b.point
                    .partial_cmp(&a.point)
                    .unwrap_or(std::cmp::Ordering::Equal)
            })
    });
    let winner = tied[0].clone();
    let tie_note = (tied.len() > 1).then(|| {
        tied.iter()
            .skip(1)
            .map(|c| c.model.clone())
            .collect::<Vec<_>>()
            .join(", ")
    });
    (winner, tie_broken_by_cost, tie_note)
}

fn print_advisory(
    task: &str,
    winner: &Candidate,
    candidates: &[Candidate],
    group: &EvidenceGroup,
    skipped_groups: usize,
    skipped_receipts: usize,
    tie_note: &Option<String>,
    tie_broken_by_cost: bool,
    mixed_bases: bool,
) {
    println!("──────── OPEN-BOX ROUTE (advisory) ────────");
    println!("task:      {task}");
    println!("evidence:  code-generation (LiveCodeBench-style); task-type-aware routing arrives with more suites");
    println!("\nDECISION:  {} ({})", winner.model, winner.provider);
    if let Some(others) = tie_note {
        // Phrasing is anchored on the FRONT-RUNNER: each named model's CI
        // overlaps the front-runner's — no pairwise claim among them.
        if tie_broken_by_cost {
            println!(
                "           ⚠ {others} overlap the front-runner's 95% CI (accuracy cannot honestly separate them) — chosen by cost, then latency."
            );
        } else {
            println!(
                "           ⚠ {others} overlap the front-runner's 95% CI, and no cost/latency data exists among them — highest point estimate retained."
            );
        }
    }
    if mixed_bases {
        println!(
            "           ⚠ candidates are on MIXED rate bases (contamination-clean vs all-scorable) — not strictly the same measurement; bench with a cutoff-known model set to align."
        );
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

fn toml_snippet(task: &str, winner: &Candidate, group: &EvidenceGroup) -> String {
    format!(
        "# ato-router.toml — static advisory snippet (commit this yourself;\n\
         # ATO never applies it automatically — that automation is route.apply, Pro)\n\
         [route.\"{}\"]\n\
         model = \"{}\"\n\
         provider = \"{}\"\n\
         evidence_dataset_hash = \"{}\"\n\
         evidence_harness_hash = \"{}\"\n\
         evidence_env_hash = \"{}\"\n\
         evidence = \"{}/{} pass ({} basis), {} receipt(s), latest {}\"",
        task.replace('"', "'"),
        winner.model,
        winner.provider,
        group.dataset_hash,
        group.harness_hash,
        group.env_hash,
        winner.passes,
        winner.n,
        winner.rate_basis,
        winner.receipts,
        winner.latest_run_date
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cand(model: &str, point: f64, lo: f64, hi: f64, cost: Option<f64>, ms: Option<f64>) -> Candidate {
        Candidate {
            model: model.into(),
            provider: "p".into(),
            key_available: true,
            rate_basis: "clean",
            passes: (point * 10.0) as u64,
            n: 10,
            point,
            ci_low: lo,
            ci_high: hi,
            receipts: 1,
            latest_run_date: "2026-07-02".into(),
            cost_per_task: cost,
            ms_per_task: ms,
        }
    }

    #[test]
    fn clear_accuracy_winner_is_not_relabelled_a_cost_tie() {
        // The R2 bug class: CIs DON'T overlap → accuracy decides, and the
        // output must not claim a cost tie-break.
        let eligible = vec![
            cand("strong", 0.9, 0.75, 0.97, Some(1.0), Some(100.0)),
            cand("weak", 0.4, 0.15, 0.70, Some(0.01), Some(10.0)),
        ];
        let (w, tie, note) = pick_winner(&eligible);
        assert_eq!(w.model, "strong");
        assert!(!tie);
        assert!(note.is_none());
    }

    #[test]
    fn overlapping_cis_are_decided_by_cost_then_latency() {
        // Overlap → indistinguishable → cheaper wins even at a lower point.
        let eligible = vec![
            cand("pricier", 0.85, 0.60, 0.96, Some(0.20), Some(200.0)),
            cand("cheaper", 0.80, 0.55, 0.93, Some(0.02), Some(30.0)),
        ];
        let (w, tie, note) = pick_winner(&eligible);
        assert_eq!(w.model, "cheaper");
        assert!(tie);
        assert_eq!(note.as_deref(), Some("pricier"));
    }

    #[test]
    fn non_overlapping_third_candidate_stays_out_of_the_tied_set() {
        let eligible = vec![
            cand("a", 0.85, 0.60, 0.96, Some(0.20), Some(200.0)),
            cand("b", 0.80, 0.55, 0.93, Some(0.02), Some(30.0)),
            // far below: no overlap with the front-runner
            cand("c", 0.20, 0.05, 0.45, Some(0.001), Some(1.0)),
        ];
        let (w, _, note) = pick_winner(&eligible);
        assert_eq!(w.model, "b");
        assert_eq!(note.as_deref(), Some("a"), "c must not appear in the tied set");
    }

    #[test]
    fn known_cost_beats_unknown_cost_in_a_tie() {
        let eligible = vec![
            cand("known", 0.8, 0.5, 0.95, Some(0.50), Some(100.0)),
            cand("unknown", 0.8, 0.5, 0.95, None, None),
        ];
        let (w, tie, _) = pick_winner(&eligible);
        assert_eq!(w.model, "known");
        assert!(tie);
    }

    #[test]
    fn equal_cost_falls_to_latency() {
        let eligible = vec![
            cand("slow", 0.8, 0.5, 0.95, Some(0.10), Some(500.0)),
            cand("fast", 0.8, 0.5, 0.95, Some(0.10), Some(50.0)),
        ];
        let (w, _, _) = pick_winner(&eligible);
        assert_eq!(w.model, "fast");
    }

    #[test]
    fn all_providers_keyed_handles_single_lists_whitespace_and_empty_parts() {
        let keyed = |provider: &str| matches!(provider, "anthropic" | "google");

        assert!(all_providers_keyed("anthropic", keyed));
        assert!(all_providers_keyed("anthropic,google", keyed));
        assert!(all_providers_keyed(" anthropic, google ", keyed));
        assert!(!all_providers_keyed("", keyed));
        assert!(!all_providers_keyed("anthropic,", keyed));
        assert!(!all_providers_keyed("anthropic,openai", keyed));
    }
}
