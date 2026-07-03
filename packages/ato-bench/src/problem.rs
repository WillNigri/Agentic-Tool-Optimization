// The code-generation problem schema.
//
// A `Problem` is language-agnostic at the statement level: a natural-language
// prompt plus a set of stdin→stdout test cases. The model generates a complete
// program; the grader runs it once per test case (program on disk, test input
// piped to stdin) and compares stdout to `expected`. A problem passes only when
// ALL of its tests pass — the standard LiveCodeBench semantics.
//
// This is the shape the LiveCodeBench importer (a later slice) populates from
// the pinned upstream dataset, and the shape the synthetic MIT-clean fixtures
// use. `release_date` drives contamination filtering; it is `None` for
// synthetic problems.

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// Languages the grader can execute. Python only for now; the enum keeps the
/// interpreter invocation in one place so more can be added without touching
/// the sandbox.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Language {
    Python,
}

impl Language {
    /// The argv used to run a program file under this language. Flags favor
    /// isolation and determinism: `-I` isolated mode (ignore env/user site),
    /// `-B` no bytecode writes.
    pub fn run_argv(&self, program_path: &str) -> Vec<String> {
        match self {
            Language::Python => vec![
                "python3".into(),
                "-I".into(),
                "-B".into(),
                program_path.into(),
            ],
        }
    }

    /// File extension for the program artifact.
    pub fn ext(&self) -> &'static str {
        match self {
            Language::Python => "py",
        }
    }
}

/// A single stdin→stdout test case.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TestCase {
    /// Piped to the program's stdin verbatim.
    pub input: String,
    /// Expected stdout, compared under the grader's `ComparisonMode`.
    pub expected: String,
}

/// A benchmark problem.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Problem {
    /// Stable task ID, e.g. "synthetic/sum-two" or an upstream LCB id.
    pub id: String,
    /// Provenance, e.g. "synthetic" or "livecodebench".
    pub source: String,
    pub language: Language,
    /// The natural-language problem statement handed to the model.
    pub prompt: String,
    #[serde(default)]
    pub tests: Vec<TestCase>,
    /// ISO date the underlying problem was published, for contamination
    /// filtering. `None` for synthetic problems (no real-world release).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub release_date: Option<String>,
    /// For functional/call-based problems (LeetCode-style): the method name on
    /// `class Solution` the tests invoke; test inputs are newline-separated
    /// JSON argument values and expected output is the JSON-encoded return.
    /// `None` = stdin/stdout problem. Plain optional fields (not an enum) so
    /// pre-existing problem JSON and receipts deserialize unchanged.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub func_name: Option<String>,
    /// Multiple-choice problems (GPQA-style): the correct choice letter
    /// ("A".."D") under this problem's (deterministically shuffled) choice
    /// order. `Some` routes grading to the answer-key path — NO code is
    /// executed; the grader extracts the model's final `ANSWER: <letter>`
    /// and compares. Plain optional (not an enum) so pre-existing problem
    /// JSON and receipts deserialize unchanged, same pattern as func_name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub answer_key: Option<String>,
    /// The upstream starter code (class stub with type hints) handed to the
    /// model for functional problems. Faithful passthrough.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub starter_code: Option<String>,
    /// How many LEADING entries of `tests` are the problem's PUBLIC tests
    /// (the importer appends public then private). Orchestration recipes use
    /// public tests as a VERIFIABLE escalation/selection signal — the same
    /// information a human contestant has. 0 = unknown/none (synthetic
    /// fixtures, pre-field receipts): no signal, never a guess.
    #[serde(default)]
    pub public_tests: usize,
    /// Faithful passthrough of extra upstream fields (e.g. `difficulty`,
    /// `platform`). This is DATA, not curation — carried so later analysis can
    /// stratify without a re-fetch. Empty by default.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub metadata: BTreeMap<String, String>,
}

impl Problem {
    /// Functional (call-based) problems are graded through the driver harness;
    /// stdin problems pipe test input directly to the program.
    pub fn is_functional(&self) -> bool {
        self.func_name.is_some()
    }
}

