// Curated suite manifests — a pinned SELECTION of task ids from a dataset
// the operator fetch-and-pins themselves. The manifest carries ids and
// provenance only, never problem text: corpora stay out of this repo, and
// gated datasets' anti-leak terms stay satisfied.
//
// Open-core boundary: the manifest FORMAT, the --suite filter, and the free
// sample manifest are FREE (this repo). ATO-curated full suites are Pro
// content served by ato-cloud (`ato pro suites pull`) with server-side
// gating — the same distribution pattern as the ato-pro binary.

use serde::{Deserialize, Serialize};
use std::path::Path;

use crate::problem::Problem;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SuiteManifest {
    /// Stable suite id, e.g. "ato-lcb-2025q1-sample".
    pub suite: String,
    /// Manifest version — bump when the selection changes.
    pub version: String,
    /// Dataset the ids refer to (e.g. "livecodebench").
    pub dataset_source: String,
    /// Upstream revision the ids were curated against. Advisory: the filter
    /// matches by id; a different revision may rename/remove tasks, which
    /// surfaces as missing ids at apply time.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dataset_revision: Option<String>,
    pub curated_at: String,
    /// Why this selection — the curation is part of the product and it is
    /// auditable, not vibes.
    pub provenance: String,
    pub task_ids: Vec<String>,
}

#[derive(Debug)]
pub struct SuiteApply {
    pub selected: Vec<Problem>,
    /// Manifest ids the dataset did not contain — non-empty means the
    /// operator's pinned file differs from what the suite was curated
    /// against (wrong revision, truncated download).
    pub missing: Vec<String>,
}

pub fn load_suite(path: &Path) -> Result<SuiteManifest, String> {
    let raw = std::fs::read_to_string(path).map_err(|e| e.to_string())?;
    let m: SuiteManifest = serde_json::from_str(&raw).map_err(|e| e.to_string())?;
    if m.task_ids.is_empty() {
        return Err(format!("suite '{}' has an empty task_ids list", m.suite));
    }
    Ok(m)
}

/// Filter imported problems to the manifest's ids, preserving MANIFEST
/// order (the curation order is deliberate — anchors interleaved with
/// discriminative tasks so partial runs stay informative).
pub fn apply_suite(manifest: &SuiteManifest, problems: Vec<Problem>) -> SuiteApply {
    let mut by_id: std::collections::BTreeMap<String, Problem> =
        problems.into_iter().map(|p| (p.id.clone(), p)).collect();
    let mut selected = Vec::with_capacity(manifest.task_ids.len());
    let mut missing = Vec::new();
    for id in &manifest.task_ids {
        match by_id.remove(id) {
            Some(p) => selected.push(p),
            None => missing.push(id.clone()),
        }
    }
    SuiteApply { selected, missing }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::problem::Language;

    fn problem(id: &str) -> Problem {
        Problem {
            id: id.into(),
            source: "livecodebench".into(),
            language: Language::Python,
            prompt: "p".into(),
            tests: vec![],
            release_date: None,
            answer_key: None,
            func_name: None,
            starter_code: None,
            public_tests: 0,
            metadata: Default::default(),
        }
    }

    fn manifest(ids: &[&str]) -> SuiteManifest {
        SuiteManifest {
            suite: "s".into(),
            version: "1".into(),
            dataset_source: "livecodebench".into(),
            dataset_revision: None,
            curated_at: "2026-07-03".into(),
            provenance: "test".into(),
            task_ids: ids.iter().map(|s| s.to_string()).collect(),
        }
    }

    #[test]
    fn apply_filters_and_preserves_manifest_order() {
        let probs = vec![problem("a"), problem("b"), problem("c")];
        let out = apply_suite(&manifest(&["c", "a"]), probs);
        assert_eq!(
            out.selected.iter().map(|p| p.id.as_str()).collect::<Vec<_>>(),
            vec!["c", "a"]
        );
        assert!(out.missing.is_empty());
    }

    #[test]
    fn missing_ids_are_reported_not_silently_dropped() {
        let out = apply_suite(&manifest(&["a", "zz"]), vec![problem("a")]);
        assert_eq!(out.selected.len(), 1);
        assert_eq!(out.missing, vec!["zz".to_string()]);
    }

    #[test]
    fn empty_manifest_rejected_at_load() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("s.json");
        std::fs::write(&p, serde_json::to_vec(&manifest(&[])).unwrap()).unwrap();
        assert!(load_suite(&p).unwrap_err().contains("empty"));
    }
}
