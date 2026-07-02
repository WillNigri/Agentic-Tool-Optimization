// The verifiable code-execution grader.
//
// This is the headline metric: pass/fail by RUNNING the code, not by asking a
// judge model whether it looks right. Given a model response, the grader
// extracts the code, runs it in the sandbox once per test case (input on stdin),
// and compares stdout to the expected output. A problem passes only if every
// test passes — the standard LiveCodeBench semantics — and we short-circuit on
// the first failure both for speed and to record what broke first.
//
// llm-judge grading (for suites with no executable oracle) lives in the
// methodology runner and its scorecards are labelled "judged, not verified".
// This grader is the "verified" path.

use crate::problem::{ComparisonMode, Problem};
use crate::receipt::{classify_contamination, FailureKind, RunContext, TaskReceipt};
use crate::sandbox::{ExecLimits, Sandbox};
use serde::{Deserialize, Serialize};
use std::time::Instant;

/// Default fenced-code extraction: capture the body of a ```python / ``` block.
/// This exact string is part of the harness-config hash — changing it changes
/// the measurement.
pub const DEFAULT_EXTRACTION_REGEX: &str = r"(?s)```(?:python|py)?\s*?\n(.*?)```";

const STDERR_EXCERPT_CAP: usize = 2_000;

/// Version tag for the functional driver + preamble below. Recorded on the
/// harness config (and therefore in its hash) whenever functional problems are
/// graded. ANY edit to `FUNCTIONAL_PREAMBLE` or `FUNCTIONAL_DRIVER_TEMPLATE`
/// changes the measurement and MUST bump this tag — the
/// `driver_text_is_pinned_to_version` test enforces that.
pub const FUNCTIONAL_DRIVER_VERSION: &str = "ato-bench/functional-driver/v1";

/// Import preamble prepended to functional programs, mirroring the standard
/// LiveCodeBench harness convention so a missing `from typing import List`
/// (LeetCode starter stubs assume it) doesn't count against the model.
/// `import json, sys` comes LAST so no wildcard import can shadow them.
const FUNCTIONAL_PREAMBLE: &str = "import math\nfrom typing import *\nfrom collections import *\nfrom itertools import *\nfrom functools import *\nfrom heapq import *\nfrom bisect import *\nimport json, sys\n";

/// Driver appended after the model's code: reads ONE JSON array of arguments
/// from stdin, invokes `Solution().<func_name>(*args)`, prints the JSON-encoded
/// return value. `{{func_name}}` is substituted with a VALIDATED Python
/// identifier (see [`is_python_identifier`]).
const FUNCTIONAL_DRIVER_TEMPLATE: &str = "\n\ndef _ato_bench_main():\n    _args = json.loads(sys.stdin.read())\n    _result = Solution().{{func_name}}(*_args)\n    print(json.dumps(_result))\n\n_ato_bench_main()\n";

/// Strict ASCII Python-identifier check for `func_name` before it is spliced
/// into the driver source. The dataset is pinned-but-downloaded data; a
/// non-identifier func_name is a malformed problem (and would otherwise be a
/// source-injection vector into the driver, sandboxed or not).
fn is_python_identifier(s: &str) -> bool {
    let mut chars = s.chars();
    match chars.next() {
        Some(c) if c.is_ascii_alphabetic() || c == '_' => {}
        _ => return false,
    }
    chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

/// Re-encode a functional test's raw input (newline-separated JSON values, one
/// per argument — the LiveCodeBench convention) as a single JSON array for the
/// driver's stdin. A line that is not valid JSON means the problem's oracle is
/// not interpretable → the caller records `InvalidProblem`, never a guess.
fn functional_args_json(input: &str) -> Result<String, String> {
    let mut args: Vec<serde_json::Value> = Vec::new();
    for (i, line) in input.lines().enumerate() {
        let t = line.trim();
        if t.is_empty() {
            continue;
        }
        match serde_json::from_str::<serde_json::Value>(t) {
            Ok(v) => args.push(v),
            Err(e) => return Err(format!("arg line {} is not valid JSON: {e}", i + 1)),
        }
    }
    serde_json::to_string(&serde_json::Value::Array(args)).map_err(|e| e.to_string())
}

/// The grader knobs that affect the score. Embedded in `HarnessConfig` and
/// hashed, so two scorecards are only comparable when these match.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GraderConfig {
    /// Regex whose first capture group is the code to run.
    pub extraction_regex: String,
    pub comparison: ComparisonMode,
    pub limits: ExecLimits,
}

impl Default for GraderConfig {
    fn default() -> Self {
        Self {
            extraction_regex: DEFAULT_EXTRACTION_REGEX.to_string(),
            comparison: ComparisonMode::default(),
            limits: ExecLimits::default(),
        }
    }
}

