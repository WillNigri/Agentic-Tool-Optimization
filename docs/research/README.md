# Research

Open, receipt-backed experiments on multi-model coding. Canonical long-form lives on [agentictool.ai](https://agentictool.ai); this page is the in-repo map so clones and GitHub browsers can find it without hunting the marketing site.

## Coordination benchmark (2026-07)

**Title:** Multi-Model LLM Coordination versus Single-Model Routing on Verifiable Coding Tasks: A Contamination-Audited Benchmark  

**Headline:** Higher floor, lower ceiling. Nine single models and nine coordination recipes on 49 LiveCodeBench tasks. **H1 (a team beats the best single model) is not supported.** Coordination still matters as insurance when you cannot pick, and as a verifier/routing problem when you escalate.

| Resource | URL |
|---|---|
| Human write-up | https://agentictool.ai/posts/does-multi-model-coordination-beat-a-single-model |
| Full paper (HTML, crawler-friendly) | https://agentictool.ai/posts/coordination-benchmark-paper.html |
| Paper (Markdown) | https://agentictool.ai/posts/coordination-benchmark-paper.md |
| Paper (PDF) | https://agentictool.ai/posts/coordination-benchmark-paper.pdf |
| Published replays / receipts | https://app.agentictool.ai/?replays |

### What we measured

- **Domain:** competitive programming (LiveCodeBench), sandboxed code execution against hidden tests  
- **Scale:** n = 49 tasks; nine solo models; nine coordination recipes (cascades, war rooms, etc.)  
- **Honesty:** per-model contamination audit; subscription vs metered cost flags; McNemar / Wilson; directional claims at this n  
- **Mechanism:** cascade losses dominated by a weak public-test **verifier**, not a weak frontier closer; stronger gate (LLM judge) closed most of the rescuable gap  

### How to re-run related work in ATO

The product path that matches this research is the open-box bench + cascade tooling (not a black-box hosted leaderboard):

```bash
# Pin a LiveCodeBench slice and bench models you have keys for
ato bench run --dataset-file lcb-pin.jsonl \
  --models "gemini-3-flash-preview,gpt-5,claude-sonnet-4-6,claude-fable-5" \
  --provider-default-sampling

# Score a cascade recipe as a virtual model (escalate on public-test failure)
ato bench run --dataset-file lcb-pin.jsonl \
  --models "deepseek-chat" \
  --cascade "deepseek-chat->claude-fable-5"

# Local routing advice from YOUR receipts only
ato route explain "solve a hard competitive programming problem"
```

Details and philosophy: [README — open-box router](../../README.md#the-open-box-router--bench-with-your-keys-route-with-receipts).

### Related product essays

- [Same prompt, three AIs, real receipts](https://agentictool.ai/posts/compare-claude-codex-gemini.html) — multi-LLM PR review  
- [ATO vs Claude Code + Codex MCP](https://agentictool.ai/posts/ato-vs-claude-code-codex-mcp.html) — peers vs second brain under one host  
- [Open-box model router (build log Part 8)](https://agentictool.ai/posts/we-used-ato-to-test-ato-part-8.html)  
- [Stack fit / comparison](../comparison.md)  

### Discuss / critique

- **Thread:** [Discussion #210 — Coordination benchmark](https://github.com/WillNigri/Agentic-Tool-Optimization/discussions/210)  
- Prefer critiques with task IDs, model IDs, and re-run hashes when possible  
- Maintainers: pin #210 from the Discussion UI (⋯ → Pin discussion) so it stays at the top

### Citation (draft)

```
Nigri, G. (2026). Multi-Model LLM Coordination versus Single-Model Routing on
Verifiable Coding Tasks: A Contamination-Audited Benchmark (draft).
ATO. https://agentictool.ai/posts/coordination-benchmark-paper.html
```

Status: **draft** technical report (revisions 2026-07-10, 2026-07-11). Not peer-reviewed. Numbers are directional at n = 49; the suite and receipts are the product.
