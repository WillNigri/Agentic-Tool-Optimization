// End-to-end grader tests against the SYNTHETIC MIT-clean fixture.
//
// These deliberately use hand-authored toy problems, never real LiveCodeBench
// corpus — the real corpus is fetched-and-pinned at runtime in a later slice
// and is never committed to this MIT repo (license: the LCB dataset is the
// under-specified generic `cc` tag over scraped LeetCode/Codeforces IP).
//
// The parse test runs everywhere. The execution tests are macOS-gated because
// they need a real sandbox: on this dev host that is `sandbox-exec` (Docker is
// preferred but absent locally). They actually run Python — the "real numbers"
// the dogfood workflow asks for.

use ato_bench::{

    grade_problem, select_sandbox, ExecLimits, FailureKind, GraderConfig, Problem, RunContext,
    Sampling, SandboxOptions,
};

/// Nested `sandbox-exec` is denied in some CI/review sandboxes — these
/// integration tests exercise the REAL sandbox, so they skip (loudly)
/// rather than fail where the host forbids nesting. Unit tests still
/// cover the grading logic everywhere.
fn sandbox_available() -> bool {
    std::process::Command::new("sandbox-exec")
        .args(["-p", "(version 1)(allow default)", "/usr/bin/true"])
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false)
}


fn load_fixtures() -> Vec<Problem> {
    let path = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/fixtures/synthetic_problems.json"
    );
    let raw = std::fs::read_to_string(path).expect("read fixture");
    serde_json::from_str(&raw).expect("parse fixture")
}

fn ctx() -> RunContext {
    RunContext {
        model: "test-model".into(),
        provider: "test".into(),
        model_revision: None,
        model_cutoff: None,
        sampling: Sampling::default(),
    }
}

fn fenced(code: &str) -> String {
    format!("Here is my solution:\n```python\n{code}\n```\n")
}

fn problem(id: &str) -> Problem {
    load_fixtures()
        .into_iter()
        .find(|p| p.id == id)
        .unwrap_or_else(|| panic!("fixture {id} not found"))
}

#[test]
fn fixtures_parse_and_are_synthetic() {
    if !sandbox_available() {
        eprintln!("SKIP fixtures_parse_and_are_synthetic: nested sandbox-exec denied on this host");
        return;
    }
    let probs = load_fixtures();
    assert_eq!(probs.len(), 3);
    for p in &probs {
        assert_eq!(p.source, "synthetic");
        assert!(
            p.release_date.is_none(),
            "fixtures carry no real release date"
        );
        assert!(!p.tests.is_empty());
    }
}

// ------------------------------ execution tests ---------------------------

#[cfg(target_os = "macos")]
mod exec {
    use super::*;
    use ato_bench::Language;

    fn sandbox() -> Box<dyn ato_bench::Sandbox> {
        select_sandbox(&SandboxOptions::default()).expect("a sandbox on macOS (seatbelt)")
    }

    #[test]
    fn correct_solution_passes_all_tests() {
        if !sandbox_available() {
            eprintln!("SKIP correct_solution_passes_all_tests: nested sandbox-exec denied on this host");
            return;
        }
        let sb = sandbox();
        let p = problem("synthetic/sum-two");
        let resp = fenced("a, b = map(int, input().split())\nprint(a + b)");
        let r = grade_problem(&p, &resp, &ctx(), &GraderConfig::default(), sb.as_ref());
        assert!(r.pass, "receipt: {r:?}");
        assert_eq!(r.tests_passed, r.tests_total);
        assert!(r.failure_kind.is_none());
        assert!(r.sandbox.network_isolated);
    }

    #[test]
    fn wrong_answer_is_detected() {
        if !sandbox_available() {
            eprintln!("SKIP wrong_answer_is_detected: nested sandbox-exec denied on this host");
            return;
        }
        let sb = sandbox();
        let p = problem("synthetic/sum-two");
        // subtracts instead of adds
        let resp = fenced("a, b = map(int, input().split())\nprint(a - b)");
        let r = grade_problem(&p, &resp, &ctx(), &GraderConfig::default(), sb.as_ref());
        assert!(!r.pass);
        assert_eq!(r.failure_kind, Some(FailureKind::WrongAnswer));
    }

