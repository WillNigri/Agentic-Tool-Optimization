// Coordination recipes benched as virtual models — Unit C1: the cascade.
//
// The thesis extension: Fugu Ultra is a CLOSED learned orchestrator posing as
// one model. ATO benches TRANSPARENT orchestrations on the same pinned
// problems, same grader, same receipts as single models — so `ato route`
// can answer, with evidence, when a coordination beats a soloist and what it
// costs. This module is PURE policy (parsing, identity, the escalation rule,
// conservative cutoff combination); execution lives with the CLI's dispatch
// loop, receipts in `receipt`/`scorecard`.
//
// v1 ships ONE recipe — the cascade — because its trigger is VERIFIABLE:
// the primary's code runs against the problem's PUBLIC tests (the same
// information a human contestant has) and escalates on any failure. No
// judge model, no vibes. Vote / draft-review recipes are Unit C2.

use serde::{Deserialize, Serialize};

/// Version of the ORCHESTRATION SEMANTICS (the escalation rule below and the
/// execution contract in the CLI loop). It is part of every recipe id, so
/// receipts from different rule versions can never silently merge in the
/// evidence store. Bump on ANY behavioral change; the pinned-semantics test
/// enforces awareness.
pub const ORCHESTRATION_VERSION: &str = "v1";

/// A cascade: try the cheap PRIMARY first; escalate to the (presumably
/// stronger/pricier) ESCALATION model when the primary's answer fails the
/// verifiable public-test signal.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CascadeRecipe {
    pub primary: String,
    pub escalation: String,
}

impl CascadeRecipe {
    /// Parse `"<primary>-><escalation>"`.
    pub fn parse(spec: &str) -> Result<Self, String> {
        let (p, e) = spec
            .split_once("->")
            .ok_or_else(|| format!("cascade spec '{spec}' is not <primary>-><escalation>"))?;
        let (p, e) = (p.trim(), e.trim());
        if p.is_empty() || e.is_empty() {
            return Err(format!("cascade spec '{spec}' has an empty member"));
        }
        if p == e {
            return Err(format!(
                "cascade spec '{spec}' uses the same model twice — escalation must differ"
            ));
        }
        Ok(Self {
            primary: p.to_string(),
            escalation: e.to_string(),
        })
    }

    /// The virtual-model id receipts carry, e.g.
    /// `orch:cascade:v1:claude-sonnet-4-6->gemini-3-flash-preview`.
    /// The version inside the id keeps different rule versions from merging
    /// as "the same model" in the evidence store.
    pub fn id(&self) -> String {
        format!(
            "orch:cascade:{ORCHESTRATION_VERSION}:{}->{}",
            self.primary, self.escalation
        )
    }

    pub fn members(&self) -> [&str; 2] {
        [&self.primary, &self.escalation]
    }
}

/// An advisor orchestration (Anthropic advisor-tool beta): the EXECUTOR
/// generates while consulting the (presumably stronger) ADVISOR
/// mid-generation. One dispatch; the API runs the sub-inference. Advisor
/// tokens bill at the ADVISOR model's rates and are folded into the
/// dispatch receipt's cost by the CLI's advisor cost accounting.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AdvisorRecipe {
    pub executor: String,
    pub advisor: String,
}

/// Self-consistency (blind-class): N independent samples from ONE model,
/// vote-selected. Where public tests exist the vote is TEST-VERIFIED
/// (candidates that pass all public tests outrank those that don't);
/// majority-of-identical-answers is the fallback, first-sample the tiebreak.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SelfConsistencyRecipe {
    pub model: String,
    pub samples: u32,
}

/// Sequential refine (chained-class): the DRAFTER answers, then the
/// REVIEWER sees prompt + draft and outputs the final (restate if
/// correct, corrected complete solution if flawed). One-directional
/// visibility; both dispatches billed. Same-model refine is allowed —
/// "can a model fix its own draft" is a legitimate variant.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RefineRecipe {
    pub drafter: String,
    pub reviewer: String,
}

/// Debate 2-round (shared-class): both models answer independently in
/// round 1 (same war-room), then each sees the full peer transcript and
/// gives a FINAL answer in round 2. Selection between the two finals is
/// the same verifiable public-test vote as self-consistency; first
/// member is the tiebreak. All four dispatches are billed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DebateRecipe {
    pub a: String,
    pub b: String,
}

/// Contrarian-lead (shared-class, anti-anchoring control): A answers in
/// round 1; B's round-2 role is to REFUTE — find a concrete flaw or
/// counterexample and correct it, or (only after genuine effort)
/// restate. The final is B's output. Same war-room mechanics as debate
/// but with structured disagreement instead of symmetric finals.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContrarianRecipe {
    pub leader: String,
    pub contrarian: String,
}

