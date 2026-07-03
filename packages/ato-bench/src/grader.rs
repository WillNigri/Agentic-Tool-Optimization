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

/// Version tag for the functional grading measurement. Recorded on the harness
/// config (and therefore in its hash) whenever functional problems are graded.
/// Bump this tag for ANY change that can move a functional score: edits to
/// `FUNCTIONAL_PREAMBLE` / `FUNCTIONAL_DRIVER_TEMPLATE` (enforced by the
/// `driver_text_is_pinned_to_version` test) AND semantic changes to the
/// functional branch of `grade_problem` or to `ComparisonMode::Json`'s
/// equality rules (reviewer-enforced — text pins can't see semantics).
///
/// v2 (war-room R2): upstream-parity preamble (full LCB import block +
/// sys.setrecursionlimit(50000)), sentinel-line result output (stray model
/// prints no longer corrupt the answer), numeric-coercing JSON equality.
pub const FUNCTIONAL_DRIVER_VERSION: &str = "ato-bench/functional-driver/v2";

/// Import preamble prepended to functional programs, matching the official
/// LiveCodeBench harness (`lcb_runner/evaluation/testing_util.py`): the full
/// stdlib wildcard block plus `sys.setrecursionlimit(50000)` — recursive
/// DP/DFS at LeetCode scale dies at Python's default limit of 1000, which
/// would systematically unfair-fail exactly the problem class this harness
/// grades. `import json, sys` comes LAST so no wildcard can shadow the names
/// the driver itself needs.
const FUNCTIONAL_PREAMBLE: &str = "\
import sys\n\
sys.setrecursionlimit(50000)\n\
from string import *\n\
from re import *\n\
from datetime import *\n\
from collections import *\n\
from heapq import *\n\
from bisect import *\n\
from copy import *\n\
from math import *\n\
from random import *\n\
from statistics import *\n\
from itertools import *\n\
from functools import *\n\
from operator import *\n\
from io import *\n\
from typing import *\n\
import string, re, datetime, collections, heapq, bisect, copy, math, random, statistics, itertools, functools, operator, io\n\
import json, sys\n";

/// Driver appended after the model's code: reads ONE JSON array of arguments
/// from stdin, invokes `Solution().<func_name>(*args)`, and writes the
/// JSON-encoded return value on a SENTINEL-prefixed final line. The grader
/// compares only the last sentinel line, so a stray debug `print()` in an
/// otherwise-correct solution doesn't corrupt the answer — mirroring the
/// official harness, which compares the in-memory return value and never sees
/// stdout at all. `{{func_name}}` is substituted with a VALIDATED Python
/// identifier (see [`is_python_identifier`]).
const FUNCTIONAL_DRIVER_TEMPLATE: &str = "\n\ndef _ato_bench_main():\n    _args = json.loads(sys.stdin.read())\n    _result = Solution().{{func_name}}(*_args)\n    sys.stdout.write(\"\\nATO_BENCH_RESULT:\" + json.dumps(_result) + \"\\n\")\n\n_ato_bench_main()\n";

/// The sentinel marking the driver's result line in functional-run stdout.
const RESULT_SENTINEL: &str = "ATO_BENCH_RESULT:";

/// Extract the result payload from functional-run stdout: the LAST
/// sentinel-prefixed line wins (the driver writes it after the model's code
/// has finished; a model printing a fake sentinel earlier gains nothing it
/// couldn't get by just returning that value).
fn extract_sentinel_result(stdout: &str) -> Option<&str> {
    stdout
        .lines()
        .rev()
        .find_map(|l| l.trim_start().strip_prefix(RESULT_SENTINEL))
}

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

