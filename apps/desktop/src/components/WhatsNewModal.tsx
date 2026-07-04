// v2.18.0 — "What's new" first-launch-after-upgrade modal.
//
// Fires ONCE per version bump. Reads `localStorage.ato-last-seen-version`;
// if it differs from the current `APP_VERSION` constant below, the modal
// shows. Dismissing or clicking "Got it" stamps the current version
// into localStorage so the modal stays quiet until the next bump.
//
// Why not Tauri's window-open events? The modal needs the React state
// store for theme + Suspense for icons; mounting from <App /> at the
// banner-stack level is the same place the v2.17 TetherApprovalModal
// lives, so we follow that precedent.

import { useEffect, useState } from "react";
import { X, Sparkles, ExternalLink } from "lucide-react";

const APP_VERSION = "2.19.0";
const STORAGE_KEY = "ato-last-seen-version";

interface FeatureBullet {
  icon: string;
  title: string;
  body: string;
}

const FEATURES: FeatureBullet[] = [
  {
    icon: "📊",
    title: "The open-box model router",
    body: "ato bench runs LiveCodeBench-style suites against YOUR keys with execution-verified grading, contamination-clean headlines, and hash-pinned receipts. ato route explain picks a model from your local evidence — paired statistics, Holm-corrected, every warning printed.",
  },
  {
    icon: "🧪",
    title: "Curated suites + GPQA",
    body: "A free 15-task curated sample ships in the repo; Pro pulls the full battle-tested 49. New multiple-choice grading path benches GPQA with answer-key comparison — no code execution.",
  },
  {
    icon: "💳",
    title: "Account & subscription card",
    body: "Settings → Cloud now shows your plan, trial state, and the Upgrade / Manage-billing buttons — checkout and the Stripe customer portal, one click each.",
  },
  {
    icon: "🎯",
    title: "Insights that tell the truth",
    body: "Burn rate, daily spend, and the API/subscription split now read your real dispatch ledger — and billing-true token capture means costs reconcile with your provider consoles (thinking tokens included).",
  },
  {
    icon: "🚀",
    title: "Pro: route apply/watch + regression gates",
    body: "The ato-pro binary dispatches the routed winner (with a hard statistical safety block), watches for verdict changes, and gates CI on paired regression tests. ato pro install.",
  },
];

export default function WhatsNewModal() {
  const [open, setOpen] = useState(false);

  useEffect(() => {
    const seen = localStorage.getItem(STORAGE_KEY);
    // First-time-ever users: don't pop the modal (they see fresh
    // Onboarding instead). Only fire on actual UPGRADE — seen value
    // exists and differs from the current.
    if (seen && seen !== APP_VERSION) {
      setOpen(true);
    } else if (!seen) {
      // Brand-new install — stamp the version so the next upgrade triggers.
      localStorage.setItem(STORAGE_KEY, APP_VERSION);
    }
  }, []);

  const dismiss = () => {
    localStorage.setItem(STORAGE_KEY, APP_VERSION);
    setOpen(false);
  };

  if (!open) return null;

  return (
    <div
      className="fixed inset-0 z-[60] flex items-center justify-center bg-black/70 px-4"
      role="dialog"
      aria-modal="true"
      aria-labelledby="whats-new-title"
      onKeyDown={(e) => {
        if (e.key === "Escape") dismiss();
      }}
      onClick={(e) => {
        if (e.target === e.currentTarget) dismiss();
      }}
    >
      <div className="w-full max-w-lg bg-[#0f0f17] border border-[#2a2a3a] rounded-xl overflow-hidden flex flex-col max-h-[90vh]">
        {/* Header */}
        <div className="flex items-start justify-between gap-3 px-6 py-5 border-b border-[#2a2a3a]">
          <div className="flex items-center gap-3">
            <div className="w-10 h-10 rounded-xl bg-[#00FFB2]/15 flex items-center justify-center shrink-0">
              <Sparkles className="w-5 h-5 text-[#00FFB2]" />
            </div>
            <div>
              <h2 id="whats-new-title" className="text-lg font-semibold text-white">
                What's new in v{APP_VERSION}
              </h2>
              <p className="text-xs text-[#8888a0] mt-0.5">
                The "every AI in one war room" release.
              </p>
            </div>
          </div>
          <button
            onClick={dismiss}
            className="p-1 rounded-md text-[#8888a0] hover:text-white hover:bg-[#16161e] transition-colors shrink-0"
            aria-label="Close"
          >
            <X className="w-4 h-4" />
          </button>
        </div>

        {/* Feature list */}
        <div className="flex-1 overflow-y-auto px-6 py-5 space-y-4">
          {FEATURES.map((f) => (
            <div key={f.title} className="flex gap-3">
              <div className="text-xl shrink-0 leading-tight pt-0.5">{f.icon}</div>
              <div>
                <p className="text-sm font-semibold text-white">{f.title}</p>
                <p className="text-xs text-[#aaaab8] mt-1 leading-relaxed">
                  {f.body}
                </p>
              </div>
            </div>
          ))}
        </div>

        {/* Footer */}
        <div className="flex items-center justify-between gap-3 px-6 py-4 border-t border-[#2a2a3a] bg-[#0a0a0f]">
          <a
            href="https://github.com/WillNigri/Agentic-Tool-Optimization/blob/main/CHANGELOG.md"
            target="_blank"
            rel="noreferrer"
            className="inline-flex items-center gap-1 text-xs text-[#8888a0] hover:text-[#00FFB2] transition-colors"
          >
            Full changelog <ExternalLink className="w-3 h-3" />
          </a>
          <button
            onClick={dismiss}
            className="px-4 py-2 rounded-md bg-[#00FFB2] text-black text-sm font-semibold hover:bg-[#00FFB2]/90 transition-colors"
          >
            Got it
          </button>
        </div>
      </div>
    </div>
  );
}
