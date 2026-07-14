# Release note — Open coordination benchmark (research, 2026-07)

**Type:** Research publication (docs + site), not a binary version bump  
**Date:** 2026-07-14  
**Related product surface:** `ato bench run`, cascade recipes, `ato route explain` (open-box router)

## Summary

We published an open, receipt-backed study of multi-model coordination vs single-model routing on verifiable coding tasks, plus the full draft technical report in HTML/Markdown/PDF for humans and crawlers.

## Headline result

- **Higher floor, lower ceiling.** Coordination lifted cheap models (~+9 problems on our suite) and can cap peaks (symmetric war rooms may score below their own best member).
- **H1 not supported:** no coordination recipe beat the best single model on accuracy (best team 38/49 vs best single 43/49 overall / 41/49 contamination-clean).
- **Verifier bottleneck:** cascade losses were dominated by a weak public-test gate, not a weak frontier closer; a stronger gate closed most of the rescuable gap.
- Claims are **directional at n = 49**; we ship re-run paths instead of asking readers to trust a hosted leaderboard.

## Where to read

| Asset | URL |
|---|---|
| Human write-up | https://agentictool.ai/posts/does-multi-model-coordination-beat-a-single-model |
| Paper (full HTML) | https://agentictool.ai/posts/coordination-benchmark-paper.html |
| Paper (Markdown) | https://agentictool.ai/posts/coordination-benchmark-paper.md |
| Paper (PDF) | https://agentictool.ai/posts/coordination-benchmark-paper.pdf |
| In-repo map | [`docs/research/README.md`](../docs/research/README.md) |
| README Research section | [README.md](../README.md#research-open-multi-model-coding-benchmark) |

## Product implications

- ATO should be sold as **routing + receipts** (when to coordinate vs when to use one model), not “always run an orchestra.”
- Bench/cascade tooling is the reproducible path; closed multi-model products without open receipts are the contrast class.

## Follow-ups

- Long-horizon agentic benchmarks (complementary roles over multi-step loops)
- Community replications via [Discussion #210](https://github.com/WillNigri/Agentic-Tool-Optimization/discussions/210)
- HN **story** post (research results; not a re-Show-HN of the product)
- Pin Discussion #210 in the GitHub UI if desired

## Changelog

See [CHANGELOG.md](../CHANGELOG.md) `[Unreleased]` → Research.
