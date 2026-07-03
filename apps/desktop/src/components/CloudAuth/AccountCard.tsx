// P6 — the Account/Subscription card the funnel was missing: outside the
// trial banner's moment there was NOWHERE to see your plan or act on it.
// Free/trial users get the plan state + Upgrade (same startCheckout the
// banner uses); paying users get Manage billing (Stripe customer portal).
import { useState } from "react";
import { useTranslation } from "react-i18next";
import { useAuthStore } from "@/hooks/useAuth";
import { startCheckout, openBillingPortal, CheckoutError } from "@/lib/billing";
import { deriveTrialStatus, TRIAL_DURATION_DAYS, TRIAL_STARTED_AT_KEY } from "@/lib/trial";

type Props = {
  subscriptionTier: "free" | "pro" | "team" | "enterprise" | null | undefined;
  email: string | null | undefined;
};

export default function AccountCard({ subscriptionTier, email }: Props) {
  const { t } = useTranslation();
  const accessToken = useAuthStore((s) => s.accessToken);
  const [busy, setBusy] = useState(false);
  const [notice, setNotice] = useState<string | null>(null);

  const tier = subscriptionTier ?? "free";
  const paying = tier !== "free";
  const trial = deriveTrialStatus(localStorage.getItem(TRIAL_STARTED_AT_KEY));

  return (
    <div className="rounded-lg border border-cs-border bg-cs-surface p-4 space-y-3">
      <div className="flex items-center justify-between">
        <h3 className="text-sm font-medium">
          {t("cloud.account.title", "Account & subscription")}
        </h3>
        <span
          className={
            "text-xs px-2 py-0.5 rounded-full " +
            (paying
              ? "bg-cs-accent/20 text-cs-accent"
              : "bg-cs-muted/20 text-cs-muted")
          }
          data-testid="tier-badge"
        >
          {tier.toUpperCase()}
        </span>
      </div>

      {email && <p className="text-xs text-cs-muted">{email}</p>}

      {!paying && trial.state === "active" && (
        <p className="text-xs text-cs-muted">
          {t("cloud.account.trialActive", "Pro trial — {{days}} of {{total}} day(s) left.", {
            days: trial.daysRemaining,
            total: TRIAL_DURATION_DAYS,
          })}
        </p>
      )}
      {!paying && trial.state === "expired" && (
        <p className="text-xs text-amber-400">
          {t("cloud.account.trialExpired", "Your Pro trial has ended — Pro features are locked.")}
        </p>
      )}

      <div className="flex items-center gap-2">
        {!paying ? (
          <button
            className="text-xs px-3 py-1.5 rounded bg-cs-accent text-black font-medium disabled:opacity-50"
            disabled={busy}
            data-testid="account-upgrade"
            onClick={async () => {
              setBusy(true);
              setNotice(null);
              try {
                const result = await startCheckout("pro", accessToken ?? "");
                if (result.kind === "calendly-fallback") {
                  setNotice(result.notice);
                }
              } catch (err) {
                setNotice(
                  err instanceof CheckoutError
                    ? err.message
                    : t("cloud.account.checkoutFailed", "Checkout failed — try again."),
                );
              } finally {
                setBusy(false);
              }
            }}
          >
            {t("cloud.account.upgrade", "Upgrade to Pro")}
          </button>
        ) : (
          <button
            className="text-xs px-3 py-1.5 rounded border border-cs-border disabled:opacity-50"
            disabled={busy}
            data-testid="account-manage-billing"
            onClick={async () => {
              setBusy(true);
              setNotice(null);
              const result = await openBillingPortal(accessToken ?? "");
              if (!result.ok && result.notice) setNotice(result.notice);
              setBusy(false);
            }}
          >
            {t("cloud.account.manage", "Manage billing")}
          </button>
        )}
      </div>

      {notice && <p className="text-xs text-cs-muted">{notice}</p>}
    </div>
  );
}