/// Detect an integer token outside the i64..=u64 range in raw JSON text.
///
/// serde_json's default number model is 64-bit: a wider integer silently
/// degrades to a lossy f64 on parse, which would hand the model corrupted
/// arguments or mis-compare a correct big-integer answer (Python's json is
/// arbitrary-precision; Rust's default is not). Enabling serde_json's
/// `arbitrary_precision` feature would leak into every workspace consumer via
/// feature unification, so instead the harness scans DATASET-CONTROLLED text
/// (args + expected) and refuses loudly — `InvalidProblem`, a dataset-support
/// limit, never a silent wrong measurement. Model OUTPUT is deliberately not
/// scanned: a big-int answer against a 64-bit oracle is simply a WrongAnswer.
fn has_out_of_range_int(raw: &str) -> Option<String> {
    let bytes = raw.as_bytes();
    let mut i = 0;
    let mut in_string = false;
    while i < bytes.len() {
        // Digit runs INSIDE JSON strings are data delivered to the model
        // verbatim (think LeetCode's multiply-strings genre: 200-digit
        // numbers as strings) — only bare number TOKENS go through the lossy
        // 64-bit parse, so only those are scanned.
        if in_string {
            match bytes[i] {
                b'\\' => i += 2, // skip the escaped char (incl. \")
                b'"' => {
                    in_string = false;
                    i += 1;
                }
                _ => i += 1,
            }
            continue;
        }
        if bytes[i] == b'"' {
            in_string = true;
            i += 1;
            continue;
        }
        if bytes[i].is_ascii_digit() || (bytes[i] == b'-' && bytes.get(i + 1).is_some_and(u8::is_ascii_digit)) {
            let start = i;
            if bytes[i] == b'-' {
                i += 1;
            }
            while i < bytes.len() && bytes[i].is_ascii_digit() {
                i += 1;
            }
            // A fraction or exponent makes it a float token — f64 semantics
            // are shared with Python's parser, so those compare consistently.
            let is_float = matches!(bytes.get(i), Some(b'.') | Some(b'e') | Some(b'E'));
            if !is_float {
                let token = &raw[start..i];
                let out_of_range = match token.parse::<i128>() {
                    Ok(v) => v < i64::MIN as i128 || v > u64::MAX as i128,
                    Err(_) => true, // wider than i128 — certainly out of range
                };
                if out_of_range {
                    return Some(token.to_string());
                }
            }
            // Skip the rest of a float token so its exponent digits aren't
            // re-scanned as a fresh integer.
            while i < bytes.len()
                && (bytes[i].is_ascii_digit()
                    || matches!(bytes[i], b'.' | b'e' | b'E' | b'+' | b'-'))
            {
                i += 1;
            }
        } else {
            i += 1;
        }
    }
    None
}

/// Re-encode a functional test's raw input (newline-separated JSON values, one
/// per argument — the LiveCodeBench convention) as a single JSON array for the
/// driver's stdin. A line that is not valid JSON means the problem's oracle is
/// not interpretable → the caller records `InvalidProblem`, never a guess.
fn functional_args_json(input: &str) -> Result<String, String> {
    if let Some(tok) = has_out_of_range_int(input) {
        return Err(format!(
            "arg integer {tok} exceeds the harness's 64-bit range (unsupported)"
        ));
    }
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
    /// Version tag of `extract_code`'s FALLBACK semantics (the regex string
    /// above can't see behavior changes in the fallback tiers). v1 = whole
    /// response when no complete fenced block; v2 adds the unclosed-fence
    /// recovery. Receipts written before this field existed deserialize as
    /// v1 — which is how they were actually graded. Any change to the
    /// fallback behavior bumps this and therefore every harness hash.
    #[serde(default = "extraction_semantics_v1")]
    pub extraction_semantics: String,
    pub comparison: ComparisonMode,
    pub limits: ExecLimits,
}

fn extraction_semantics_v1() -> String {
    "ato-bench/extract/v1".to_string()
}

/// The current extraction semantics — what `extract_code` above implements.
pub const EXTRACTION_SEMANTICS: &str = "ato-bench/extract/v2";

impl Default for GraderConfig {
    fn default() -> Self {
        Self {
            extraction_regex: DEFAULT_EXTRACTION_REGEX.to_string(),
            extraction_semantics: EXTRACTION_SEMANTICS.to_string(),
            comparison: ComparisonMode::default(),
            limits: ExecLimits::default(),
        }
    }
}