/// How generated stdout is compared to the expected output.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ComparisonMode {
    /// Byte-for-byte equality.
    Exact,
    /// Equal after trimming leading/trailing whitespace on the whole output.
    Trimmed,
    /// Line-by-line: right-strip each line, drop trailing blank lines, compare.
    /// The most robust default for code output (tolerates trailing spaces and a
    /// missing/extra final newline without accepting genuinely wrong answers).
    #[default]
    TrimmedLines,
    /// Parse both sides as JSON values and compare for exact value equality —
    /// the mode for functional problems, whose driver prints
    /// `json.dumps(return_value)` and whose oracle is the JSON-encoded
    /// expected return. Tolerates formatting (whitespace, key order), not
    /// value differences. If the EXPECTED side is not valid JSON the oracle
    /// isn't a JSON value at all, so this falls back to `TrimmedLines`; if
    /// only the ACTUAL side fails to parse, the program printed something
    /// other than a JSON value and the test fails.
    Json,
}

impl ComparisonMode {
    /// Does `actual` stdout match `expected` under this mode?
    pub fn matches(&self, actual: &str, expected: &str) -> bool {
        match self {
            ComparisonMode::Exact => actual == expected,
            ComparisonMode::Trimmed => actual.trim() == expected.trim(),
            ComparisonMode::TrimmedLines => normalize_lines(actual) == normalize_lines(expected),
            ComparisonMode::Json => json_matches(actual, expected),
        }
    }
}

fn json_matches(actual: &str, expected: &str) -> bool {
    match serde_json::from_str::<serde_json::Value>(expected.trim()) {
        Ok(exp) => serde_json::from_str::<serde_json::Value>(actual.trim())
            .map(|act| json_value_eq(&act, &exp))
            .unwrap_or(false),
        Err(_) => normalize_lines(actual) == normalize_lines(expected),
    }
}

/// Recursive JSON value equality with Python's numeric semantics: `5 == 5.0`
/// is true there (the official LCB harness compares values in Python), while
/// serde_json's `Number` equality is variant-strict and would fail a model
/// that computed `10/2`. Ints and floats coerce through f64 ONLY when the
/// integer is exactly representable (|v| ≤ 2^53) — beyond that a lossy
/// coercion could false-PASS two distinct values, so the compare stays strict
/// (documented divergence: Python compares int-vs-float exactly at any
/// magnitude; dataset-side integers beyond 64 bits are refused upstream by
/// the grader, so this affects only pathological model outputs).
/// JSON `true`/`false` never coerce to 1/0 — a deliberate divergence from
/// Python's bool-int equality: the oracle's JSON type is part of the answer.
fn json_value_eq(a: &serde_json::Value, b: &serde_json::Value) -> bool {
    use serde_json::Value;
    match (a, b) {
        (Value::Number(x), Value::Number(y)) => {
            if x == y {
                return true;
            }
            let exact = |n: &serde_json::Number| -> Option<f64> {
                if let Some(i) = n.as_i64() {
                    (i.unsigned_abs() <= (1u64 << 53)).then_some(i as f64)
                } else if let Some(u) = n.as_u64() {
                    (u <= (1u64 << 53)).then_some(u as f64)
                } else {
                    n.as_f64() // already a float
                }
            };
            matches!((exact(x), exact(y)), (Some(fx), Some(fy)) if fx == fy)
        }
        (Value::Array(xs), Value::Array(ys)) => {
            xs.len() == ys.len() && xs.iter().zip(ys).all(|(x, y)| json_value_eq(x, y))
        }
        (Value::Object(xo), Value::Object(yo)) => {
            xo.len() == yo.len()
                && xo
                    .iter()
                    .all(|(k, x)| yo.get(k).is_some_and(|y| json_value_eq(x, y)))
        }
        _ => a == b,
    }
}