    #[test]
    fn syntax_error_is_compile_failure() {
        if !sandbox_available() {
            eprintln!("SKIP syntax_error_is_compile_failure: nested sandbox-exec denied on this host");
            return;
        }
        let sb = sandbox();
        let p = problem("synthetic/reverse-string");
        let resp = fenced("def bad(:\n  print('nope')");
        let r = grade_problem(&p, &resp, &ctx(), &GraderConfig::default(), sb.as_ref());
        assert!(!r.pass);
        assert_eq!(r.failure_kind, Some(FailureKind::Compile));
    }

    #[test]
    fn empty_response_is_extraction_failure() {
        if !sandbox_available() {
            eprintln!("SKIP empty_response_is_extraction_failure: nested sandbox-exec denied on this host");
            return;
        }
        let sb = sandbox();
        let p = problem("synthetic/sum-two");
        let r = grade_problem(&p, "   ", &ctx(), &GraderConfig::default(), sb.as_ref());
        assert!(!r.pass);
        assert_eq!(r.failure_kind, Some(FailureKind::Extraction));
    }

    #[test]
    fn infinite_loop_hits_wall_clock_timeout() {
        if !sandbox_available() {
            eprintln!("SKIP infinite_loop_hits_wall_clock_timeout: nested sandbox-exec denied on this host");
            return;
        }
        let sb = sandbox();
        let p = problem("synthetic/sum-two");
        let resp = fenced("while True:\n  pass");
        let cfg = GraderConfig {
            limits: ExecLimits {
                wall_ms: 1_200,
                cpu_seconds: 10,
                ..ExecLimits::default()
            },
            ..GraderConfig::default()
        };
        let start = std::time::Instant::now();
        let r = grade_problem(&p, &resp, &ctx(), &cfg, sb.as_ref());
        let elapsed = start.elapsed();
        assert!(!r.pass);
        assert_eq!(r.failure_kind, Some(FailureKind::Timeout));
        // Killed near the deadline, not left running for the CPU limit.
        assert!(elapsed.as_millis() < 4_000, "took {elapsed:?}");
    }

    #[test]
    fn sandbox_blocks_network_access() {
        if !sandbox_available() {
            eprintln!("SKIP sandbox_blocks_network_access: nested sandbox-exec denied on this host");
            return;
        }
        let sb = sandbox();
        let p = problem("synthetic/sum-two");
        // Tries to phone home before solving — must be denied by the sandbox.
        let resp = fenced(
            "import socket\nsocket.create_connection(('1.1.1.1', 53), 2)\nprint('SHOULD NOT REACH')",
        );
        let r = grade_problem(&p, &resp, &ctx(), &GraderConfig::default(), sb.as_ref());
        assert!(!r.pass, "network egress must not succeed");
        assert_eq!(r.failure_kind, Some(FailureKind::Runtime));
    }

    #[test]
    fn full_run_produces_reproducible_scorecard() {
        if !sandbox_available() {
            eprintln!("SKIP full_run_produces_reproducible_scorecard: nested sandbox-exec denied on this host");
            return;
        }
        use ato_bench::{wilson_interval, Z_95};
        let sb = sandbox();
        let probs = load_fixtures();
        // A mix: solve two correctly, botch one, to exercise the pass-rate math.
        let solutions = [
            (
                "synthetic/sum-two",
                "a,b=map(int,input().split())\nprint(a+b)",
                true,
            ),
            ("synthetic/reverse-string", "print(input()[::-1])", true),
            (
                "synthetic/max-of-list",
                "input()\nprint(min(map(int,input().split())))",
                false,
            ),
        ];
        let mut passes = 0u64;
        for p in &probs {
            let (_, code, _) = solutions.iter().find(|(id, _, _)| *id == p.id).unwrap();
            let r = grade_problem(
                p,
                &fenced(code),
                &ctx(),
                &GraderConfig::default(),
                sb.as_ref(),
            );
            if r.pass {
                passes += 1;
            }
        }
        assert_eq!(passes, 2, "two correct, one wrong");
        let w = wilson_interval(passes, probs.len() as u64, Z_95);
        assert!((w.point - 2.0 / 3.0).abs() < 1e-9);
        assert!(w.low > 0.0 && w.high <= 1.0);
    }

    // --- security regressions from the cso review ---