/// Extract code from a model response, in three tiers:
///
/// 1. The LAST complete fenced block matched by the regex (models often
///    explain, then give the final program).
/// 2. No complete block, but an OPENING fence line exists → everything after
///    the LAST opening fence. This is the truncated-response recovery: a
///    response that hit the provider's output cap mid-block has an opening
///    ```python but no closing fence; the old whole-response fallback made
///    Python die on the literal fence line — a markdown SyntaxError
///    mis-classified as a Compile failure of code that was never graded. With
///    the recovery, an incomplete program still fails, but at its real
///    truncation point — an honest outcome.
/// 3. No fence at all → the whole trimmed response (many models return raw
///    code). Only a genuinely empty response counts as an extraction failure.
///
/// These SEMANTICS are part of the measurement: any behavior change here must
/// bump `GraderConfig::extraction_semantics` (see `extraction_semantics_v2`).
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
    // Tier 2: unclosed opening fence → take what follows it.
    if let Some(after) = after_last_opening_fence(response) {
        if !after.trim().is_empty() {
            return after.to_string();
        }
    }
    response.trim().to_string()
}

/// Fence-STATE scan: walk the response line by line, toggling in/out of a
/// fenced block on every fence line (bare ``` or ```<lang> — a closing fence
/// is indistinguishable from an opening one by text alone, so state is the
/// only correct discriminator). Returns the text after the last fence ONLY
/// when the scan ends INSIDE an unclosed block — i.e. a genuinely truncated
/// response. A response whose fences all pair up (e.g. a complete ```text
/// block the extraction regex didn't match) returns None and falls through to
/// the whole-response tier, exactly as v1 behaved.
fn after_last_opening_fence(response: &str) -> Option<&str> {
    let mut open_start: Option<usize> = None;
    let mut offset = 0;
    for line in response.split_inclusive('\n') {
        let t = line.trim();
        if let Some(tag) = t.strip_prefix("```") {
            // A fence line is bare ``` or ```<lang>; anything else (e.g. an
            // inline ```code``` mention mid-sentence) is not a block fence.
            if tag.is_empty() || tag.chars().all(|c| c.is_ascii_alphanumeric()) {
                open_start = match open_start {
                    None => Some(offset + line.len()), // opens a block
                    Some(_) => None,                   // closes it
                };
            }
        }
        offset += line.len();
    }
    open_start.map(|start| &response[start..])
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
    grade_problem_subset(problem, response, ctx, cfg, sandbox, None)
}

/// Prompt wrapper for multiple-choice (GPQA-style) problems. The final-line
/// convention is what `extract_mcq_letter` keys on — wrapper and extractor
/// version together; changing either is a new measurement (the wrapper is
/// recorded in HarnessConfig.prompt_wrapper_mcq, inside the harness hash).
pub const PROMPT_WRAPPER_MCQ: &str = "{{problem}}\n\nThink as much as you need, then end your reply with exactly one final line in this format:\nANSWER: <letter>";

/// Extract the chosen letter from an MCQ response: the LAST occurrence of
/// "ANSWER" (case-insensitive) followed by a single A–D letter wins — models
/// often restate the convention before complying, and the final line is the
/// commitment. No fallback scan of bare letters: a response that never uses
/// the instructed format is an Extraction failure, honestly, not a guess.
pub fn extract_mcq_letter(response: &str) -> Option<char> {
    // LINE-anchored (codex R2: "...text discussing ANSWER: C..." must not
    // grade as C): a qualifying line, after stripping markdown decoration
    // (* _ # > backticks) and surrounding whitespace, is exactly
    // ANSWER <sep> <letter> with only trailing punctuation allowed. The
    // LAST qualifying line wins — models often restate the convention
    // before complying. We deliberately do NOT require it to be the final
    // line of the reply (trailing politeness would fail the task on
    // formatting, which measures compliance, not knowledge) — a documented
    // leniency relative to the wrapper's letter.
    let mut found = None;
    for line in response.lines() {
        let cleaned: String = line
            .trim_matches(|c: char| {
                matches!(c, '*' | '_' | '#' | '>' | '`') || c.is_whitespace()
            })
            .to_ascii_uppercase();
        let Some(rest) = cleaned.strip_prefix("ANSWER") else {
            continue;
        };
        let rest = rest.trim_start_matches(|c: char| {
            matches!(c, ':' | ' ' | '\t' | '*' | '(' )
        });
        let mut chars = rest.chars();
        let Some(letter @ 'A'..='D') = chars.next() else {
            continue;
        };
        // everything after the letter must be closing decoration only
        let tail: String = chars.collect();
        if tail
            .trim_end()
            .chars()
            .all(|c| matches!(c, ')' | '.' | '!' | '*' | '_' | '`' | ' ' | '\t'))
        {
            found = Some(letter);
        }
    }
    found
}

