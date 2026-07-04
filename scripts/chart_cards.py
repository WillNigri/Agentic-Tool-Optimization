#!/usr/bin/env python3
"""Receipt-stamped chart cards — social-ready PNGs generated FROM RECEIPTS.

Every card carries the dataset/harness hash prefixes and the reproduce
command. That's the difference between an ATO chart and a screenshot:
ours ships with the means to refute it.

Usage:
  python3 scripts/chart_cards.py ranking  <receipts...> -o card.png --title ...
  python3 scripts/chart_cards.py scatter  <receipts...> -o card.png --title ...
"""
import json, sys, argparse, math

import matplotlib
matplotlib.use("Agg")
import matplotlib.pyplot as plt
from matplotlib import font_manager

BG      = "#0a0a0f"
PANEL   = "#12121a"
FG      = "#e8e8ee"
MUTED   = "#8b8b98"
ACCENT  = "#00FFB2"
BAR_DIM = "#2a2a35"

def wilson(passes, n, z=1.959963984540054):
    if n == 0: return 0.0, 0.0, 0.0
    p = passes / n
    d = 1 + z*z/n
    c = (p + z*z/(2*n)) / d
    m = z * math.sqrt(p*(1-p)/n + z*z/(4*n*n)) / d
    return p, max(0.0, c-m), min(1.0, c+m)

def load(path):
    d = json.load(open(path))
    recs = [r for r in d.get("receipts", []) if r.get("failure_kind") != "InvalidProblem"]
    clean = [r for r in recs if r.get("contamination") == "Clean"]
    basis = clean if clean else recs
    passes = sum(1 for r in basis if r["pass"])
    n = len(basis)
    tot = d.get("totals") or {}
    cost = tot.get("cost_usd")
    return {
        "model": d["model"], "provider": d["provider"],
        "passes": passes, "n": n,
        "basis": "clean" if clean else "all",
        "cost_per_task": (cost / len(recs)) if (cost and recs) else None,
        "dataset_hash": None, "graded": len(recs),
    }

def hashes_from_dir(paths):
    # dataset/harness hash: recompute is rust-side; for the stamp we read
    # the receipt filename convention (…-<hash8>) as the honest prefix.
    for p in paths:
        parts = p.rsplit("-", 1)
        if len(parts) == 2 and len(parts[1].split(".")[0]) >= 8:
            return parts[1].split(".")[0][:8]
    return "local"

def card_frame(title, subtitle, stamp, size=(1200, 675)):
    dpi = 100
    fig = plt.figure(figsize=(size[0]/dpi, size[1]/dpi), dpi=dpi)
    fig.patch.set_facecolor(BG)
    fig.text(0.055, 0.90, title, color=FG, fontsize=27, fontweight="bold",
             fontfamily="Helvetica Neue", ha="left")
    fig.text(0.055, 0.845, subtitle, color=MUTED, fontsize=13.5,
             fontfamily="Helvetica Neue", ha="left")
    fig.text(0.055, 0.045, stamp, color=MUTED, fontsize=11,
             fontfamily="Courier New", ha="left")
    fig.text(0.945, 0.045, "ATO_  agentictool.ai", color=ACCENT, fontsize=12.5,
             fontweight="bold", fontfamily="Courier New", ha="right")
    return fig

def ranking(args):
    rows = sorted((load(p) for p in args.receipts),
                  key=lambda r: r["passes"]/r["n"] if r["n"] else 0, reverse=True)
    stamp = f"execution-verified · dataset {hashes_from_dir(args.receipts)} · reproduce: brew install ato && ato bench run"
    fig = card_frame(args.title, args.subtitle, stamp)
    ax = fig.add_axes([0.055, 0.16, 0.89, 0.60])
    ax.set_facecolor(BG)
    names = [r["model"] for r in rows][::-1]
    vals, los, his = [], [], []
    for r in rows[::-1]:
        p, lo, hi = wilson(r["passes"], r["n"])
        vals.append(p*100); los.append((p-lo)*100); his.append((hi-p)*100)
    colors = [ACCENT if i == len(rows)-1 else BAR_DIM for i in range(len(rows))]
    bars = ax.barh(names, vals, color=colors, height=0.62, zorder=3)
    ax.errorbar(vals, range(len(vals)), xerr=[los, his], fmt="none",
                ecolor=MUTED, elinewidth=1.4, capsize=4, zorder=4)
    for i, (r, v) in enumerate(zip(rows[::-1], vals)):
        ax.text(v + max(his[i], 2) + 1.5, i,
                f"{v:.1f}%  ({r['passes']}/{r['n']})",
                va="center", color=FG, fontsize=13.5, fontfamily="Courier New",
                fontweight="bold" if i == len(rows)-1 else "normal")
    ax.set_xlim(0, 108)
    ax.tick_params(colors=FG, labelsize=13)
    for s in ax.spines.values(): s.set_visible(False)
    ax.set_xticks([])
    ax.tick_params(axis="y", length=0)
    for lbl in ax.get_yticklabels(): lbl.set_fontfamily("Courier New")
    fig.savefig(args.out, facecolor=BG)
    print("wrote", args.out)

def scatter(args):
    rows = [load(p) for p in args.receipts]
    stamp = f"execution-verified · dataset {hashes_from_dir(args.receipts)} · reproduce: brew install ato && ato bench run"
    fig = card_frame(args.title, args.subtitle, stamp)
    ax = fig.add_axes([0.10, 0.17, 0.84, 0.58])
    ax.set_facecolor(BG)
    best = max((r["passes"]/r["n"], -(r["cost_per_task"] or 9)) for r in rows if r["n"])
    for r in rows:
        if not r["n"] or r["cost_per_task"] is None: continue
        p, lo, hi = wilson(r["passes"], r["n"])
        is_front = abs(p - best[0]) < 1e-9
        ax.errorbar(r["cost_per_task"], p*100, yerr=[[(p-lo)*100],[(hi-p)*100]],
                    fmt="o", ms=11, color=ACCENT if is_front else MUTED,
                    ecolor=BAR_DIM, elinewidth=1.4, capsize=4, zorder=3)
        ax.annotate(f" {r['model']}\n ${r['cost_per_task']:.3f}/task",
                    (r["cost_per_task"], p*100), color=FG, fontsize=11.5,
                    fontfamily="Courier New", xytext=(8, -4), textcoords="offset points")
    ax.set_xscale("log")
    ax.set_xlabel("cost per task (log)", color=MUTED, fontsize=12)
    ax.set_ylabel("pass rate", color=MUTED, fontsize=12)
    ax.tick_params(colors=MUTED, labelsize=11)
    for s in ax.spines.values(): s.set_color(BAR_DIM)
    ax.grid(color=PANEL, zorder=0)
    fig.savefig(args.out, facecolor=BG)
    print("wrote", args.out)

if __name__ == "__main__":
    ap = argparse.ArgumentParser()
    sub = ap.add_subparsers(dest="cmd", required=True)
    for name, fn in [("ranking", ranking), ("scatter", scatter)]:
        s = sub.add_parser(name)
        s.add_argument("receipts", nargs="+")
        s.add_argument("-o", "--out", required=True)
        s.add_argument("--title", required=True)
        s.add_argument("--subtitle", default="")
        s.set_defaults(fn=fn)
    a = ap.parse_args()
    a.fn(a)
