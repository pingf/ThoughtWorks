import { useEffect, useState } from "react";
import clsx from "clsx";
import { Button, Icon, IconButton, Select, Spinner, type SelectOption } from "dishui/host";
import { useTx } from "@/platform/i18n";
import { T } from "@/ui";
import { authenticateAgent, loadAuthStatus, logoutAgent, useAgents } from "./store";
import styles from "./AntigravityStatusBar.module.css";

const DEFAULT_METHODS: SelectOption[] = [
  {
    value: "cursor_login",
    label: "Log in with Cursor",
    detail: "Sign in with your Cursor account in a browser",
  },
];

function formatCursorTier(tier: string | null | undefined): string | null {
  const trimmed = tier?.trim();
  if (!trimmed) return null;
  return /^cursor\b/i.test(trimmed) ? trimmed : `Cursor ${trimmed}`;
}

/**
 * Native Cursor CLI account, subscription tier, and in-IDE login/logout bar.
 * Shown in the Agent panel (HomeEditor) when Cursor is selected and in Settings › Agents.
 */
export function CursorStatusBar({
  provider = "cursor",
  compact = false,
}: {
  provider?: string;
  compact?: boolean;
}) {
  const tx = useTx();
  const status = useAgents((s) => s.authStatus.get(provider));
  const busy = useAgents((s) => s.authBusy.has(provider));
  const error = useAgents((s) => s.authError.get(provider));
  const [selectedMethod, setSelectedMethod] = useState("cursor_login");
  const [action, setAction] = useState<"check" | "signin" | "signout">("check");

  useEffect(() => {
    if (!status && !busy && !error) {
      void loadAuthStatus(provider);
    }
  }, [provider, status, busy, error]);

  const methodOptions: SelectOption[] = status?.methods.length
    ? status.methods.map((m) => ({ value: m.id, label: m.name, detail: m.description ?? undefined }))
    : DEFAULT_METHODS;

  const activeMethod = methodOptions.some((m) => m.value === selectedMethod)
    ? selectedMethod
    : (methodOptions[0]?.value ?? "cursor_login");

  const tierLabel = status?.authenticated ? formatCursorTier(status.tier) : null;

  const busyText =
    action === "signin" ? (
      <T>Signing in…</T>
    ) : action === "signout" ? (
      <T>Signing out…</T>
    ) : (
      <T>Checking…</T>
    );

  return (
    <div className={clsx(styles.panel, compact && styles.compact)} data-testid="cursor-status-bar">
      <div className={styles.header}>
        <span className={styles.identity}>
          <Icon name="agent-cursor" size={14} />
          <span className={styles.tier}>{tierLabel ?? <T>Cursor</T>}</span>
          {status?.authenticated && status.account && (
            <span className={styles.account} title={status.account}>
              {status.account}
            </span>
          )}
          {status?.version && <span className={styles.version}>v{status.version}</span>}
          {status && !status.authenticated && (
            <span className={styles.badgeSignedOut}>
              <T>Not signed in</T>
            </span>
          )}
        </span>

        <span className={styles.actions}>
          {busy ? (
            <span className={styles.busy}>
              <Spinner size={12} />
              {busyText}
            </span>
          ) : status?.authenticated ? (
            <>
              <IconButton
                size="small"
                icon="refresh"
                title={tx("Refresh account status")}
                aria-label={tx("Refresh account status")}
                onClick={() => {
                  setAction("check");
                  void loadAuthStatus(provider);
                }}
              />
              {status.canLogout && (
                <Button
                  size="small"
                  variant="secondary"
                  onClick={() => {
                    setAction("signout");
                    void logoutAgent(provider);
                  }}
                >
                  <T>Sign Out</T>
                </Button>
              )}
            </>
          ) : (
            <>
              {methodOptions.length > 1 && (
                <Select
                  aria-label={tx("Sign-in method")}
                  value={activeMethod}
                  options={methodOptions}
                  onChange={(v) => {
                    if (v) setSelectedMethod(v);
                  }}
                />
              )}
              <IconButton
                size="small"
                icon="refresh"
                title={tx("Refresh account status")}
                aria-label={tx("Refresh account status")}
                onClick={() => {
                  setAction("check");
                  void loadAuthStatus(provider);
                }}
              />
              <Button
                size="small"
                onClick={() => {
                  setAction("signin");
                  void authenticateAgent(provider, activeMethod);
                }}
              >
                <T>Sign In</T>
              </Button>
            </>
          )}
        </span>
      </div>

      {error && <div className={styles.error}>{error}</div>}
    </div>
  );
}
