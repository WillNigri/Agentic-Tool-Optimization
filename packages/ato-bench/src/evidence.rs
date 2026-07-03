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

        for scorecard in &self.scorecards {
            let clean = scorecard.clean_pass_rate(crate::stats::Z_95);
            let all = scorecard.pass_rate(crate::stats::Z_95);
            let key = (scorecard.provider.clone(), scorecard.model.clone());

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
                    },
                );
            }
        }

        merged.into_values().collect()
    }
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