/// Right-strip each line and drop trailing empty lines.
fn normalize_lines(s: &str) -> Vec<&str> {
    let mut lines: Vec<&str> = s.lines().map(|l| l.trim_end()).collect();
    while lines.last().map(|l| l.is_empty()).unwrap_or(false) {
        lines.pop();
    }
    lines
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn trimmed_lines_tolerates_trailing_whitespace_and_final_newline() {
        let m = ComparisonMode::TrimmedLines;
        assert!(m.matches("5\n", "5"));
        assert!(m.matches("5", "5\n"));
        assert!(m.matches("1 \n2  \n", "1\n2"));
        assert!(m.matches("hello\n\n", "hello"));
    }

    #[test]
    fn trimmed_lines_rejects_genuinely_different_output() {
        let m = ComparisonMode::TrimmedLines;
        assert!(!m.matches("5", "6"));
        assert!(!m.matches("1\n2", "1\n3"));
        // Interior whitespace is significant.
        assert!(!m.matches("a  b", "a b"));
    }

    #[test]
    fn exact_mode_is_strict() {
        let m = ComparisonMode::Exact;
        assert!(m.matches("5\n", "5\n"));
        assert!(!m.matches("5\n", "5"));
    }

    #[test]
    fn problem_round_trips_through_json() {
        let p = Problem {
            id: "synthetic/sum-two".into(),
            source: "synthetic".into(),
            language: Language::Python,
            prompt: "Read two ints, print their sum.".into(),
            tests: vec![TestCase {
                input: "2 3\n".into(),
                expected: "5".into(),
            }],
            release_date: None,
            answer_key: None,
            func_name: None,
            starter_code: None,
            public_tests: 0,
            metadata: BTreeMap::new(),
        };
        let json = serde_json::to_string(&p).unwrap();
        let back: Problem = serde_json::from_str(&json).unwrap();
        assert_eq!(p, back);
        assert!(!back.is_functional());
        // Problem JSON written before the functional fields existed still
        // deserializes (fields default to None → stdin problem).
        assert!(!json.contains("func_name"));
    }

    #[test]
    fn json_mode_compares_values_not_text() {
        let m = ComparisonMode::Json;
        assert!(m.matches("30", "30"));
        assert!(m.matches("[1, 2]", "[1,2]"));
        assert!(m.matches("{\"b\": 1, \"a\": 2}", "{\"a\":2,\"b\":1}"));
        assert!(m.matches("true\n", "true"));
        assert!(!m.matches("30", "31"));
        assert!(!m.matches("[1,2]", "[2,1]"));
        // Actual isn't JSON while expected is → fail, not fallback.
        assert!(!m.matches("thirty", "30"));
        // Expected isn't JSON → oracle isn't a JSON value; TrimmedLines fallback.
        assert!(m.matches("YES \n", "YES"));
    }

    #[test]
    fn json_mode_coerces_int_float_like_python() {
        // Upstream grades in Python where 5 == 5.0 — a model computing 10/2
        // must not fail on the numeric variant (war-room F2).
        let m = ComparisonMode::Json;
        assert!(m.matches("5.0", "5"));
        assert!(m.matches("5", "5.0"));
        assert!(m.matches("[1.0, 2]", "[1, 2.0]"));
        assert!(m.matches("{\"a\": 5.0}", "{\"a\": 5}"));
        assert!(m.matches("-3.0", "-3"));
        // Value differences still fail.
        assert!(!m.matches("5.5", "5"));
        assert!(!m.matches("[1.0, 2]", "[1, 3]"));
        // Bools deliberately do NOT coerce to ints (JSON type is the answer).
        assert!(!m.matches("true", "1"));
        // Ints beyond 2^53 stay variant-strict — no lossy f64 false-pass.
        assert!(!m.matches("9007199254740993.0", "9007199254740993"));
        // Same huge int on both sides still equal (variant equality).
        assert!(m.matches("9007199254740993", "9007199254740993"));
        // Object length mismatch fails.
        assert!(!m.matches("{\"a\": 1, \"b\": 2}", "{\"a\": 1}"));
    }
}