    #[test]
    fn scratch_file_write_in_workdir_succeeds() {
        if !sandbox_available() {
            eprintln!("SKIP scratch_file_write_in_workdir_succeeds: nested sandbox-exec denied on this host");
            return;
        }
        // A solution that writes a relative scratch file must be ALLOWED. This
        // is the realpath + CWD-confinement regression: before the fix, the
        // seatbelt allow-write rule (built from /var/folders/...) never matched
        // the real /private/var/folders/... path, so every disk write failed
        // closed and was mis-scored as a Runtime error.
        let sb = sandbox();
        let program = "open('scratch.txt','w').write('hi')\nprint(open('scratch.txt').read())";
        let out = sb
            .run(program, "", Language::Python, &ExecLimits::default())
            .expect("run");
        assert_eq!(out.exit_code, Some(0), "stderr: {}", out.stderr);
        assert_eq!(out.stdout.trim(), "hi");
    }

    #[test]
    fn reading_user_home_is_denied() {
        if !sandbox_available() {
            eprintln!("SKIP reading_user_home_is_denied: nested sandbox-exec denied on this host");
            return;
        }
        // The invoking user's home holds SSH/cloud creds. A hostile solution
        // must not be able to read it (network is already blocked, but this
        // closes the read-secret-then-smuggle-via-stdout path).
        let sb = sandbox();
        let home = std::env::var("HOME").unwrap();
        let program = format!("import os\nprint(os.listdir({home:?}))");
        let out = sb
            .run(&program, "", Language::Python, &ExecLimits::default())
            .expect("run");
        assert_ne!(
            out.exit_code,
            Some(0),
            "home read must be denied; stdout={}",
            out.stdout
        );
    }

    // -------------------- functional (call-based) harness --------------------

    /// Synthetic LeetCode-shaped problem: newline-separated JSON args in,
    /// JSON-encoded return value out — the real LCB functional convention.
    fn functional_problem() -> Problem {
        Problem {
            id: "synthetic/concat-lists-functional".into(),
            source: "synthetic".into(),
            language: Language::Python,
            prompt: "Complete class Solution: concatLists(a, b) returns a + b.".into(),
            tests: vec![
                ato_bench::TestCase {
                    input: "[1, 2]\n[3]".into(),
                    expected: "[1, 2, 3]".into(),
                },
                ato_bench::TestCase {
                    input: "[]\n[]".into(),
                    expected: "[]".into(),
                },
            ],
            release_date: None,
            answer_key: None,
            func_name: Some("concatLists".into()),
            starter_code: Some(
                "class Solution:\n    def concatLists(self, a: List[int], b: List[int]) -> List[int]:\n        ".into(),
            ),
            public_tests: 1,
            metadata: Default::default(),
        }
    }

    #[test]
    fn functional_solution_passes_via_driver() {
        if !sandbox_available() {
            eprintln!("SKIP functional_solution_passes_via_driver: nested sandbox-exec denied on this host");
            return;
        }
        let sb = sandbox();
        let p = functional_problem();
        // Uses the List[...] annotation WITHOUT importing typing — the
        // harness preamble must supply it (LeetCode stubs assume it).
        let resp = fenced(
            "class Solution:\n    def concatLists(self, a: List[int], b: List[int]) -> List[int]:\n        return a + b",
        );
        let r = grade_problem(&p, &resp, &ctx(), &GraderConfig::default(), sb.as_ref());
        assert!(r.pass, "receipt: {r:?}");
        assert_eq!(r.tests_passed, 2);
    }

    #[test]
    fn functional_wrong_value_is_wrong_answer_not_crash() {
        if !sandbox_available() {
            eprintln!("SKIP functional_wrong_value_is_wrong_answer_not_crash: nested sandbox-exec denied on this host");
            return;
        }
        let sb = sandbox();
        let p = functional_problem();
        let resp = fenced(
            "class Solution:\n    def concatLists(self, a, b):\n        return b + a",
        );
        let r = grade_problem(&p, &resp, &ctx(), &GraderConfig::default(), sb.as_ref());
        assert!(!r.pass);
        // First test [1,2]+[3]: b+a = [3,1,2] ≠ [1,2,3] → value mismatch.
        assert_eq!(r.failure_kind, Some(FailureKind::WrongAnswer));
    }

    #[test]
    fn functional_wrong_json_type_fails_value_compare() {
        if !sandbox_available() {
            eprintln!("SKIP functional_wrong_json_type_fails_value_compare: nested sandbox-exec denied on this host");
            return;
        }
        let sb = sandbox();
        let p = functional_problem();
        // Returns the STRING repr instead of the list — JSON value comparison
        // must reject "[1, 2, 3]" (string) vs [1,2,3] (array).
        let resp = fenced(
            "class Solution:\n    def concatLists(self, a, b):\n        return str(a + b)",
        );
        let r = grade_problem(&p, &resp, &ctx(), &GraderConfig::default(), sb.as_ref());
        assert!(!r.pass);
        assert_eq!(r.failure_kind, Some(FailureKind::WrongAnswer));
    }