impl ContrarianRecipe {
    /// Parse `"<leader>>!<contrarian>"`.
    pub fn parse(spec: &str) -> Result<Self, String> {
        let (l, c) = spec
            .split_once(">!")
            .ok_or_else(|| format!("contrarian spec '{spec}' is not <leader>>!<contrarian>"))?;
        let (l, c) = (l.trim(), c.trim());
        if l.is_empty() || c.is_empty() {
            return Err(format!("contrarian spec '{spec}' has an empty member"));
        }
        if l == c {
            return Err(format!(
                "contrarian spec '{spec}' uses the same model twice — refuting yourself is just refine"
            ));
        }
        Ok(Self { leader: l.to_string(), contrarian: c.to_string() })
    }

    pub fn id(&self) -> String {
        format!(
            "orch:contrarian:{ORCHESTRATION_VERSION}:{}>!{}",
            self.leader, self.contrarian
        )
    }

    pub fn members(&self) -> [&str; 2] {
        [&self.leader, &self.contrarian]
    }
}

impl DebateRecipe {
    /// Parse `"<a><-><b>"`.
    pub fn parse(spec: &str) -> Result<Self, String> {
        let (a, b) = spec
            .split_once("<->")
            .ok_or_else(|| format!("debate spec '{spec}' is not <a><-><b>"))?;
        let (a, b) = (a.trim(), b.trim());
        if a.is_empty() || b.is_empty() {
            return Err(format!("debate spec '{spec}' has an empty member"));
        }
        if a == b {
            return Err(format!(
                "debate spec '{spec}' uses the same model twice — a debate needs a second perspective (use self-consistency for same-model redundancy)"
            ));
        }
        Ok(Self { a: a.to_string(), b: b.to_string() })
    }

    pub fn id(&self) -> String {
        format!("orch:debate:{ORCHESTRATION_VERSION}:{}<->{}", self.a, self.b)
    }

    pub fn members(&self) -> [&str; 2] {
        [&self.a, &self.b]
    }
}

impl RefineRecipe {
    /// Parse `"<drafter>~><reviewer>"`.
    pub fn parse(spec: &str) -> Result<Self, String> {
        let (d, r) = spec
            .split_once("~>")
            .ok_or_else(|| format!("refine spec '{spec}' is not <drafter>~><reviewer>"))?;
        let (d, r) = (d.trim(), r.trim());
        if d.is_empty() || r.is_empty() {
            return Err(format!("refine spec '{spec}' has an empty member"));
        }
        Ok(Self {
            drafter: d.to_string(),
            reviewer: r.to_string(),
        })
    }

    pub fn id(&self) -> String {
        format!(
            "orch:refine:{ORCHESTRATION_VERSION}:{}~>{}",
            self.drafter, self.reviewer
        )
    }

    pub fn members(&self) -> [&str; 2] {
        [&self.drafter, &self.reviewer]
    }
}

impl SelfConsistencyRecipe {
    /// Parse `"<model>x<N>"` (N in 2..=9; x3 is the canonical form).
    pub fn parse(spec: &str) -> Result<Self, String> {
        let (m, n) = spec
            .rsplit_once('x')
            .ok_or_else(|| format!("self-consistency spec '{spec}' is not <model>xN"))?;
        let m = m.trim();
        let n: u32 = n
            .trim()
            .parse()
            .map_err(|_| format!("self-consistency spec '{spec}': N must be a number"))?;
        if m.is_empty() {
            return Err(format!("self-consistency spec '{spec}' has an empty model"));
        }
        if !(2..=9).contains(&n) {
            return Err(format!(
                "self-consistency spec '{spec}': N must be 2..=9 (every sample is billed)"
            ));
        }
        Ok(Self { model: m.to_string(), samples: n })
    }

    pub fn id(&self) -> String {
        format!(
            "orch:selfcons:{ORCHESTRATION_VERSION}:{}x{}",
            self.model, self.samples
        )
    }
}

impl AdvisorRecipe {
    /// Parse `"<executor>+<advisor>"`.
    pub fn parse(spec: &str) -> Result<Self, String> {
        let (x, a) = spec
            .split_once('+')
            .ok_or_else(|| format!("advisor spec '{spec}' is not <executor>+<advisor>"))?;
        let (x, a) = (x.trim(), a.trim());
        if x.is_empty() || a.is_empty() {
            return Err(format!("advisor spec '{spec}' has an empty member"));
        }
        if x == a {
            return Err(format!(
                "advisor spec '{spec}' uses the same model twice — the advisor should be a stronger model than the executor"
            ));
        }
        Ok(Self {
            executor: x.to_string(),
            advisor: a.to_string(),
        })
    }