/// Grade a multiple-choice problem by answer-key comparison. NO code is
/// executed — there is nothing to sandbox; the report says so explicitly
/// instead of claiming isolation of a run that never happened.
pub fn grade_mcq(problem: &Problem, response: &str, ctx: &RunContext) -> TaskReceipt {
    let started = std::time::Instant::now();
    let key = problem.answer_key.as_deref().unwrap_or("");
    let contamination =
        classify_contamination(problem.release_date.as_deref(), ctx.model_cutoff.as_deref());
    let extracted = extract_mcq_letter(response);
    let (pass, failure_kind) = match extracted {
        None => (false, Some(FailureKind::Extraction)),
        Some(letter) => {
            if key.eq_ignore_ascii_case(&letter.to_string()) {
                (true, None)
            } else {
                (false, Some(FailureKind::WrongAnswer))
            }
        }
    };
    TaskReceipt {
        task_id: problem.id.clone(),
        model: ctx.model.clone(),
        provider: ctx.provider.clone(),
        model_revision: ctx.model_revision.clone(),
        sampling: ctx.sampling.clone(),
        pass,
        tests_total: 1,
        tests_passed: usize::from(pass),
        failure_kind,
        stderr_excerpt: None,
        grader_ms: started.elapsed().as_millis() as u64,
        sandbox: crate::sandbox::SandboxReport {
            backend: "none (mcq answer-key — no code executed)".into(),
            network_isolated: true,
            filesystem_isolated: true,
            resource_limited: true,
            note: Some(
                "answer-key comparison only; isolation flags are vacuously true because \
                 nothing ran"
                    .into(),
            ),
        },
        contamination,
        orchestration: None,
    }
}