    #[test]
    fn functional_malformed_arg_line_is_invalid_problem() {
        if !sandbox_available() {
            eprintln!("SKIP functional_malformed_arg_line_is_invalid_problem: nested sandbox-exec denied on this host");
            return;
        }
        let sb = sandbox();
        let mut p = functional_problem();
        p.tests[0].input = "[1, 2]\nnot json".into();
        let resp = fenced(
            "class Solution:\n    def concatLists(self, a, b):\n        return a + b",
        );
        let r = grade_problem(&p, &resp, &ctx(), &GraderConfig::default(), sb.as_ref());
        assert!(!r.pass);
        assert_eq!(r.failure_kind, Some(FailureKind::InvalidProblem));
        assert!(!r.is_scorable(), "dataset defect must not hit the model's denominator");
    }

    #[test]
    fn functional_deep_recursion_passes_with_upstream_recursion_limit() {
        if !sandbox_available() {
            eprintln!("SKIP functional_deep_recursion_passes_with_upstream_recursion_limit: nested sandbox-exec denied on this host");
            return;
        }
        // War-room F1: the official LCB harness sets sys.setrecursionlimit
        // (50000); Python's default of 1000 would unfair-fail standard
        // recursive-DP solutions. Depth 5000 dies without the preamble's
        // limit and must pass with it.
        let sb = sandbox();
        let p = functional_problem();
        let resp = fenced(
            "class Solution:\n    def concatLists(self, a, b):\n        def rec(n):\n            return 0 if n == 0 else rec(n - 1)\n        rec(5000)\n        return a + b",
        );
        let r = grade_problem(&p, &resp, &ctx(), &GraderConfig::default(), sb.as_ref());
        assert!(r.pass, "deep recursion must not unfair-fail: {r:?}");
    }

    #[test]
    fn functional_stray_debug_print_does_not_corrupt_answer() {
        if !sandbox_available() {
            eprintln!("SKIP functional_stray_debug_print_does_not_corrupt_answer: nested sandbox-exec denied on this host");
            return;
        }
        // v2 sentinel driver: upstream compares the in-memory return value and
        // never sees stdout, so a stray print() in a correct solution is
        // harmless there — and now here too.
        let sb = sandbox();
        let p = functional_problem();
        let resp = fenced(
            "class Solution:\n    def concatLists(self, a, b):\n        print(\"debug: merging\", a, b)\n        return a + b",
        );
        let r = grade_problem(&p, &resp, &ctx(), &GraderConfig::default(), sb.as_ref());
        assert!(r.pass, "stray prints must not corrupt the result: {r:?}");
    }

    #[test]
    fn functional_non_json_expected_is_invalid_problem() {
        if !sandbox_available() {
            eprintln!("SKIP functional_non_json_expected_is_invalid_problem: nested sandbox-exec denied on this host");
            return;
        }
        // cso hardening: the functional oracle is by contract JSON; a non-JSON
        // expected must be flagged as a dataset defect, never quietly graded
        // under looser TrimmedLines text semantics.
        let sb = sandbox();
        let mut p = functional_problem();
        p.tests[0].expected = "not json at all".into();
        let resp = fenced(
            "class Solution:\n    def concatLists(self, a, b):\n        return a + b",
        );
        let r = grade_problem(&p, &resp, &ctx(), &GraderConfig::default(), sb.as_ref());
        assert_eq!(r.failure_kind, Some(FailureKind::InvalidProblem));
        assert!(!r.is_scorable());
    }

    #[test]
    fn functional_bad_func_name_is_invalid_problem_not_injection() {
        if !sandbox_available() {
            eprintln!("SKIP functional_bad_func_name_is_invalid_problem_not_injection: nested sandbox-exec denied on this host");
            return;
        }
        let sb = sandbox();
        let mut p = functional_problem();
        p.func_name = Some("f(); import os; os.system('true') #".into());
        let resp = fenced("class Solution:\n    def f(self):\n        return 1");
        let r = grade_problem(&p, &resp, &ctx(), &GraderConfig::default(), sb.as_ref());
        assert_eq!(r.failure_kind, Some(FailureKind::InvalidProblem));
        assert!(r
            .stderr_excerpt
            .as_deref()
            .unwrap_or_default()
            .contains("not a Python identifier"));
    }
}