    /// Virtual-model id in the evidence store, e.g.
    /// `orch:advisor:v1:claude-haiku-4-5+claude-fable-5`.
    pub fn id(&self) -> String {
        format!(
            "orch:advisor:{ORCHESTRATION_VERSION}:{}+{}",
            self.executor, self.advisor
        )
    }

    pub fn members(&self) -> [&str; 2] {
        [&self.executor, &self.advisor]
    }
}

/// The escalation rule, pure and versioned (see [`ORCHESTRATION_VERSION`]):
/// escalate when ANY public test failed — or when there is NO public signal
/// at all (`public_tests == 0`): no signal means unsure, and the cascade's
/// promise is "escalate when unsure", never "assume the cheap answer is
/// fine".
pub fn should_escalate(primary_public_passed: Option<bool>) -> bool {
    !matches!(primary_public_passed, Some(true))
}

/// Conservative cutoff combination for a multi-model recipe: a task is only
/// contamination-Clean for the orchestration if it post-dates EVERY member's
/// training data — i.e. the effective cutoff is the LATEST member cutoff.
/// Any member unknown → None (Unknown), never a guess.
///
/// Comparison uses the same conservative end-of-period snapping as the
/// contamination classifier (a month-granular "2025-01" reaches later than
/// "2025-01-15"), NOT lexicographic order.
pub fn combined_cutoff(member_cutoffs: &[Option<&str>]) -> Option<String> {
    let mut latest: Option<(&str, (i32, u32, u32))> = None;
    for c in member_cutoffs {
        let s = (*c)?;
        let key = crate::receipt::cutoff_end_bound(s)?;
        match &latest {
            Some((_, best)) if *best >= key => {}
            _ => latest = Some((s, key)),
        }
    }
    latest.map(|(s, _)| s.to_string())
}

