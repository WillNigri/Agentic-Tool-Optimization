use crate::{RunTotals, Scorecard};
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, PartialEq)]
pub struct EvidenceLoad {
    pub groups: Vec<EvidenceGroup>,
    pub skipped: Vec<(PathBuf, String)>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct EvidenceGroup {
    pub dataset_hash: String,
    pub harness_hash: String,
    pub env_hash: String,
    pub scorecards: Vec<Scorecard>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ModelEvidence {
    pub model: String,
    pub provider: String,
    pub clean_passes: u64,
    pub clean_n: u64,
    pub all_passes: u64,
    pub all_n: u64,
    pub receipts: usize,
    pub latest_run_date: String,
    pub totals: Option<RunTotals>,
    /// Distinct training-cutoff dates found across this model's merged
    /// receipts, populated ONLY when they differ (cutoff drift). Receipts
    /// benched under different cutoffs classify different clean subsets —
    /// the merged clean rate mixes denominators and the reader must know.
    /// Receipts with no cutoff at all contribute "(none)". None = no drift.
    pub cutoff_drift: Option<Vec<String>>,
}

pub fn load_receipts(paths: &[PathBuf]) -> EvidenceLoad {
    let mut scorecards = Vec::new();
    let mut skipped = Vec::new();
    // A receipt named twice (e.g. the default store passed again via
    // --receipts) must count ONCE — double-loading would silently double a
    // model's evidence weight. Canonicalized-path dedupe.
    let mut seen: std::collections::BTreeSet<PathBuf> = std::collections::BTreeSet::new();
    let mut load_once =
        |file: &Path, scorecards: &mut Vec<Scorecard>, skipped: &mut Vec<(PathBuf, String)>| {
            let canonical = file.canonicalize().unwrap_or_else(|_| file.to_path_buf());
            if seen.insert(canonical) {
                load_file(file, scorecards, skipped);
            }
        };

    for path in paths {
        if path.is_dir() {
            match read_json_files(path) {
                Ok(files) => {
                    for file in files {
                        load_once(&file, &mut scorecards, &mut skipped);
                    }
                }
                Err(err) => skipped.push((path.clone(), err)),
            }
            continue;
        }

        load_once(path, &mut scorecards, &mut skipped);
    }

    let mut grouped: BTreeMap<(String, String, String), Vec<Scorecard>> = BTreeMap::new();
    for scorecard in scorecards {
        let key = (
            scorecard.dataset_hash(),
            scorecard.harness_hash(),
            scorecard.env_hash(),
        );
        grouped.entry(key).or_default().push(scorecard);
    }

    let groups = grouped
        .into_iter()
        .map(|((dataset_hash, harness_hash, env_hash), scorecards)| EvidenceGroup {
            dataset_hash,
            harness_hash,
            env_hash,
            scorecards,
        })
        .collect();

    EvidenceLoad { groups, skipped }
}

impl EvidenceGroup {
    pub fn model_evidence(&self) -> Vec<ModelEvidence> {
        let mut merged: BTreeMap<(String, String), ModelEvidence> = BTreeMap::new();
        let mut cutoffs_seen: BTreeMap<(String, String), std::collections::BTreeSet<String>> =
            BTreeMap::new();

        for scorecard in &self.scorecards {
            let clean = scorecard.clean_pass_rate(crate::stats::Z_95);
            let all = scorecard.pass_rate(crate::stats::Z_95);
            let key = (scorecard.provider.clone(), scorecard.model.clone());
            cutoffs_seen.entry(key.clone()).or_default().insert(
                scorecard
                    .model_cutoff
                    .as_ref()
                    .map(|c| c.cutoff.clone())
                    .unwrap_or_else(|| "(none)".to_string()),
            );

            if let Some(existing) = merged.get_mut(&key) {
                existing.clean_passes += clean.passes;
                existing.clean_n += clean.n;
                existing.all_passes += all.passes;
                existing.all_n += all.n;
                existing.receipts += 1;
                if scorecard.dataset.run_date > existing.latest_run_date {
                    existing.latest_run_date = scorecard.dataset.run_date.clone();
                }
                existing.totals = match (existing.totals.take(), scorecard.totals.as_ref()) {
                    (Some(left), Some(right)) => Some(RunTotals {
                        cost_usd: left.cost_usd + right.cost_usd,
                        dispatch_ms: left.dispatch_ms + right.dispatch_ms,
                        tokens_in: left.tokens_in + right.tokens_in,
                        tokens_out: left.tokens_out + right.tokens_out,
                        dispatch_errors: left.dispatch_errors + right.dispatch_errors,
                    }),
                    _ => None,
                };
            } else {
                merged.insert(
                    key,
                    ModelEvidence {
                        model: scorecard.model.clone(),
                        provider: scorecard.provider.clone(),
                        clean_passes: clean.passes,
                        clean_n: clean.n,
                        all_passes: all.passes,
                        all_n: all.n,
                        receipts: 1,
                        latest_run_date: scorecard.dataset.run_date.clone(),
                        totals: scorecard.totals.clone(),
                        cutoff_drift: None,
                    },
                );
            }
        }

        for (key, ev) in merged.iter_mut() {
            if let Some(set) = cutoffs_seen.get(key) {
                if set.len() > 1 {
                    ev.cutoff_drift = Some(set.iter().cloned().collect());
                }
            }
        }
        merged.into_values().collect()
    }

    /// Paired comparison of two models over the tasks BOTH attempted in this
    /// group (route v2). Pairing is what makes small-n ranking honest: each
    /// common task contributes one of {both pass, both fail, A-only, B-only},
    /// and only the discordant cells rank.
    ///
    /// Basis mirrors `candidate_from`'s headline rule per model: if a model
    /// has any contamination-clean task, only its Clean tasks are
    /// pair-eligible; otherwise all scorable tasks are. A task pairs only
    /// when eligible for BOTH models.
    ///
    /// A task seen more than once for one model with CONFLICTING outcomes
    /// (repeat runs disagree) is dropped from pairing entirely — a flaky
    /// measurement can't anchor a paired claim. Duplicates that agree
    /// collapse to one observation.
    ///
    /// Returns None when either model is absent or no tasks pair.
    pub fn paired_comparison(
        &self,
        provider_a: &str,
        model_a: &str,
        provider_b: &str,
        model_b: &str,
    ) -> Option<PairedComparison> {
        let outcomes = |provider: &str, model: &str| -> Option<BTreeMap<String, bool>> {
            let mine: Vec<&crate::receipt::TaskReceipt> = self
                .scorecards
                .iter()
                .filter(|s| s.provider == provider && s.model == model)
                .flat_map(|s| s.receipts.iter())
                .filter(|r| r.is_scorable())
                .collect();
            if mine.is_empty() {
                return None;
            }
            let has_clean = mine
                .iter()
                .any(|r| matches!(r.contamination, crate::receipt::ContaminationFlag::Clean));
            let mut map: BTreeMap<String, Option<bool>> = BTreeMap::new();
            for r in mine {
                if has_clean
                    && !matches!(r.contamination, crate::receipt::ContaminationFlag::Clean)
                {
                    continue;
                }
                map.entry(r.task_id.clone())
                    .and_modify(|prev| {
                        if *prev != Some(r.pass) {
                            *prev = None; // conflicting repeat — poison the task
                        }
                    })
                    .or_insert(Some(r.pass));
            }
            Some(
                map.into_iter()
                    .filter_map(|(k, v)| v.map(|pass| (k, pass)))
                    .collect(),
            )
        };
        let a = outcomes(provider_a, model_a)?;
        let b = outcomes(provider_b, model_b)?;
        let mut common = 0u64;
        let mut a_only = 0u64;
        let mut b_only = 0u64;
        for (task, a_pass) in &a {
            let Some(b_pass) = b.get(task) else { continue };
            common += 1;
            match (a_pass, b_pass) {
                (true, false) => a_only += 1,
                (false, true) => b_only += 1,
                _ => {}
            }
        }
        (common > 0).then(|| PairedComparison {
            common_tasks: common,
            a_only_wins: a_only,
            b_only_wins: b_only,
            p_value: crate::stats::mcnemar_exact_p(a_only, b_only),
        })
    }
}

/// Result of `EvidenceGroup::paired_comparison` — the discordant cells and
/// the exact McNemar p. Deliberately provider/model-agnostic: the caller
/// knows which side is A.
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub struct PairedComparison {
    pub common_tasks: u64,
    pub a_only_wins: u64,
    pub b_only_wins: u64,
    pub p_value: f64,
}

fn read_json_files(path: &Path) -> Result<Vec<PathBuf>, String> {
    let entries = fs::read_dir(path).map_err(|e| e.to_string())?;
    let mut files = Vec::new();
    for entry in entries {
        let entry = entry.map_err(|e| e.to_string())?;
        let entry_path = entry.path();
        if entry.file_type().map_err(|e| e.to_string())?.is_file()
            && entry_path.extension().is_some_and(|ext| ext == "json")
        {
            files.push(entry_path);
        }
    }
    files.sort();
    Ok(files)
}

fn load_file(path: &Path, scorecards: &mut Vec<Scorecard>, skipped: &mut Vec<(PathBuf, String)>) {
    match parse_scorecards(path) {
        Ok(mut parsed) => scorecards.append(&mut parsed),
        Err(err) => skipped.push((path.to_path_buf(), err)),
    }
}

fn parse_scorecards(path: &Path) -> Result<Vec<Scorecard>, String> {
    let raw = fs::read_to_string(path).map_err(|e| e.to_string())?;
    serde_json::from_str::<Scorecard>(&raw)
        .map(|scorecard| vec![scorecard])
        .or_else(|single_err| {
            serde_json::from_str::<Vec<Scorecard>>(&raw)
                .map_err(|vec_err| format!("failed as Scorecard ({single_err}); failed as Vec<Scorecard> ({vec_err})"))
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::receipt::{ContaminationFlag, DatasetSnapshot, ExecEnv, FailureKind, HarnessConfig, Sampling, TaskReceipt};
    use crate::sandbox::SandboxReport;
    use tempfile::tempdir;

    fn sandbox_report() -> SandboxReport {
        SandboxReport {
            backend: "seatbelt".into(),
            network_isolated: true,
            filesystem_isolated: true,
            resource_limited: true,
            note: None,
        }
    }

    fn receipt(id: &str, pass: bool, contamination: ContaminationFlag) -> TaskReceipt {
        TaskReceipt {
            task_id: id.into(),
            model: "model-a".into(),
            provider: "provider-a".into(),
            model_revision: None,
            sampling: Sampling::default(),
            pass,
            tests_total: 2,
            tests_passed: if pass { 2 } else { 1 },
            failure_kind: if pass {
                None
            } else {
                Some(FailureKind::WrongAnswer)
            },
            stderr_excerpt: None,
            grader_ms: 5,
            sandbox: sandbox_report(),
            contamination,
            orchestration: None,
        }
    }

    fn scorecard(model: &str, provider: &str, run_date: &str, dataset_source: &str) -> Scorecard {
        Scorecard {
            model: model.into(),
            provider: provider.into(),
            dataset: DatasetSnapshot {
                source: dataset_source.into(),
                version_tag: None,
                revision: None,
                task_ids: vec!["a".into(), "b".into()],
                run_date: run_date.into(),
            },
            harness: HarnessConfig {
                system_prompt: None,
                prompt_wrapper: "{{problem}}".into(),
                prompt_wrapper_functional: None,
                prompt_wrapper_mcq: None,
                functional_driver: None,
                stop_tokens: vec![],
                sampling: Sampling::default(),
                grader: crate::grader::GraderConfig::default(),
            },
            env: ExecEnv {
                os: "macos".into(),
                arch: "aarch64".into(),
                sandbox_backend: "seatbelt".into(),
                runtime_version: "Python 3.14.2".into(),
            },
            model_cutoff: None,
            suite: None,
            totals: None,
            receipts: vec![
                receipt("a", true, ContaminationFlag::Clean),
                receipt("b", false, ContaminationFlag::Clean),
                receipt("c", true, ContaminationFlag::Unknown),
            ],
        }
    }

    fn write_json(path: &Path, value: &impl serde::Serialize) {
        fs::write(path, serde_json::to_vec(value).unwrap()).unwrap();
    }

    fn scorecard_with_receipts(model: &str, receipts: Vec<TaskReceipt>) -> Scorecard {
        let mut s = scorecard(model, "provider-a", "2026-07-03", "lcb");
        s.receipts = receipts;
        s
    }

    fn group_of(scorecards: Vec<Scorecard>) -> EvidenceGroup {
        EvidenceGroup {
            dataset_hash: "d".into(),
            harness_hash: "h".into(),
            env_hash: "e".into(),
            scorecards,
        }
    }

    #[test]
    fn paired_comparison_counts_discordants_on_common_tasks() {
        let a = scorecard_with_receipts(
            "model-a",
            vec![
                receipt("t1", true, ContaminationFlag::Clean),
                receipt("t2", true, ContaminationFlag::Clean),
                receipt("t3", false, ContaminationFlag::Clean),
                receipt("t4", true, ContaminationFlag::Clean), // b has no t4 — unpaired
            ],
        );
        let b = scorecard_with_receipts(
            "model-b",
            vec![
                receipt("t1", true, ContaminationFlag::Clean),  // concordant pass
                receipt("t2", false, ContaminationFlag::Clean), // A-only win
                receipt("t3", false, ContaminationFlag::Clean), // concordant fail
                receipt("t5", true, ContaminationFlag::Clean),  // a has no t5 — unpaired
            ],
        );
        let g = group_of(vec![a, b]);
        let p = g
            .paired_comparison("provider-a", "model-a", "provider-a", "model-b")
            .unwrap();
        assert_eq!(p.common_tasks, 3);
        assert_eq!(p.a_only_wins, 1);
        assert_eq!(p.b_only_wins, 0);
        assert!((p.p_value - 1.0).abs() < 1e-12); // 1 discordant: 2*(1/2) = 1.0
    }

    #[test]
    fn paired_comparison_respects_per_model_clean_basis() {
        // model-a has clean tasks -> only Clean tasks pair for it; t9 is
        // Unknown for a, so it never pairs even though b would accept it.
        let a = scorecard_with_receipts(
            "model-a",
            vec![
                receipt("t1", true, ContaminationFlag::Clean),
                receipt("t9", true, ContaminationFlag::Unknown),
            ],
        );
        // model-b has NO clean tasks -> all-scorable basis, everything eligible.
        let b = scorecard_with_receipts(
            "model-b",
            vec![
                receipt("t1", false, ContaminationFlag::Unknown),
                receipt("t9", false, ContaminationFlag::Unknown),
            ],
        );
        let g = group_of(vec![a, b]);
        let p = g
            .paired_comparison("provider-a", "model-a", "provider-a", "model-b")
            .unwrap();
        assert_eq!(p.common_tasks, 1);
        assert_eq!(p.a_only_wins, 1);
    }

    #[test]
    fn paired_comparison_drops_conflicting_repeats() {
        // t1 appears twice for model-a with conflicting outcomes -> poisoned.
        let a = scorecard_with_receipts(
            "model-a",
            vec![
                receipt("t1", true, ContaminationFlag::Clean),
                receipt("t1", false, ContaminationFlag::Clean),
                receipt("t2", true, ContaminationFlag::Clean),
            ],
        );
        let b = scorecard_with_receipts(
            "model-b",
            vec![
                receipt("t1", false, ContaminationFlag::Clean),
                receipt("t2", false, ContaminationFlag::Clean),
            ],
        );
        let g = group_of(vec![a, b]);
        let p = g
            .paired_comparison("provider-a", "model-a", "provider-a", "model-b")
            .unwrap();
        assert_eq!(p.common_tasks, 1); // only t2
        assert_eq!(p.a_only_wins, 1);
    }

    #[test]
    fn cutoff_drift_detected_across_merged_receipts() {
        use crate::scorecard::{CutoffOrigin, ModelCutoffInfo};
        let cutoff = |date: &str| {
            Some(ModelCutoffInfo {
                cutoff: date.into(),
                kind: "training_data".into(),
                source: "https://vendor.example/cutoffs".into(),
                origin: CutoffOrigin::Registry,
            })
        };
        let mut a1 = scorecard("model-a", "provider-a", "2026-07-01", "lcb");
        a1.model_cutoff = cutoff("2025-01");
        let mut a2 = scorecard("model-a", "provider-a", "2026-07-03", "lcb");
        a2.model_cutoff = cutoff("2025-03"); // registry updated between runs
        // model-b: same cutoff twice -> no drift
        let mut b1 = scorecard("model-b", "provider-a", "2026-07-01", "lcb");
        b1.model_cutoff = cutoff("2025-01");
        let mut b2 = scorecard("model-b", "provider-a", "2026-07-03", "lcb");
        b2.model_cutoff = cutoff("2025-01");
        // model-c: cutoff appears mid-history (None then Some) -> drift too
        let c1 = scorecard("model-c", "provider-a", "2026-07-01", "lcb");
        let mut c2 = scorecard("model-c", "provider-a", "2026-07-03", "lcb");
        c2.model_cutoff = cutoff("2025-01");

        let g = group_of(vec![a1, a2, b1, b2, c1, c2]);
        let evidence = g.model_evidence();
        let by_model = |m: &str| evidence.iter().find(|e| e.model == m).unwrap().clone();
        assert_eq!(
            by_model("model-a").cutoff_drift,
            Some(vec!["2025-01".to_string(), "2025-03".to_string()])
        );
        assert_eq!(by_model("model-b").cutoff_drift, None);
        assert_eq!(
            by_model("model-c").cutoff_drift,
            Some(vec!["(none)".to_string(), "2025-01".to_string()])
        );
    }

    #[test]
    fn paired_comparison_none_for_missing_model_or_no_overlap() {
        let a = scorecard_with_receipts("model-a", vec![receipt("t1", true, ContaminationFlag::Clean)]);
        let b = scorecard_with_receipts("model-b", vec![receipt("t2", true, ContaminationFlag::Clean)]);
        let g = group_of(vec![a, b]);
        assert!(g
            .paired_comparison("provider-a", "model-a", "provider-a", "model-x")
            .is_none());
        assert!(g
            .paired_comparison("provider-a", "model-a", "provider-a", "model-b")
            .is_none());
    }

    #[test]
    fn two_groups_do_not_mix() {
        let dir = tempdir().unwrap();
        write_json(
            &dir.path().join("one.json"),
            &scorecard("model-a", "provider-a", "2026-07-01", "dataset-one"),
        );
        write_json(
            &dir.path().join("two.json"),
            &scorecard("model-b", "provider-a", "2026-07-02", "dataset-two"),
        );

        let loaded = load_receipts(&[dir.path().to_path_buf()]);

        assert_eq!(loaded.groups.len(), 2);
        assert!(loaded.skipped.is_empty());
        assert!(loaded.groups.iter().all(|group| group.scorecards.len() == 1));
    }

    #[test]
    fn same_model_two_receipt_merge_sums_passes_n_and_totals() {
        let dir = tempdir().unwrap();
        let mut first = scorecard("model-a", "provider-a", "2026-07-01", "dataset-one");
        first.totals = Some(RunTotals {
            cost_usd: 0.2,
            dispatch_ms: 100,
            tokens_in: 10,
            tokens_out: 20,
            dispatch_errors: 1,
        });
        let mut second = scorecard("model-a", "provider-a", "2026-07-03", "dataset-one");
        second.receipts = vec![
            receipt("d", true, ContaminationFlag::Clean),
            receipt("e", true, ContaminationFlag::Unknown),
        ];
        second.totals = Some(RunTotals {
            cost_usd: 0.3,
            dispatch_ms: 200,
            tokens_in: 30,
            tokens_out: 40,
            dispatch_errors: 2,
        });

        write_json(&dir.path().join("one.json"), &first);
        write_json(&dir.path().join("two.json"), &second);

        let loaded = load_receipts(&[dir.path().to_path_buf()]);
        let merged = loaded.groups[0].model_evidence();

        assert_eq!(merged.len(), 1);
        assert_eq!(
            merged[0],
            ModelEvidence {
                model: "model-a".into(),
                provider: "provider-a".into(),
                clean_passes: 2,
                clean_n: 3,
                all_passes: 4,
                all_n: 5,
                receipts: 2,
                latest_run_date: "2026-07-03".into(),
                cutoff_drift: None,
                totals: Some(RunTotals {
                    cost_usd: 0.5,
                    dispatch_ms: 300,
                    tokens_in: 40,
                    tokens_out: 60,
                    dispatch_errors: 3,
                }),
            }
        );
    }

    #[test]
    fn totals_become_none_if_any_receipt_lacks_them() {
        let dir = tempdir().unwrap();
        let mut with_totals = scorecard("model-a", "provider-a", "2026-07-01", "dataset-one");
        with_totals.totals = Some(RunTotals {
            cost_usd: 0.2,
            dispatch_ms: 100,
            tokens_in: 10,
            tokens_out: 20,
            dispatch_errors: 1,
        });
        let without_totals = scorecard("model-a", "provider-a", "2026-07-02", "dataset-one");

        write_json(&dir.path().join("one.json"), &with_totals);
        write_json(&dir.path().join("two.json"), &without_totals);

        let loaded = load_receipts(&[dir.path().to_path_buf()]);
        let merged = loaded.groups[0].model_evidence();

        assert_eq!(merged.len(), 1);
        assert!(merged[0].totals.is_none());
    }

    #[test]
    fn malformed_file_is_counted_as_skipped() {
        let dir = tempdir().unwrap();
        fs::write(dir.path().join("bad.json"), b"{not-json").unwrap();

        let loaded = load_receipts(&[dir.path().to_path_buf()]);

        assert!(loaded.groups.is_empty());
        assert_eq!(loaded.skipped.len(), 1);
        assert_eq!(loaded.skipped[0].0, dir.path().join("bad.json"));
    }

    #[test]
    fn vec_scorecard_file_form_loads() {
        let dir = tempdir().unwrap();
        let one = scorecard("model-a", "provider-a", "2026-07-01", "dataset-one");
        let two = scorecard("model-b", "provider-b", "2026-07-02", "dataset-one");
        write_json(&dir.path().join("batch.json"), &vec![one, two]);

        let loaded = load_receipts(&[dir.path().join("batch.json")]);

        assert_eq!(loaded.groups.len(), 1);
        assert!(loaded.skipped.is_empty());
        assert_eq!(loaded.groups[0].scorecards.len(), 2);
    }
}
