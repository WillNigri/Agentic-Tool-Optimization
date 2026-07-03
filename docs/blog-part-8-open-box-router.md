# Part 8 — We turned ATO into an open-box model router, and it immediately caught our own bugs

*2026-07-03 · the ATO blog series on receipts-first AI tooling ([Part 6: the methodology runner](./methodology-runner.md), [Part 7: grounding](./grounding.md))*

On June 22nd, Sakana AI launched Fugu Ultra: a hosted router that takes your tokens, silently
fans them across a multi-agent orchestration, and returns an answer with vendor-reported
benchmark numbers attached — 93.2 on LiveCodeBench, per their own blog, reproducible by nobody
outside their infrastructure. Maybe those numbers are real. That's exactly the problem: *maybe*.

We think routing is too important to be a black box. So we built the opposite into ATO's MIT
repo: **benchmark the models you already have keys for, on a pinned public dataset, with a grader
that executes code instead of asking a judge model to vibe-check it — then let the router pick,
showing every number, hash, and warning behind the decision.**

Honesty about the timeline, since this post is about honesty: the router layer itself came
together in a focused sprint, but only because months of ATO plumbing already existed under it —
the multi-runtime dispatch layer with per-call receipts, the pricing registry, war-room reviews,
the methodology runner's statistics. Roughly 70% was standing infrastructure; the last 30% — the
verifiable grader, the contamination registry, the receipt hashes, the router — is what this post
is about. That last mile being fast is itself the argument for receipts-first architecture.

What follows is the story of that sprint, including the parts where our own tooling turned out
to be broken. Especially those parts.

## The contract: every score carries the means to refute it

A benchmark number without provenance is marketing. So every `ato bench run` scorecard records:

- **Pass/fail by execution.** The model's code runs in a sandbox (network off, writes confined,
  home unreadable) against the suite's real test cases — LiveCodeBench's stdin problems *and* the
  LeetCode-style functional ones, called through the same driver conventions as the official
  harness, down to `sys.setrecursionlimit(50000)`. No LLM judge anywhere in the scoring path.
- **A contamination-clean headline.** Each task's release date is checked against the model's
  *vendor-stated* training cutoff — we researched and cited 32 models' cutoffs from vendor pages
  (`ato bench cutoffs` prints the table with sources), and models whose vendors publish no cutoff
  are honestly `unknown`, never guessed. Tasks that predate a model's training data don't get to
  inflate its headline.
- **Wilson confidence intervals**, because 10/12 is not "83.3%", it's "somewhere between 55% and
  95%, probably".
- **Three hashes** — dataset, harness, environment — that define what "the same benchmark" means.
  Two scores are only comparable when the hashes match. Re-run with matching hashes and an
  overlapping interval: you've reproduced it. That's the whole reproducibility contract, and the
  router enforces it mechanically.

The dataset itself is **fetched and pinned, never vendored**: you pull your LiveCodeBench slice
from the source at a specific revision, the file's identity is hashed into every receipt, and the
corpus never touches our MIT repo.

## Then we benchmarked four models with real money, and the tooling confessed

The first real battle — gemini-3-flash-preview, gpt-5, claude-sonnet-4-6, claude-fable-5, twelve
LiveCodeBench problems from February–March 2025, about $3 of API spend — found three bugs before
it found a winner. This is what dogfooding a receipts system looks like:

1. **gpt-5 had never worked through ATO. Ever.** Our request bodies hardcoded `max_tokens`;
   OpenAI's current models reject it outright in favor of `max_completion_tokens`. Every gpt-5
   dispatch since the model launched had been a silent HTTP 400. The fix touched six body sites
   across the CLI and desktop — our three-model review war-room kept finding sites we'd missed.