/// The per-task orchestration audit trail carried on the receipt: which path
/// ran, what the public signal said, and the seat dispatch ids so `ato
/// dispatches show <id>` reconstructs the full transcript.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct OrchTaskInfo {
    pub escalated: bool,
    /// Whether the primary's answer passed ALL public tests. `None` = no
    /// public signal existed (public_tests == 0).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub primary_public_passed: Option<bool>,
    #[serde(default)]
    pub seat_dispatch_ids: Vec<String>,
    /// Advisor recipes only: how many advisor_message iterations the
    /// executor's single dispatch contained (0 = the executor chose not
    /// to consult). None for cascade recipes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub advisor_calls: Option<i64>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cascade_spec_parses_and_rejects_malformed() {
        let r = CascadeRecipe::parse("claude-sonnet-4-6 -> gemini-3-flash-preview").unwrap();
        assert_eq!(r.primary, "claude-sonnet-4-6");
        assert_eq!(r.escalation, "gemini-3-flash-preview");
        assert_eq!(
            r.id(),
            "orch:cascade:v1:claude-sonnet-4-6->gemini-3-flash-preview"
        );
        assert!(CascadeRecipe::parse("no-arrow").is_err());
        assert!(CascadeRecipe::parse("a->").is_err());
        assert!(CascadeRecipe::parse("->b").is_err());
        assert!(CascadeRecipe::parse("same->same").is_err());
    }

    #[test]
    fn escalation_rule_is_conservative() {
        // Passed all public tests → stay with the primary.
        assert!(!should_escalate(Some(true)));
        // Any public failure → escalate.
        assert!(should_escalate(Some(false)));
        // No public signal → unsure → escalate (never assume).
        assert!(should_escalate(None));
    }

    #[test]
    fn combined_cutoff_takes_latest_conservatively() {
        // Latest member dominates.
        assert_eq!(
            combined_cutoff(&[Some("2025-01"), Some("2024-09-30")]).as_deref(),
            Some("2025-01")
        );
        // Month granularity reaches LATER than a mid-month date (end-of-period
        // snapping) — lexicographic would get this wrong.
        assert_eq!(
            combined_cutoff(&[Some("2025-01"), Some("2025-01-15")]).as_deref(),
            Some("2025-01")
        );
        // Any unknown member → Unknown overall, never a guess.
        assert_eq!(combined_cutoff(&[Some("2025-01"), None]), None);
        assert_eq!(combined_cutoff(&[]), None);
    }

    #[test]
    fn advisor_spec_parses_and_rejects_malformed() {
        let r = AdvisorRecipe::parse("claude-haiku-4-5 + claude-fable-5").unwrap();
        assert_eq!(r.executor, "claude-haiku-4-5");
        assert_eq!(r.advisor, "claude-fable-5");
        assert_eq!(r.id(), "orch:advisor:v1:claude-haiku-4-5+claude-fable-5");
        assert!(AdvisorRecipe::parse("no-plus").is_err());
        assert!(AdvisorRecipe::parse("a+").is_err());
        assert!(AdvisorRecipe::parse("+b").is_err());
        assert!(AdvisorRecipe::parse("same+same").is_err());
    }

    #[test]
    fn selfcons_spec_parses_and_rejects_malformed() {
        let r = SelfConsistencyRecipe::parse("deepseek-chat x3").unwrap();
        assert_eq!(r.model, "deepseek-chat");
        assert_eq!(r.samples, 3);
        assert_eq!(r.id(), "orch:selfcons:v1:deepseek-chatx3");
        // rsplit_once: model names containing 'x' still parse (last x wins).
        let r2 = SelfConsistencyRecipe::parse("grok-xxx x2").unwrap();
        assert_eq!(r2.model, "grok-xxx");
        assert!(SelfConsistencyRecipe::parse("no-count").is_err());
        assert!(SelfConsistencyRecipe::parse("mx1").is_err()); // N=1 is a soloist
        assert!(SelfConsistencyRecipe::parse("mx10").is_err()); // billed cap
        assert!(SelfConsistencyRecipe::parse("x3").is_err());
    }

    #[test]
    fn refine_spec_parses_and_rejects_malformed() {
        let r = RefineRecipe::parse("deepseek-chat ~> claude-sonnet-4-6").unwrap();
        assert_eq!(r.drafter, "deepseek-chat");
        assert_eq!(r.reviewer, "claude-sonnet-4-6");
        assert_eq!(r.id(), "orch:refine:v1:deepseek-chat~>claude-sonnet-4-6");
        // Same-model refine is a legitimate variant (self-repair).
        assert!(RefineRecipe::parse("m~>m").is_ok());
        assert!(RefineRecipe::parse("no-arrow").is_err());
        assert!(RefineRecipe::parse("a~>").is_err());
        assert!(RefineRecipe::parse("~>b").is_err());
    }

    #[test]
    fn debate_spec_parses_and_rejects_malformed() {
        let r = DebateRecipe::parse("claude-sonnet-4-6 <-> gpt-5").unwrap();
        assert_eq!(r.a, "claude-sonnet-4-6");
        assert_eq!(r.b, "gpt-5");
        assert_eq!(r.id(), "orch:debate:v1:claude-sonnet-4-6<->gpt-5");
        assert!(DebateRecipe::parse("no-arrows").is_err());
        assert!(DebateRecipe::parse("a<->").is_err());
        assert!(DebateRecipe::parse("<->b").is_err());
        assert!(DebateRecipe::parse("same<->same").is_err());
    }

    #[test]
    fn contrarian_spec_parses_and_rejects_malformed() {
        let r = ContrarianRecipe::parse("deepseek-chat >! gemini-3-flash-preview").unwrap();
        assert_eq!(r.leader, "deepseek-chat");
        assert_eq!(r.contrarian, "gemini-3-flash-preview");
        assert_eq!(r.id(), "orch:contrarian:v1:deepseek-chat>!gemini-3-flash-preview");
        assert!(ContrarianRecipe::parse("no-marker").is_err());
        assert!(ContrarianRecipe::parse("a>!").is_err());
        assert!(ContrarianRecipe::parse(">!b").is_err());
        assert!(ContrarianRecipe::parse("same>!same").is_err());
    }

    #[test]
    fn version_is_pinned_to_the_semantics() {
        // Changing the escalation rule or execution contract MUST bump
        // ORCHESTRATION_VERSION (it namespaces every recipe id in the
        // evidence store). This pin forces the bump to be conscious.
        assert_eq!(ORCHESTRATION_VERSION, "v1");
        let semantics = "escalate unless primary passed ALL public tests; \
                         no public signal = escalate; primary spend always counted; \
                         identical single-model prompts for both members";
        assert_eq!(
            crate::receipt::stable_hash(&(ORCHESTRATION_VERSION, semantics)),
            "7918e63e6ac1fa87834f32c1bb042b101d17fb7ea90a668ff9c4937c8b34e68f",
            "semantics text changed — bump ORCHESTRATION_VERSION and re-pin"
        );
    }
}