/// Extract code from a model response. Uses the LAST fenced block matched by the
/// regex (models often explain, then give the final program). Falls back to the
/// whole trimmed response when no fence is present — many models return raw code
/// — so only a genuinely empty response counts as an extraction failure.
pub fn extract_code(response: &str, extraction_regex: &str) -> String {
    if let Ok(re) = regex::Regex::new(extraction_regex) {
        if let Some(code) = re
            .captures_iter(response)
            .last()
            .and_then(|c| c.get(1))
            .map(|m| m.as_str().to_string())
        {
            if !code.trim().is_empty() {
                return code;
            }
        }
    }
    response.trim().to_string()
}

/// Truncate to at most `max` bytes without splitting a UTF-8 char. stderr from
/// arbitrary model code can contain multibyte text, so naive `&s[..max]` would
/// panic.
fn safe_trunc(s: &str, max: usize) -> &str {
    if s.len() <= max {
        return s;
    }
    let mut end = max;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    &s[..end]
}

fn excerpt(s: &str) -> Option<String> {
    let t = s.trim();
    if t.is_empty() {
        None
    } else if t.len() <= STDERR_EXCERPT_CAP {
        Some(t.to_string())
    } else {
        Some(format!("{}…", safe_trunc(t, STDERR_EXCERPT_CAP)))
    }
}

/// Grade one problem against one model response, producing an immutable receipt.
/// Does NOT call the model — the response is supplied by the dispatch layer, so
/// this stays a pure verifiable grader.
pub fn grade_problem(
    problem: &Problem,
    response: &str,
    ctx: &RunContext,
    cfg: &GraderConfig,
    sandbox: &dyn Sandbox,
) -> TaskReceipt {
    let start = Instant::now();
    let contamination =
        classify_contamination(problem.release_date.as_deref(), ctx.model_cutoff.as_deref());
    let sandbox_report = sandbox.report();
    let total = problem.tests.len();

    let receipt = |pass: bool,
                   passed: usize,
                   failure_kind: Option<FailureKind>,
                   stderr_excerpt: Option<String>|
     -> TaskReceipt {
        TaskReceipt {
            task_id: problem.id.clone(),
            model: ctx.model.clone(),
            provider: ctx.provider.clone(),
            model_revision: ctx.model_revision.clone(),
            sampling: ctx.sampling.clone(),
            pass,
            tests_total: total,
            tests_passed: passed,
            failure_kind,
            stderr_excerpt,
            grader_ms: start.elapsed().as_millis() as u64,
            sandbox: sandbox_report.clone(),
            contamination: contamination.clone(),
        }
    };

    let code = extract_code(response, &cfg.extraction_regex);
    if code.trim().is_empty() {
        return receipt(false, 0, Some(FailureKind::Extraction), None);
    }
    if total == 0 {
        // No oracle to verify against — a dataset/importer defect, not a model
        // failure. Labelled distinctly so it doesn't blame the model or pollute
        // the pass-rate denominator.
        return receipt(
            false,
            0,
            Some(FailureKind::InvalidProblem),
            Some("problem has no test cases".into()),
        );
    }

    // Functional problems run through the driver harness: preamble + model
    // code + a driver that reads a JSON array of args from stdin and prints
    // the JSON-encoded return value. Output is compared as JSON VALUES.
    let (program, comparison) = if problem.is_functional() {
        let func_name = problem.func_name.as_deref().unwrap_or_default();
        if !is_python_identifier(func_name) {
            // Malformed dataset entry — and, unvalidated, a source-injection
            // vector into the driver.
            return receipt(
                false,
                0,
                Some(FailureKind::InvalidProblem),
                Some(format!("func_name {func_name:?} is not a Python identifier")),
            );
        }
        let driver = FUNCTIONAL_DRIVER_TEMPLATE.replace("{{func_name}}", func_name);
        (
            format!("{FUNCTIONAL_PREAMBLE}\n{code}\n{driver}"),
            crate::problem::ComparisonMode::Json,
        )
    } else {
        (code, cfg.comparison)
    };

    let mut passed = 0usize;
    for test in &problem.tests {
        let stdin_payload = if problem.is_functional() {
            // A functional oracle is BY CONTRACT a JSON-encoded return value.
            // A non-JSON expected is a dataset defect — flag it instead of
            // letting ComparisonMode::Json's generic TrimmedLines fallback
            // quietly grade under looser text semantics (cso hardening).
            if serde_json::from_str::<serde_json::Value>(test.expected.trim()).is_err() {
                return receipt(
                    false,
                    passed,
                    Some(FailureKind::InvalidProblem),
                    Some("functional expected output is not valid JSON".into()),
                );
            }
            match functional_args_json(&test.input) {
                Ok(json) => json,
                Err(e) => {
                    // The test's arguments aren't interpretable — dataset
                    // defect, not a model outcome.
                    return receipt(false, passed, Some(FailureKind::InvalidProblem), Some(e));
                }
            }
        } else {
            test.input.clone()
        };
        match sandbox.run(&program, &stdin_payload, problem.language, &cfg.limits) {
            Ok(out) => {
                if out.timed_out {
                    return receipt(
                        false,
                        passed,
                        Some(FailureKind::Timeout),
                        excerpt(&out.stderr),
                    );
                }
                if out.exit_code != Some(0) {
                    let kind = if out.stderr.contains("SyntaxError")
                        || out.stderr.contains("IndentationError")
                    {
                        FailureKind::Compile
                    } else {
                        FailureKind::Runtime
                    };
                    return receipt(false, passed, Some(kind), excerpt(&out.stderr));
                }
                if out.stdout_truncated {
                    // Output exceeded the capture cap; we can't verify a
                    // truncated stream against full expected output. Surface it
                    // rather than laundering a truncated-mismatch into a plain
                    // WrongAnswer with no signal that size, not logic, was why.
                    return receipt(
                        false,
                        passed,
                        Some(FailureKind::WrongAnswer),
                        Some("stdout exceeded capture cap; output too large to verify".into()),
                    );
                }
                if !comparison.matches(&out.stdout, &test.expected) {
                    let detail = format!(
                        "expected {:?}, got {:?}",
                        truncate(&test.expected, 200),
                        truncate(&out.stdout, 200)
                    );
                    return receipt(false, passed, Some(FailureKind::WrongAnswer), Some(detail));
                }
                passed += 1;
            }
            Err(e) => {
                return receipt(
                    false,
                    passed,
                    Some(FailureKind::Sandbox),
                    Some(e.to_string()),
                );
            }
        }
    }

    receipt(true, passed, None, None)
}