/// Grade against only the first `num_tests` tests when `Some` — the
/// orchestration pre-grade path runs a primary answer against the PUBLIC
/// prefix of the test list (`Problem.public_tests`) to compute the verifiable
/// escalation signal, reusing the full pipeline (driver assembly, comparison,
/// InvalidProblem semantics) so the signal can never diverge from real
/// grading. `None` = all tests (normal grading).
pub fn grade_problem_subset(
    problem: &Problem,
    response: &str,
    ctx: &RunContext,
    cfg: &GraderConfig,
    sandbox: &dyn Sandbox,
    num_tests: Option<usize>,
) -> TaskReceipt {
    let start = Instant::now();
    let contamination =
        classify_contamination(problem.release_date.as_deref(), ctx.model_cutoff.as_deref());
    let sandbox_report = sandbox.report();
    let subset: &[crate::problem::TestCase] = match num_tests {
        Some(n) => {
            // The importer guarantees public_tests <= tests.len(); a
            // hand-authored problem violating that would silently use
            // private tests as the escalation signal — catch it in dev.
            debug_assert!(
                n <= problem.tests.len(),
                "num_tests {n} exceeds test count {} for {}",
                problem.tests.len(),
                problem.id
            );
            &problem.tests[..n.min(problem.tests.len())]
        }
        None => &problem.tests,
    };
    let total = subset.len();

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
            // Set by the orchestration execution loop after grading.
            orchestration: None,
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
    for test in subset {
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
            // An expected value with an integer beyond 64-bit range would be
            // lossily compared (see has_out_of_range_int) — refuse loudly.
            if let Some(tok) = has_out_of_range_int(&test.expected) {
                return receipt(
                    false,
                    passed,
                    Some(FailureKind::InvalidProblem),
                    Some(format!(
                        "expected integer {tok} exceeds the harness's 64-bit range (unsupported)"
                    )),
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
                let actual: &str = if problem.is_functional() {
                    match extract_sentinel_result(&out.stdout) {
                        Some(payload) => payload,
                        None => {
                            return receipt(
                                false,
                                passed,
                                Some(FailureKind::WrongAnswer),
                                Some(
                                    "no result line — the program exited without the driver \
                                     emitting a return value"
                                        .into(),
                                ),
                            );
                        }
                    }
                } else {
                    &out.stdout
                };
                if !comparison.matches(actual, &test.expected) {
                    let detail = format!(
                        "expected {:?}, got {:?}",
                        truncate(&test.expected, 200),
                        truncate(actual, 200)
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
    fn unclosed_fence_recovers_code_after_it() {
        // The twice-observed truncation shape: reasoning prose, an opening
        // fence, then code cut off by the provider's output cap — no closing
        // fence. v1 fell back to the whole response and Python died on the
        // fence line; v2 grades the code.
        let resp = "Let me think about this problem.\n\
                    The approach is dynamic programming.\n\
                    ```python\n\
                    n = int(input())\n\
                    print(n * 2)";
        assert_eq!(
            extract_code(resp, DEFAULT_EXTRACTION_REGEX).trim(),
            "n = int(input())\nprint(n * 2)"
        );
    }

    #[test]
    fn unclosed_fence_after_complete_block_still_prefers_complete_block() {
        // Tier 1 (last COMPLETE block) wins over a later unclosed fence — the
        // complete program is the model's last finished answer.
        let resp = "```python\nprint(1)\n```\nBut wait, maybe:\n```python\nprint(2)  # trunc";
        assert_eq!(
            extract_code(resp, DEFAULT_EXTRACTION_REGEX).trim(),
            "print(1)"
        );
    }

    #[test]
    fn unclosed_fence_with_language_tag_and_prose_before() {
        let resp = "Reasoning here with ``` inline mention?\nNo — a real fence:\n```py\nx = 1";
        // The inline mention line ("``` inline mention?") is not a fence
        // (trailing non-alphanumeric text); the ```py line is.
        assert_eq!(extract_code(resp, DEFAULT_EXTRACTION_REGEX).trim(), "x = 1");
    }

    #[test]
    fn complete_non_python_block_does_not_trigger_recovery() {
        // codex R2 finding: a CLOSING bare fence must not read as another
        // "opening". A complete ```text block (unmatched by the extraction
        // regex) with trailing prose ends OUTSIDE any block → tier 2 stays
        // out of it and the whole response falls through, exactly like v1 —
        // never grading just the trailing prose.
        let resp = "```text\nsome table of numbers\n```\ntrailing commentary";
        assert_eq!(
            extract_code(resp, DEFAULT_EXTRACTION_REGEX),
            resp.trim(),
            "paired fences → whole-response fallback, not post-fence text"
        );
        // Known PRE-EXISTING tier-1 quirk (v1-identical, part of the hashed
        // extraction_regex contract): the regex pairs the text block's
        // CLOSING fence with the python block's OPENING fence and captures
        // the prose between them. Tier 2 never runs when the regex matched.
        // Documented here so a future regex change is a deliberate,
        // hash-bumped measurement decision — not an accident.
        let resp2 = "```text\nnotes\n```\nNow the code:\n```python\nprint(9)";
        assert_eq!(
            extract_code(resp2, DEFAULT_EXTRACTION_REGEX).trim(),
            "Now the code:"
        );
        // Without the leading complete block, the truncated tail IS recovered
        // by the tier-2 state scan.
        let resp3 = "Now the code:\n```python\nprint(9)";
        assert_eq!(extract_code(resp3, DEFAULT_EXTRACTION_REGEX).trim(), "print(9)");
    }

    #[test]
    fn extraction_semantics_default_v2_legacy_deserializes_v1() {
        assert_eq!(GraderConfig::default().extraction_semantics, "ato-bench/extract/v2");
        // A config serialized before the field existed reads back as v1 —
        // which is how those receipts were actually graded.
        let legacy = r#"{"extraction_regex":"x","comparison":"trimmed_lines","limits":{"wall_ms":1,"cpu_seconds":1,"stdout_cap":10}}"#;
        let cfg: GraderConfig = serde_json::from_str(legacy).unwrap();
        assert_eq!(cfg.extraction_semantics, "ato-bench/extract/v1");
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
            "ca35c3e7d249c9deb5fcacb83f6ccb5518fd2e5a390783ef768b98d61d0bacf0",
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
    fn out_of_range_ints_are_detected_not_silently_degraded() {
        // In range: fine (i64/u64 bounds inclusive).
        assert!(has_out_of_range_int("[1, 2]\n9223372036854775807").is_none()); // i64::MAX
        assert!(has_out_of_range_int("18446744073709551615").is_none()); // u64::MAX
        assert!(has_out_of_range_int("-9223372036854775808").is_none()); // i64::MIN
        // Out of range: flagged with the offending token.
        assert_eq!(
            has_out_of_range_int("[123456789012345678901234567890]").as_deref(),
            Some("123456789012345678901234567890")
        );
        assert!(has_out_of_range_int("18446744073709551616").is_some()); // u64::MAX + 1
        // Float tokens (fraction/exponent) share f64 semantics with Python —
        // not flagged, including big exponents and digits inside them.
        assert!(has_out_of_range_int("1.2345678901234567890123e10").is_none());
        assert!(has_out_of_range_int("0.99999999999999999999").is_none());
        // Digit runs INSIDE JSON strings are data, not number tokens — the
        // multiply-strings problem genre passes 200-digit numbers as strings
        // and must not be excluded.
        assert!(has_out_of_range_int("\"123456789012345678901234567890\"").is_none());
        assert!(has_out_of_range_int("[\"99999999999999999999\", 5]").is_none());
        // Escaped quote inside a string doesn't end string context.
        assert!(has_out_of_range_int("\"a\\\"12345678901234567890123\"").is_none());
        // ...but a bare big token after a string is still caught.
        assert_eq!(
            has_out_of_range_int("[\"x\", 123456789012345678901234567890]").as_deref(),
            Some("123456789012345678901234567890")
        );
        // Args path surfaces the error:
        assert!(functional_args_json("99999999999999999999999\n1")
            .unwrap_err()
            .contains("64-bit range"));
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

    #[test]
    fn mcq_extractor_takes_last_answer_line() {
        assert_eq!(extract_mcq_letter("ANSWER: B"), Some('B'));
        assert_eq!(extract_mcq_letter("answer:  c"), Some('C'));
        assert_eq!(extract_mcq_letter("**Answer: D**"), Some('D'));
        // restated convention then commitment — last one wins
        assert_eq!(
            extract_mcq_letter("I'll end with ANSWER: <letter>.\n...\nANSWER: A"),
            Some('A')
        );
        // no format compliance = extraction failure, not a guess
        assert_eq!(extract_mcq_letter("The answer is clearly the second choice."), None);
        // codex R2 counterexamples: mid-sentence mentions must not grade
        assert_eq!(
            extract_mcq_letter("My reasoning...\nI refuse to comply with ANSWER: C style requests."),
            None
        );
        // trailing text after a line-anchored commitment is tolerated
        // (documented leniency: formatting noise is not knowledge)
        assert_eq!(extract_mcq_letter("ANSWER: B\nBut I am not sure."), Some('B'));
        // full-line decorated forms still parse
        assert_eq!(extract_mcq_letter("### **ANSWER: (D)**"), Some('D'));
        // letter must be standalone
        assert_eq!(extract_mcq_letter("ANSWER: Because"), None);
        assert_eq!(extract_mcq_letter(""), None);
    }

    #[test]
    fn grade_mcq_pass_wrong_and_extraction() {
        let mut p = crate::problem::Problem {
            id: "gpqa/rec1".into(),
            source: "gpqa".into(),
            language: crate::problem::Language::Python,
            prompt: "q".into(),
            tests: vec![],
            release_date: None,
            answer_key: Some("B".into()),
            func_name: None,
            starter_code: None,
            public_tests: 0,
            metadata: Default::default(),
        };
        let ctx = RunContext {
            model: "m".into(),
            provider: "prov".into(),
            model_revision: None,
            model_cutoff: None,
            sampling: crate::receipt::Sampling::default(),
        };
        let r = grade_mcq(&p, "reasoning...\nANSWER: B", &ctx);
        assert!(r.pass);
        assert_eq!(r.tests_passed, 1);
        assert_eq!(r.failure_kind, None);
        assert!(r.sandbox.backend.contains("no code executed"));

        let r = grade_mcq(&p, "ANSWER: A", &ctx);
        assert!(!r.pass);
        assert_eq!(r.failure_kind, Some(FailureKind::WrongAnswer));

        let r = grade_mcq(&p, "it is B", &ctx);
        assert!(!r.pass);
        assert_eq!(r.failure_kind, Some(FailureKind::Extraction));

        // case-insensitive key compare
        p.answer_key = Some("b".into());
        let r = grade_mcq(&p, "ANSWER: B", &ctx);
        assert!(r.pass);
    }
}