2. **Frontier reasoning models have quietly killed pinned-temperature benchmarking.** Both gpt-5
   ("only the default (1) value is supported") and claude-fable-5 ("`temperature` is deprecated
   for this model") refuse `temperature=0`. The field's favorite reproducibility knob is gone at
   the top end. Our receipts now record sampling honestly: pinned when the provider honors it,
   an explicit *provider-default* marker when it doesn't — and the two hash differently, because
   they are different measurements.
3. **A response that hits the output cap mid-code-block loses its closing fence** — and our
   extractor was grading the markdown wreckage as Python, mis-scoring truncations as compile
   failures. We caught this on an earlier January-2025 slice used while hardening the harness:
   one AtCoder problem (abc387_f) flipped from a false fail to a legitimate 43/43 pass after
   the fix. The model had been right all along; the harness was wrong. If your harness can't
   confess that, it isn't a measurement instrument.

Every fix shipped the same day, reviewed by a three-seat multi-LLM war-room (Claude, Codex,
Gemini — each of whom caught something the others missed), with regression tests pinning the
behavior. The receipts of *those* reviews are in the repo history too.

## The verdict: a three-way tie, and a router honest enough to say so

Final table, provider-default sampling, one shared hash triple:

| model | pass rate | 95% CI | $/task | speed |
|---|---|---|---|---|
| claude-fable-5 | 83.3% (10/12) | [55–95%] | $0.103 | 25s/task |
| gemini-3-flash-preview | 83.3% (10/12) · contamination-clean | [55–95%] | $0.048 | 69s/task |
| gpt-5 | 83.3% (10/12) · contamination-clean | [55–95%] | $0.072 | 93s/task |
| claude-sonnet-4-6 | 66.7% (8/12) | [39–86%] | **$0.016** | **16s/task** |

Three models tied at the top. And at n=12, *all four* confidence intervals overlap — which means
an honest ranker cannot claim the 83.3% trio actually beats the 66.7% model on this evidence.
So `ato route explain` says exactly that, out loud, and picks **claude-sonnet-4-6** on cost:
3–6× cheaper, fastest, statistically inseparable at this sample size. It prints the warning, the
remedy (bench more problems — n≈50 separates these), and the command to re-run everything
yourself.

A closed router would have given you a model name. Ours gave you a decision *and the grounds to
overturn it*. We think that's what routing infrastructure owes you.

(Fun footnote in the receipts: every single model failed the same problem — LiveCodeBench
question id 3763. When four frontier models agree something is hard, that's signal too.)

## Coordination, measured instead of mystified

Fugu Ultra's pitch is that a learned multi-agent orchestration beats single models. Fine —
that's an empirical claim, so we made it benchable. `ato bench run --cascade
"claude-sonnet-4-6->gemini-3-flash-preview"` runs a *transparent* coordination: the cheap model
answers first, its code executes against the problem's **public tests** (the same information a
human contestant has — a verifiable signal, not a judge model's opinion), and only failures
escalate to the expensive model. The whole recipe is scored as a virtual model in the same
receipt store, both dispatches billed, every escalation decision auditable per task.

First result: the cascade scored 66.7% at $0.045/task — the same accuracy as sonnet-alone at
2.8× the cost, so the router correctly refused to prefer it. The receipts show precisely why:
LiveCodeBench's 1–3 public tests per problem are a weak oracle, and three answers that passed
public tests died on the hidden ones. With a perfect signal the same cascade hits 10/12 at less
than gemini's price. **That's a negative result with an engineering roadmap inside it** — richer
selection signals and vote-style recipes are next — and we published it anyway, because an
evidence system you only trust when it flatters you isn't one.

## Where the line sits

Everything above is free and open source, because none of it is automation: run your own tests
with your own keys, get transparent advisories, re-run anything. The line — locked from day one —
is that **acting** on routes is paid: `ato route apply` (the advisory dispatched for you, with
its provenance stamped on the result) shipped this week in ATO Pro; continuous `route watch` is the
registered next gate. The free advisory is the decision authority either way; Pro just pulls the
trigger you were already shown.

Your keys. Your models. Your evidence. Decisions you can check.

```bash
brew install willnigri/ato/ato
ato bench run --help
```

*Every number in this post comes from receipts in `~/.ato/bench/receipts` on the machine that
ran them, and the runs cost about $7 total. The Fugu Ultra figures cited are Sakana's own
vendor-reported numbers, independently unverified — which is rather the point.*