fn truncate(s: &str, n: usize) -> String {
    if s.len() <= n {
        s.to_string()
    } else {
        format!("{}…", safe_trunc(s, n))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extracts_last_fenced_python_block() {
        let resp = "Here's a first idea:\n```python\nprint(1)\n```\nActually, use:\n```python\nprint(2)\n```";
        assert_eq!(
            extract_code(resp, DEFAULT_EXTRACTION_REGEX).trim(),
            "print(2)"
        );
    }

    #[test]
    fn falls_back_to_whole_response_without_fence() {
        let resp = "print(42)";
        assert_eq!(extract_code(resp, DEFAULT_EXTRACTION_REGEX), "print(42)");
    }

    #[test]
    fn empty_response_extracts_empty() {
        assert_eq!(extract_code("   \n  ", DEFAULT_EXTRACTION_REGEX), "");
    }

    #[test]
    fn driver_text_is_pinned_to_version() {
        // Editing the preamble or driver template changes the measurement, so
        // it must come with a FUNCTIONAL_DRIVER_VERSION bump. If this test
        // fails: bump the version AND update this pinned hash together.
        let pinned = crate::receipt::stable_hash(&(
            FUNCTIONAL_DRIVER_VERSION,
            FUNCTIONAL_PREAMBLE,
            FUNCTIONAL_DRIVER_TEMPLATE,
        ));
        assert_eq!(
            pinned,
            "a0bb248551a1b75839193832450ad82519c5e7005ffb65e0944fb7f3a0209b22",
            "driver/preamble text changed — bump FUNCTIONAL_DRIVER_VERSION and re-pin"
        );
    }

    #[test]
    fn python_identifier_validation_is_strict() {
        assert!(is_python_identifier("countSeniors"));
        assert!(is_python_identifier("_f2"));
        assert!(!is_python_identifier(""));
        assert!(!is_python_identifier("2fast"));
        assert!(!is_python_identifier("f(); import os #"));
        assert!(!is_python_identifier("naïve")); // non-ASCII rejected
    }

    #[test]
    fn functional_args_reencode_as_one_json_array() {
        // The real LCB multi-arg convention: one JSON value per line.
        assert_eq!(
            functional_args_json("[12, 9]\n1").unwrap(),
            "[[12,9],1]"
        );
        assert_eq!(
            functional_args_json("\"leetscode\"\n[\"leet\", \"code\"]").unwrap(),
            "[\"leetscode\",[\"leet\",\"code\"]]"
        );
        // Blank lines are skipped, not empty args.
        assert_eq!(functional_args_json("1\n\n2\n").unwrap(), "[1,2]");
        // Non-JSON arg line is an error (→ InvalidProblem upstream).
        assert!(functional_args_json("[1,2]\nnot json").is_err());
    }

    #[test]
    fn safe_trunc_never_splits_a_multibyte_char() {
        // "é" is 2 bytes; truncating at an odd byte must floor to a boundary,
        // not panic.
        let s = "aééééé";
        for max in 0..s.len() {
            let t = safe_trunc(s, max);
            assert!(s.starts_with(t));
            assert!(t.len() <= max);
        }
        // Emoji (4 bytes) at a cap that lands mid-char.
        assert_eq!(safe_trunc("🎯🎯", 3), "");
        assert_eq!(safe_trunc("🎯🎯", 5), "🎯");
    }
}
