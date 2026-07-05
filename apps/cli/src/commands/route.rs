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
use ato_bench::{load_receipts, wilson_interval, EvidenceGroup, ModelEvidence, PairedComparison, Z_95};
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
    /// Auto-apply routing decisions (Pro — delegates to the ato-pro binary).
    Apply(ApplyArgs),
    /// Continuous routing: re-evaluate on new evidence on an interval (Pro —
    /// delegates to the ato-pro binary).
    Watch(WatchArgs),
}

#[derive(Args, Debug)]
pub struct ApplyArgs {
    /// The task text: routed by the FREE advisory, then dispatched by Pro.
    pub task: String,
    /// Extra receipt files/dirs forwarded to the advisory. Repeatable.
    #[arg(long)]
    pub receipts: Vec<PathBuf>,
    /// Skip the interactive confirmation.
    #[arg(long)]
    pub yes: bool,
    /// Print the advisory decision and stop — no dispatch.
    #[arg(long)]
    pub dry_run: bool,
}

#[derive(Args, Debug)]
pub struct WatchArgs {
    /// The task text to keep routed.
    pub task: String,
    /// Extra receipt files/dirs forwarded to the advisory. Repeatable.
    #[arg(long)]
    pub receipts: Vec<PathBuf>,
    /// Seconds between evaluations (min 5).
    #[arg(long, default_value_t = 300)]
    pub interval_secs: u64,
    /// Stop after N evaluations (0 = until ^C).
    #[arg(long, default_value_t = 0)]
    pub max_iterations: u64,
    /// Dispatch via route-apply when the verdict CHANGES (baseline never
    /// dispatches; inherits the paired-warnings hard block).
    #[arg(long)]
    pub apply: bool,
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

pub fn run(args: RouteArgs, db_path: &str, human: bool, quiet: bool) -> Result<()> {
    match args.cmd {
        RouteCmd::Explain(a) => explain(a, db_path),
        // Automation is Pro: the gate check runs here, the implementation
        // lives in the ato-pro binary (pro_client subprocess delegation —
        // the same pattern as the methodology Pro commands). No Pro logic
        // in this repo, ever.
        //
        // Boundary note (war-room F4): `require_feature` uses the standard
        // tier mechanism, which may refresh the cached tier via the auth API
        // — the same as every other Pro gate (e.g. diagnose --apply). The
        // "local evidence only" boundary applies to ROUTING EVIDENCE:
        // `route explain` performs zero network reads of any kind; the gate
        // check reads auth state, never evidence.
        RouteCmd::Apply(a) => {
            crate::tier::require_feature("route.apply")?;
            let mut fwd: Vec<String> = vec![a.task];
            for r in &a.receipts {
                fwd.push("--receipts".into());
                fwd.push(r.to_string_lossy().into_owned());
            }
            if a.yes {
                fwd.push("--yes".into());
            }
            if a.dry_run {
                fwd.push("--dry-run".into());
            }
            crate::pro_client::delegate(
                "route-apply",
                &fwd,
                std::path::Path::new(db_path),
                human,
                quiet,
            )
        }
        RouteCmd::Watch(a) => {
            crate::tier::require_feature("route.watch")?;
            let mut fwd: Vec<String> = vec![a.task];
            for r in &a.receipts {
                fwd.push("--receipts".into());
                fwd.push(r.to_string_lossy().into_owned());
            }
            fwd.push("--interval-secs".into());
            fwd.push(a.interval_secs.to_string());
            fwd.push("--max-iterations".into());
            fwd.push(a.max_iterations.to_string());
            if a.apply {
                fwd.push("--apply".into());
            }
            crate::pro_client::delegate(
                "route-watch",
                &fwd,
                std::path::Path::new(db_path),
                human,
                quiet,
            )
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
    /// Distinct cutoffs across this model's merged receipts when they
    /// differ — the clean denominator mixes classifications (evidence.rs).
    #[serde(skip_serializing_if = "Option::is_none")]
    cutoff_drift: Option<Vec<String>>,
    /// Dispatch milliseconds per scorable task, same condition.
    ms_per_task: Option<f64>,
}

/// Group-selection ranking key (route v2) — see the policy comment at the
/// call site. Pure so the n12-vs-n49 regression stays pinned by a test.
fn group_rank_key(
    models: &[ModelEvidence],
    keyed: &impl Fn(&str) -> bool,
) -> (usize, u64, usize, String) {
    let keyed_models: Vec<&ModelEvidence> = models
        .iter()
        .filter(|m| all_providers_keyed(&m.provider, keyed))
        .collect();
    let keyed_count = keyed_models.len();
    let depth: u64 = keyed_models
        .iter()
        .map(|m| if m.clean_n > 0 { m.clean_n } else { m.all_n })
        .sum();
    let latest = models
        .iter()
        .map(|m| m.latest_run_date.clone())
        .max()
        .unwrap_or_default();
    (keyed_count.min(2), depth, keyed_count, latest)
}

/// The cutoff-drift disclosure line, pure for testability (codex R1 on
/// PR #179: the output contract needs pinning, not just the bookkeeping).
fn cutoff_drift_note(model: &str, distinct_cutoffs: &[String]) -> String {
    format!(
        "{}: receipts merged across DIFFERING training cutoffs ({}) — the \
         contamination-clean denominator mixes classifications; re-bench \
         under the current registry for a single-basis number.",
        model,
        distinct_cutoffs.join(", ")
    )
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
        cutoff_drift: ev.cutoff_drift.clone(),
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
    // Row-existence, NOT decryptability: route is advisory and must rank
    // evidence the same regardless of whether THIS process holds the
    // master key (see has_stored_key_for_provider docs).
    let keyed = |provider: &str| crate::byok::has_stored_key_for_provider(&db, provider);

    // 3. Pick the evidence group to decide from. Only hash-identical
    //    receipts are comparable; among groups the ranking is (route v2):
    //      1. can we actually decide? (>=2 key-available models beats 1
    //         beats 0 — capped there so breadth can't outvote depth)
    //      2. EVIDENCE DEPTH: total headline-basis task count across
    //         key-available models. This is the fix for the live bug where
    //         a stale 12-task group with 5 candidates beat the fresh
    //         49-task group with 4 — count(models) said 5>4 while the
    //         evidence said 60<182.
    //      3. more key-available models (breadth as the tie-break, not
    //         the headline)
    //      4. latest run_date.
    let group_score = |g: &EvidenceGroup| group_rank_key(&g.model_evidence(), &keyed);
    if std::env::var("ATO_ROUTE_DEBUG").is_ok() {
        for g in &load.groups {
            let ev = g.model_evidence();
            let key = group_rank_key(&ev, &keyed);
            eprintln!(
                "[route-debug] ds={} harness={} score={:?} models={:?}",
                &g.dataset_hash[..8],
                &g.harness_hash[..8],
                key,
                ev.iter().map(|m| format!("{}(clean{}/all{})", m.model, m.clean_n, m.all_n)).collect::<Vec<_>>()
            );
        }
    }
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
    //    b) candidates whose CI overlaps the front-runner's CI form the
    //       PROVISIONAL indistinguishable set — but (v2) a candidate the
    //       front-runner beats on the exact McNemar paired test over their
    //       common tasks (p < 0.05) leaves it: same-task evidence outranks
    //       unpaired intervals. Paired evidence FAVORING the lower-point
    //       candidate is never silently resolved — warned, kept in set;
    //    c) within the remaining set accuracy cannot honestly decide, so
    //       COST does (then latency, then point as the final formality);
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
    // route v2: paired evidence against the front-runner. Where two models
    // share a task set, the exact McNemar test on discordant tasks can
    // separate what overlapping unpaired CIs cannot (n=49 battle: fable won
    // 7/7 discordants vs sonnet, p=0.016, while the CIs overlapped).
    let paired = |a: &Candidate, b: &Candidate| {
        chosen.paired_comparison(&a.provider, &a.model, &b.provider, &b.model)
    };
    let decision = pick_winner(&eligible, &paired);
    let (winner, tie_broken_by_cost, tie_note) = (
        decision.winner.clone(),
        decision.tie_broken_by_cost,
        decision.tie_note.clone(),
    );
    // Candidates on different rate bases (contamination-clean vs
    // all-scorable) aren't measuring quite the same thing — rank them, but
    // say so loudly (war-room F3).
    let mixed_bases = eligible
        .iter()
        .any(|c| c.rate_basis != eligible[0].rate_basis);
    // Cutoff drift (backlog #7): receipts for one model benched under
    // different training cutoffs classify different clean subsets — the
    // merged clean rate mixes denominators. Advisory-fatal? No — but loud.
    let cutoff_drift_notes: Vec<String> = candidates
        .iter()
        .filter_map(|c| {
            c.cutoff_drift
                .as_ref()
                .map(|set| cutoff_drift_note(&c.model, set))
        })
        .collect();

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
            "paired_separations": decision.paired_separations,
            "paired_warnings": decision.paired_warnings,
            "mixed_rate_bases": mixed_bases,
            "cutoff_drift": cutoff_drift_notes,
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
        for note in &cutoff_drift_notes {
            crate::output::emit_human(&format!("[cutoff-drift ⚠] {}", note));
        }
        for sep in &decision.paired_separations {
            crate::output::emit_human(&format!("[paired] {}", sep.note));
        }
        for line in &decision.paired_warnings {
            crate::output::emit_human(&format!("[paired ⚠] {}", line));
        }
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

/// One paired-test separation, machine-readable (claude R1 #5: JSON
/// consumers shouldn't regex numbers out of English).
#[derive(Debug, Clone, serde::Serialize)]
struct PairedSeparation {
    model: String,
    provider: String,
    versus: String,
    common_tasks: u64,
    front_wins: u64,
    candidate_wins: u64,
    p_value: f64,
    holm_alpha: f64,
    note: String,
}

/// The route decision with its full reasoning trail — everything the
/// advisory and the JSON emit about HOW the winner was picked.
#[derive(Debug, Clone)]
struct Decision {
    winner: Candidate,
    tie_broken_by_cost: bool,
    tie_note: Option<String>,
    /// Candidates removed from the indistinguishable set because the
    /// front-runner beat them on a PAIRED test despite overlapping CIs —
    /// structured (machine-readable) plus a prose note.
    paired_separations: Vec<PairedSeparation>,
    /// Paired-evidence disclosures that are NOT separations: front-runner
    /// promotions (a lower-point candidate pairedly beat the point leader
    /// — task subsets diverge, re-bench advised) and pairwise cycles.
    paired_warnings: Vec<String>,
}

/// The decision rule, pure and testable (war-room R3 note): callers pass the
/// ELIGIBLE candidates ordered by point estimate descending, plus a paired
/// lookup — `paired(a, b)` returns the comparison of a-vs-b over their
/// common tasks (side A = first argument), or None when they share none.
///
/// v2.1 (codex R1 #1/#2): pairing is keyed by the candidates themselves —
/// not by model-name strings, which collide across providers — and the
/// front-runner is settled by PAIRED evidence before any pruning: while
/// some CI-overlapping candidate pairedly beats the current front
/// (p < alpha), that candidate BECOMES the front (with a disclosure — a
/// paired win against the point leader means the task subsets diverge).
/// Pairwise-cycle protection: a candidate never takes the front twice;
/// on a cycle the rule stops and says so. This makes the outcome depend
/// on evidence, not on the incidental sort order of equal points.
///
/// Then: everyone whose CI overlaps the settled front forms the
/// provisional indistinguishable set; candidates the front beats on the
/// exact McNemar paired test leave it. Within the remaining set accuracy
/// cannot honestly decide, so cost, then latency, then point pick the
/// winner. Unknown cost/latency sorts last (∞ — a known number beats an
/// unknown one).
fn pick_winner(
    eligible: &[Candidate],
    paired: &dyn Fn(&Candidate, &Candidate) -> Option<PairedComparison>,
) -> Decision {
    const PAIRED_ALPHA: f64 = 0.05;
    let mut paired_separations = Vec::new();
    let mut paired_warnings = Vec::new();

    // Settle the front by paired evidence (bounded: each index can hold
    // the front at most once — pairwise "beats" admits cycles).
    let mut front_idx = 0usize;
    let mut held_front: Vec<usize> = vec![front_idx];
    loop {
        let front = &eligible[front_idx];
        // No CI-overlap requirement here (claude R1 #2): paired evidence on
        // common tasks outranks unpaired intervals BY DOCTRINE — a
        // non-overlapping candidate that pairedly beats the front is the
        // strongest subset-divergence signal there is, and silently
        // ignoring it would contradict the contract. Raw alpha: this is a
        // sequential strongest-challenger search, not simultaneous
        // inference (Holm applies in the separation pass below).
        let challenger = eligible.iter().enumerate().find(|(i, c)| {
            *i != front_idx
                && paired(front, c).is_some_and(|pc| {
                    pc.p_value < PAIRED_ALPHA && pc.b_only_wins > pc.a_only_wins
                })
        });
        match challenger {
            Some((i, c)) if !held_front.contains(&i) => {
                paired_warnings.push(format!(
                    "front-runner promoted: {} pairedly beats {} on their common tasks \
                     despite the lower point estimate — the models were probably benched \
                     on diverging task subsets; re-bench both on one run before trusting \
                     the point ordering.",
                    c.model, eligible[front_idx].model
                ));
                front_idx = i;
                held_front.push(i);
            }
            Some((_, c)) => {
                paired_warnings.push(format!(
                    "paired-evidence CYCLE detected involving {} — pairwise wins are not \
                     transitive here; keeping {} as front and falling back to the CI/cost \
                     rule. Re-bench all candidates on one run.",
                    c.model, eligible[front_idx].model
                ));
                break;
            }
            None => break,
        }
    }

    let front = eligible[front_idx].clone();
    let overlaps_front = |c: &Candidate| c.ci_low <= front.ci_high && front.ci_low <= c.ci_high;
    let cost = |c: &Candidate| c.cost_per_task.unwrap_or(f64::INFINITY);
    let ms = |c: &Candidate| c.ms_per_task.unwrap_or(f64::INFINITY);
    // Paired tests over the overlap set, corrected for multiple comparisons
    // with Holm–Bonferroni (claude R1 #4): k-1 raw-alpha tests against the
    // front would run a ~14-19% familywise false-separation rate at k=4.
    // Holm: order the p-values ascending; p_(i) must clear alpha/(m-i) to
    // stay significant, and the first miss ends the walk.
    let is_front =
        |c: &Candidate| c.model == front.model && c.provider == front.provider;
    let mut tested: Vec<(usize, PairedComparison)> = eligible
        .iter()
        .enumerate()
        .filter(|(_, c)| overlaps_front(c) && !is_front(c))
        .filter_map(|(i, c)| paired(&front, c).map(|pc| (i, pc)))
        .collect();
    tested.sort_by(|a, b| {
        a.1.p_value
            .partial_cmp(&b.1.p_value)
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    let m = tested.len();
    let mut separated_idx: Vec<usize> = Vec::new();
    for (rank, (i, pc)) in tested.iter().enumerate() {
        let holm_alpha = PAIRED_ALPHA / (m - rank) as f64;
        if pc.p_value >= holm_alpha {
            // Holm walk ends at the first non-significant p — but a raw-alpha
            // near-miss is NEVER swallowed silently: the difference between
            // "tied" and "separated but for the correction" is exactly what
            // the operator needs to know to decide whether to bench more
            // tasks. (Live case that forced this: fable-vs-sonnet 6-0,
            // p=0.031, gated by m=3 -> needs p<0.0167.)
            for (j, pc2) in tested.iter().skip(rank) {
                if pc2.p_value < PAIRED_ALPHA {
                    let c2 = &eligible[*j];
                    paired_warnings.push(format!(
                        "paired evidence vs {} ({}–{} discordants over {} common tasks, \
                         p={:.3}) does NOT survive the Holm multiple-comparison \
                         correction at m={} (needs p<{:.4}) — treated as tied. More \
                         benched tasks would settle this.",
                        c2.model,
                        pc2.a_only_wins,
                        pc2.b_only_wins,
                        pc2.common_tasks,
                        pc2.p_value,
                        m,
                        PAIRED_ALPHA / (m - rank) as f64
                    ));
                }
            }
            break;
        }
        let c = &eligible[*i];
        if pc.a_only_wins > pc.b_only_wins {
            paired_separations.push(PairedSeparation {
                model: c.model.clone(),
                provider: c.provider.clone(),
                versus: front.model.clone(),
                common_tasks: pc.common_tasks,
                front_wins: pc.a_only_wins,
                candidate_wins: pc.b_only_wins,
                p_value: pc.p_value,
                holm_alpha,
                note: format!(
                    "{} separated from {} by the paired test: on {} common tasks the \
                     discordants went {}–{} to {} (exact McNemar p={:.3}, Holm-adjusted \
                     alpha {:.4}) — overlapping CIs notwithstanding, the same-task \
                     evidence decides.",
                    c.model,
                    front.model,
                    pc.common_tasks,
                    pc.a_only_wins,
                    pc.b_only_wins,
                    front.model,
                    pc.p_value,
                    holm_alpha
                ),
            });
            separated_idx.push(*i);
        } else {
            // Candidate pairedly beats the settled front at Holm-corrected
            // significance — only reachable after a promotion cycle stop.
            paired_warnings.push(format!(
                "{} pairedly beats the settled front {} (p={:.3}) but a promotion \
                 cycle prevented it taking the front — cost tie-break proceeds with \
                 both; re-bench all candidates on one run.",
                c.model, front.model, pc.p_value
            ));
        }
    }
    let mut tied: Vec<Candidate> = eligible
        .iter()
        .enumerate()
        .filter(|(i, c)| overlaps_front(c) && !separated_idx.contains(i))
        .map(|(_, c)| c.clone())
        .collect();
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
    Decision {
        winner,
        tie_broken_by_cost,
        tie_note,
        paired_separations,
        paired_warnings,
    }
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
    // Orchestration recipes are re-run with --cascade, not --models — an
    // orch:cascade:v1:A->B id pasted into --models would just error.
    let (recipes, plain): (Vec<&Candidate>, Vec<&Candidate>) = candidates
        .iter()
        .partition(|c| c.model.starts_with("orch:"));
    let mut rerun = String::from("re-run the evidence yourself: ato bench run --dataset-file <your pinned jsonl>");
    if !plain.is_empty() {
        rerun.push_str(&format!(
            " --models {}",
            plain.iter().map(|c| c.model.as_str()).collect::<Vec<_>>().join(",")
        ));
    }
    for r in &recipes {
        if let Some(spec) = r.model.strip_prefix("orch:cascade:v1:") {
            rerun.push_str(&format!(" --cascade \"{spec}\""));
        }
    }
    println!("\n{rerun}");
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
            cutoff_drift: None,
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
        let d = pick_winner(&eligible, &|_: &Candidate, _: &Candidate| None);
        let (w, tie, note) = (d.winner, d.tie_broken_by_cost, d.tie_note);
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
        let d = pick_winner(&eligible, &|_: &Candidate, _: &Candidate| None);
        let (w, tie, note) = (d.winner, d.tie_broken_by_cost, d.tie_note);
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
        let d = pick_winner(&eligible, &|_: &Candidate, _: &Candidate| None);
        let (w, note) = (d.winner, d.tie_note);
        assert_eq!(w.model, "b");
        assert_eq!(note.as_deref(), Some("a"), "c must not appear in the tied set");
    }

    #[test]
    fn known_cost_beats_unknown_cost_in_a_tie() {
        let eligible = vec![
            cand("known", 0.8, 0.5, 0.95, Some(0.50), Some(100.0)),
            cand("unknown", 0.8, 0.5, 0.95, None, None),
        ];
        let d = pick_winner(&eligible, &|_: &Candidate, _: &Candidate| None);
        let (w, tie) = (d.winner, d.tie_broken_by_cost);
        assert_eq!(w.model, "known");
        assert!(tie);
    }

    #[test]
    fn equal_cost_falls_to_latency() {
        let eligible = vec![
            cand("slow", 0.8, 0.5, 0.95, Some(0.10), Some(500.0)),
            cand("fast", 0.8, 0.5, 0.95, Some(0.10), Some(50.0)),
        ];
        let d = pick_winner(&eligible, &|_: &Candidate, _: &Candidate| None);
        let w = d.winner;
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

    fn mev(model: &str, clean_passes: u64, clean_n: u64, date: &str) -> ModelEvidence {
        ModelEvidence {
            model: model.into(),
            provider: "google".into(),
            clean_passes,
            clean_n,
            all_passes: clean_passes,
            all_n: clean_n,
            receipts: 1,
            latest_run_date: date.into(),
            totals: None,
            cutoff_drift: None,
        }
    }

    #[test]
    fn group_rank_prefers_depth_over_candidate_count() {
        // The live 2026-07-03 bug: stale 12-task group with 5 keyed models
        // outranked the fresh 49-task group with 4. Depth must win once
        // both groups are decidable (>=2 keyed).
        let keyed = |_: &str| true;
        let shallow: Vec<ModelEvidence> =
            (0..5).map(|i| mev(&format!("m{i}"), 10, 12, "2026-07-02")).collect();
        let deep: Vec<ModelEvidence> =
            (0..4).map(|i| mev(&format!("d{i}"), 40, 49, "2026-07-03")).collect();
        assert!(group_rank_key(&deep, &keyed) > group_rank_key(&shallow, &keyed));
        // ...but a group with <2 keyed models never beats a decidable one,
        // no matter how deep.
        let lone = vec![mev("solo", 900, 1000, "2026-07-03")];
        assert!(group_rank_key(&shallow, &keyed) > group_rank_key(&lone, &keyed));
    }

    fn paired(a_wins: u64, b_wins: u64) -> PairedComparison {
        PairedComparison {
            common_tasks: 40,
            a_only_wins: a_wins,
            b_only_wins: b_wins,
            p_value: ato_bench::mcnemar_exact_p(a_wins, b_wins),
        }
    }

    /// Test-side paired lookup: map keyed by (a.model, b.model) pairs.
    fn paired_fn(
        table: Vec<((&'static str, &'static str), PairedComparison)>,
    ) -> impl Fn(&Candidate, &Candidate) -> Option<PairedComparison> {
        move |a: &Candidate, b: &Candidate| {
            table.iter().find_map(|((am, bm), pc)| {
                if a.model == *am && b.model == *bm {
                    Some(pc.clone())
                } else if a.model == *bm && b.model == *am {
                    // mirrored lookup: swap the discordant cells
                    Some(PairedComparison {
                        common_tasks: pc.common_tasks,
                        a_only_wins: pc.b_only_wins,
                        b_only_wins: pc.a_only_wins,
                        p_value: pc.p_value,
                    })
                } else {
                    None
                }
            })
        }
    }

    #[test]
    fn paired_test_separates_overlapping_cis() {
        // fable-vs-sonnet shape: CIs overlap, but the front-runner sweeps
        // the discordants — paired evidence removes the runner-up from the
        // tie set even though it is cheaper.
        let eligible = vec![
            cand("front", 0.85, 0.70, 0.94, Some(0.15), Some(25000.0)),
            cand("cheap", 0.69, 0.55, 0.80, Some(0.02), Some(19000.0)),
        ];
        let f = paired_fn(vec![(("front", "cheap"), paired(7, 0))]);
        let d = pick_winner(&eligible, &f);
        assert_eq!(d.winner.model, "front");
        assert!(!d.tie_broken_by_cost);
        assert_eq!(d.paired_separations.len(), 1);
        assert!(d.paired_warnings.is_empty());
        // Without the paired evidence, the cheap model would have won:
        let d_unpaired = pick_winner(&eligible, &|_: &Candidate, _: &Candidate| None);
        assert_eq!(d_unpaired.winner.model, "cheap");
    }

    #[test]
    fn paired_winner_is_promoted_to_front_and_prunes() {
        // codex R1 #2: a candidate that pairedly BEATS the point leader
        // takes the front (disclosed), then prunes it — instead of the old
        // warn-and-keep asymmetry that let sort order decide.
        let eligible = vec![
            cand("leader", 0.85, 0.70, 0.94, Some(0.02), None),
            cand("challenger", 0.80, 0.66, 0.90, Some(0.15), None),
        ];
        let f = paired_fn(vec![(("leader", "challenger"), paired(0, 7))]);
        let d = pick_winner(&eligible, &f);
        // challenger promoted, then leader separated from ITS perspective —
        // the expensive-but-pairedly-better model wins.
        assert_eq!(d.winner.model, "challenger");
        assert_eq!(d.paired_warnings.len(), 1, "promotion disclosed");
        assert_eq!(d.paired_separations.len(), 1, "old leader separated");
    }

    #[test]
    fn paired_cycle_is_bounded_and_disclosed() {
        // rock-paper-scissors: a beats b, b beats c, c beats a. The front
        // must settle (each candidate holds it at most once) and the cycle
        // must be disclosed, not silently resolved.
        let eligible = vec![
            cand("a", 0.85, 0.70, 0.94, Some(0.05), None),
            cand("b", 0.84, 0.69, 0.93, Some(0.04), None),
            cand("c", 0.83, 0.68, 0.92, Some(0.03), None),
        ];
        let f = paired_fn(vec![
            (("a", "b"), paired(7, 0)), // a beats b
            (("b", "c"), paired(7, 0)), // b beats c
            (("c", "a"), paired(7, 0)), // c beats a
        ]);
        let d = pick_winner(&eligible, &f);
        assert!(d.paired_warnings.iter().any(|w| w.contains("CYCLE")));
        // deterministic outcome despite the cycle
        assert!(!d.winner.model.is_empty());
    }

    #[test]
    fn non_overlapping_paired_winner_still_promotes() {
        // claude R1 #2: a challenger whose CI does NOT overlap the leader's
        // but who pairedly beats it must not be silently ignored — paired
        // evidence outranks unpaired intervals by doctrine.
        let eligible = vec![
            cand("leader", 0.90, 0.80, 0.96, Some(0.02), None),
            cand("outsider", 0.60, 0.45, 0.73, Some(0.15), None), // no CI overlap
        ];
        let f = paired_fn(vec![(("leader", "outsider"), paired(0, 9))]);
        let d = pick_winner(&eligible, &f);
        assert_eq!(d.winner.model, "outsider");
        assert!(d.paired_warnings.iter().any(|w| w.contains("promoted")));
        // The old leader's CI doesn't overlap the new front's — it is
        // already CI-distinguishable, so no separation record is needed
        // and it is simply outside the tie set.
        assert!(d.paired_separations.is_empty());
        assert!(d.tie_note.is_none());
    }

    #[test]
    fn holm_correction_gates_marginal_separations() {
        // Two marginal p=0.04 tests against the front: raw alpha would
        // separate both, Holm (alpha/2 = 0.025 for the first) separates
        // neither — the familywise rate is what route promises.
        let eligible = vec![
            cand("front", 0.85, 0.70, 0.94, Some(0.15), None),
            cand("cheap1", 0.75, 0.60, 0.86, Some(0.02), None),
            cand("cheap2", 0.74, 0.59, 0.85, Some(0.03), None),
        ];
        // paired(6,1) -> p = 2*(C(7,0)+C(7,1))/2^7 = 0.125? too big; use
        // counts giving p just under 0.05 but over 0.025: (7,1) -> 2*(1+8)/256
        // = 0.0703 too big; (8,1) -> 2*(1+9)/512 = 0.0391 ∈ (0.025, 0.05). ✓
        let f = paired_fn(vec![
            (("front", "cheap1"), paired(8, 1)),
            (("front", "cheap2"), paired(8, 1)),
        ]);
        let d = pick_winner(&eligible, &f);
        assert!(d.paired_separations.is_empty(), "Holm gates both marginals");
        assert_eq!(d.winner.model, "cheap1"); // cost tie-break as before
        // ...but never silently: both raw-alpha near-misses are disclosed.
        assert_eq!(
            d.paired_warnings
                .iter()
                .filter(|w| w.contains("does NOT survive"))
                .count(),
            2
        );
        // Single marginal test (m=1): raw alpha applies and separates.
        let eligible2 = vec![
            cand("front", 0.85, 0.70, 0.94, Some(0.15), None),
            cand("cheap1", 0.75, 0.60, 0.86, Some(0.02), None),
        ];
        let f2 = paired_fn(vec![(("front", "cheap1"), paired(8, 1))]);
        let d2 = pick_winner(&eligible2, &f2);
        assert_eq!(d2.paired_separations.len(), 1);
        assert_eq!(d2.winner.model, "front");
    }

    #[test]
    fn cutoff_drift_output_contract() {
        // serde: absent when None (zero noise), present when drifting.
        let clean = cand("clean", 0.8, 0.6, 0.9, None, None);
        let v = serde_json::to_value(&clean).unwrap();
        assert!(v.get("cutoff_drift").is_none(), "None must be skipped");
        let mut drifting = cand("drifty", 0.8, 0.6, 0.9, None, None);
        drifting.cutoff_drift = Some(vec!["2025-01".into(), "2025-03".into()]);
        let v = serde_json::to_value(&drifting).unwrap();
        assert_eq!(
            v["cutoff_drift"],
            serde_json::json!(["2025-01", "2025-03"])
        );
        // the disclosure line names the model, lists the cutoffs, and
        // carries the remedy.
        let note = cutoff_drift_note("drifty", &["2025-01".into(), "2025-03".into()]);
        assert!(note.starts_with("drifty:"));
        assert!(note.contains("2025-01, 2025-03"));
        assert!(note.contains("re-bench"));
    }

    #[test]
    fn insignificant_paired_evidence_changes_nothing() {
        let eligible = vec![
            cand("front", 0.85, 0.70, 0.94, Some(0.15), None),
            cand("cheap", 0.80, 0.66, 0.90, Some(0.02), None),
        ];
        let f = paired_fn(vec![(("front", "cheap"), paired(4, 2))]); // p = 0.6875
        let d = pick_winner(&eligible, &f);
        assert_eq!(d.winner.model, "cheap");
        assert!(d.tie_broken_by_cost);
        assert!(d.paired_separations.is_empty() && d.paired_warnings.is_empty());
    }
}
