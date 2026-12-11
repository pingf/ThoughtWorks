import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import type { GatewayConfig, KiroProviderStatus, ModelProtocol, ModelProvider } from "@/bindings";
import { Badge, Button, Dialog, Icon, Input, Select, Spinner } from "dishui/host";
import { useTx } from "@/platform/i18n";
import { T } from "@/ui";
import {
  DEFAULT_KIRO_MODELS,
  KIRO_BASE_URL,
  emptyModel,
  gatewayError,
  isKiroProvider,
  protocolLabels,
  type GatewayBackend,
  type ReloadGateway,
  type SaveGateway,
} from "./gateway";
import { GatewaySaveError } from "./GatewayCommon";
import styles from "./Gateway.module.css";

type KiroLoginMethod = "free" | "pro" | "google" | "github";

function kiroProviderInUse(config: Required<GatewayConfig>, id: string): string | undefined {
  const routes = config.routes.filter((r) => r.targets.some((t) => t.providerId === id)).map((r) => `“${r.name}”`);
  if (!routes.length) return undefined;
  return `${routes.length === 1 ? "Route" : "Routes"} ${routes.join(", ")} still ${routes.length === 1 ? "targets" : "target"} it. Remove those targets in Routes first before unbinding.`;
}

/**
 * Single-account Kiro Provider binding / unbinding dialog (unlocked by official plugin
 * `thoughtworks.kiro-provider`). Only one Kiro provider may be bound at a time;
 * users must unbind the existing Kiro provider before binding another Kiro account.
 */
export function KiroProviderDialog({
  config,
  backend,
  save,
  reload,
  close,
}: {
  config: Required<GatewayConfig>;
  backend: GatewayBackend;
  save: SaveGateway;
  reload: ReloadGateway;
  close: () => void;
}) {
  const tx = useTx();
  const [protocol, setProtocol] = useState<ModelProtocol>("openAi");
  const [customName, setCustomName] = useState("");
  const [method, setMethod] = useState<KiroLoginMethod>("free");
  const [startUrl, setStartUrl] = useState("");
  const [region, setRegion] = useState("");
  const [status, setStatus] = useState<KiroProviderStatus | null>(null);
  const [checking, setChecking] = useState(
    () => !config.providers.some((p) => isKiroProvider(p)) && Boolean(backend.kiroStatus),
  );
  const [refreshTick, setRefreshTick] = useState(0);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<unknown>(null);

  const configRef = useRef(config);
  const protocolRef = useRef(protocol);
  const customNameRef = useRef(customName);

  useEffect(() => {
    configRef.current = config;
    protocolRef.current = protocol;
    customNameRef.current = customName;
  }, [config, protocol, customName]);

  const boundProvider = useMemo(
    () => config.providers.find((p) => isKiroProvider(p)) ?? null,
    [config.providers],
  );
  const unbindBlocked = boundProvider ? kiroProviderInUse(config, boundProvider.id) : undefined;

  const triggerRefreshStatus = useCallback(() => {
    if (!backend.kiroStatus) return;
    setChecking(true);
    setError(null);
    setRefreshTick((n) => n + 1);
  }, [backend]);

  useEffect(() => {
    if (boundProvider || !backend.kiroStatus) return;
    let alive = true;
    backend
      .kiroStatus()
      .then((next) => {
        if (!alive) return;
        setStatus(next);
        setError(null);
      })
      .catch((e) => {
        if (!alive) return;
        setStatus(null);
        setError(e);
      })
      .finally(() => {
        if (alive) setChecking(false);
      });
    return () => {
      alive = false;
    };
  }, [boundProvider, backend, refreshTick]);

  const bindKiroProvider = useCallback(
    async (resolved: KiroProviderStatus) => {
      const latest = configRef.current;
      if (latest.providers.some((p) => isKiroProvider(p))) {
        throw new Error(tx("A Kiro provider is already bound. Unbind it first before binding another account."));
      }
      const modelIds = resolved.models.length > 0 ? resolved.models : [...DEFAULT_KIRO_MODELS];
      const providerId = crypto.randomUUID();
      const nextProvider: ModelProvider = {
        id: providerId,
        name: customNameRef.current.trim() || resolved.suggestedName || "Kiro",
        protocol: protocolRef.current,
        baseUrl: resolved.baseUrl.trim() || KIRO_BASE_URL,
        enabled: true,
        models: modelIds.map((id) => emptyModel(id)),
        hasApiKey: false,
      };
      await save(
        {
          ...latest,
          providers: [...latest.providers, nextProvider],
        },
        [],
      );
      setCustomName("");
    },
    [save, tx],
  );

  const bindCurrentSession = async () => {
    if (boundProvider) {
      setError(new Error(tx("Unbind the existing Kiro provider first before binding another account.")));
      return;
    }
    if (!status?.authenticated) {
      setError(new Error(tx("Sign in to Kiro CLI first before binding.")));
      return;
    }
    setError(null);
    setBusy(true);
    try {
      await bindKiroProvider(status);
    } catch (e) {
      setError(e);
    } finally {
      setBusy(false);
    }
  };

  const signInAndBind = async () => {
    if (boundProvider) {
      setError(new Error(tx("Unbind the existing Kiro provider first before signing in with another account.")));
      return;
    }
    if (!backend.kiroLogin) {
      setError(new Error("Kiro provider login is unavailable in this host."));
      return;
    }
    setError(null);
    setBusy(true);
    try {
      const resolved = await backend.kiroLogin(
        method,
        method === "pro" ? startUrl.trim() || null : null,
        method === "pro" ? region.trim() || null : null,
      );
      setStatus(resolved);
      if (!resolved.authenticated) {
        throw new Error(tx("Kiro sign-in did not complete. Please finish authentication in the browser and try again."));
      }
      await bindKiroProvider(resolved);
    } catch (e) {
      setError(e);
    } finally {
      setBusy(false);
    }
  };

  const signOutLocalSession = async () => {
    if (!backend.kiroLogout) {
      setError(new Error("Kiro logout is unavailable in this host."));
      return;
    }
    setError(null);
    setBusy(true);
    try {
      await backend.kiroLogout();
      setStatus({
        authenticated: false,
        account: null,
        accountType: null,
        startUrl: null,
        region: null,
        suggestedName: "Kiro",
        baseUrl: KIRO_BASE_URL,
        models: [],
      });
    } catch (e) {
      setError(e);
    } finally {
      setBusy(false);
    }
  };

  const unbindKiroProvider = async (alsoLogout: boolean) => {
    if (!boundProvider || unbindBlocked) return;
    setError(null);
    setBusy(true);
    try {
      if (alsoLogout && backend.kiroLogout) {
        await backend.kiroLogout();
      }
      if (backend.kiroStatus) {
        setChecking(true);
      }
      const latest = configRef.current;
      await save({
        ...latest,
        providers: latest.providers.filter((p) => p.id !== boundProvider.id),
      });
    } catch (e) {
      setChecking(false);
      setError(e);
    } finally {
      setBusy(false);
    }
  };

  return (
    <Dialog
      open
      title={tx("Kiro Provider")}
      width={680}
      onClose={() => {
        if (!busy) close();
      }}
      buttons={[
        {
          label: tx("Done"),
          role: "default",
          disabled: busy,
          onClick: close,
        },
      ]}
    >
      <div className={styles.form} data-testid="kiro-provider-dialog">
        <p className={styles.hint}>
          <T>
            Bind one Kiro account as a Model Gateway provider via local Kiro CLI. Because Kiro CLI maintains a single
            active login session per machine, unbind the existing Kiro provider first before binding another account.
          </T>
        </p>

        {boundProvider ? (
          <div className={styles.record} data-testid="kiro-provider-bound">
            <div className={styles.row}>
              <div className={styles.grow}>
                <div className={styles.titleLine}>
                  <Icon name="agent-kiro" size={14} />
                  <strong>{boundProvider.name}</strong>
                  <Badge tone="success">
                    <T>Bound</T>
                  </Badge>
                  <Badge>{protocolLabels[boundProvider.protocol]}</Badge>
                  <Badge tone="success">
                    <T>Kiro CLI session</T>
                  </Badge>
                </div>
                <p className={styles.code}>{boundProvider.baseUrl}</p>
                <p className={styles.hint}>{boundProvider.models.length} models</p>
              </div>
              <div className={styles.actions}>
                <Button
                  size="small"
                  variant="secondary"
                  disabled={busy || Boolean(unbindBlocked)}
                  onClick={() => void unbindKiroProvider(false)}
                >
                  {busy ? <T>Unbinding…</T> : <T>Unbind Kiro Provider</T>}
                </Button>
                {backend.kiroLogout && (
                  <Button
                    size="small"
                    variant="ghost"
                    disabled={busy || Boolean(unbindBlocked)}
                    onClick={() => void unbindKiroProvider(true)}
                  >
                    <T>Unbind &amp; Sign Out</T>
                  </Button>
                )}
              </div>
            </div>
            {unbindBlocked ? (
              <p className={styles.warning} role="alert">
                {unbindBlocked}
              </p>
            ) : (
              <p className={styles.hint}>
                <T>To bind a different Kiro account, unbind the current provider first.</T>
              </p>
            )}
          </div>
        ) : (
          <>
            <div className={styles.grid}>
              <label className={styles.field}>
                <span>
                  <T>Provider name (optional)</T>
                </span>
                <Input
                  aria-label={tx("Kiro provider name")}
                  placeholder={tx("Auto-filled from signed-in Kiro account")}
                  value={customName}
                  disabled={busy}
                  onChange={(e) => setCustomName(e.target.value)}
                />
              </label>
              <div className={styles.field}>
                <span>
                  <T>Gateway protocol</T>
                </span>
                <Select<ModelProtocol>
                  aria-label={tx("Kiro provider protocol")}
                  disabled={busy}
                  value={protocol}
                  options={[
                    { value: "openAi", label: "OpenAI (Codex / ThoughtWorker / API)" },
                    { value: "anthropic", label: "Anthropic (Claude Code)" },
                  ]}
                  onChange={(next) => {
                    if (next) setProtocol(next);
                  }}
                />
              </div>
            </div>

            <div className={styles.record}>
              {checking ? (
                <div className={styles.row}>
                  <span className={styles.titleLine}>
                    <Spinner size={14} />
                    <span>
                      <T>Checking local Kiro CLI session…</T>
                    </span>
                  </span>
                </div>
              ) : status?.authenticated ? (
                <div className={styles.form} style={{ padding: 0 }} data-testid="kiro-session-active">
                  <div className={styles.row}>
                    <div className={styles.grow}>
                      <div className={styles.titleLine}>
                        <Icon name="agent-kiro" size={14} />
                        <strong>{status.account ?? tx("Signed in to Kiro CLI")}</strong>
                        <Badge tone="success">
                          <T>Signed in</T>
                        </Badge>
                        {status.accountType && <Badge>{status.accountType}</Badge>}
                        {status.region && <Badge>{status.region}</Badge>}
                      </div>
                      <p className={styles.hint}>
                        {status.models.length > 0
                          ? `${status.models.length} models discovered via Kiro CLI`
                          : tx("Ready to bind the active Kiro CLI session as your Gateway provider.")}
                      </p>
                    </div>
                    <div className={styles.actions}>
                      {backend.kiroLogout && (
                        <Button size="small" variant="ghost" disabled={busy} onClick={() => void signOutLocalSession()}>
                          <T>Sign Out &amp; Switch</T>
                        </Button>
                      )}
                      <Button size="small" disabled={busy} onClick={() => void bindCurrentSession()}>
                        {busy ? <T>Binding…</T> : <T>Bind Kiro Provider</T>}
                      </Button>
                    </div>
                  </div>
                </div>
              ) : (
                <div className={styles.form} style={{ padding: 0 }} data-testid="kiro-login-form">
                  <div className={styles.row}>
                    <div className={styles.titleLine}>
                      <Icon name="agent-kiro" size={14} />
                      <strong>
                        <T>Sign in to bind Kiro provider</T>
                      </strong>
                    </div>
                    <Button size="small" variant="ghost" disabled={busy || checking} onClick={triggerRefreshStatus}>
                      <T>Refresh Status</T>
                    </Button>
                  </div>

                  <div className={styles.field}>
                    <span>
                      <T>Sign-in method</T>
                    </span>
                    <Select<KiroLoginMethod>
                      aria-label={tx("Kiro sign-in method")}
                      disabled={busy}
                      value={method}
                      options={[
                        { value: "free", label: "Free — AWS Builder ID" },
                        { value: "pro", label: "Pro — IAM Identity Center" },
                        { value: "google", label: "Google" },
                        { value: "github", label: "GitHub" },
                      ]}
                      onChange={(next) => {
                        if (next) setMethod(next);
                      }}
                    />
                  </div>

                  {method === "pro" && (
                    <div className={styles.grid}>
                      <label className={styles.field}>
                        <span>
                          <T>Identity Provider Start URL (optional)</T>
                        </span>
                        <Input
                          aria-label={tx("Kiro Identity Provider Start URL")}
                          placeholder="https://d-xxxxxxxxxx.awsapps.com/start"
                          value={startUrl}
                          disabled={busy}
                          onChange={(e) => setStartUrl(e.target.value)}
                        />
                      </label>
                      <label className={styles.field}>
                        <span>
                          <T>AWS Region (optional)</T>
                        </span>
                        <Input
                          aria-label={tx("Kiro AWS Region")}
                          placeholder="us-east-1"
                          value={region}
                          disabled={busy}
                          onChange={(e) => setRegion(e.target.value)}
                        />
                      </label>
                    </div>
                  )}

                  <div className={styles.row}>
                    <p className={styles.hint}>
                      <T>Runs local kiro-cli login in your browser and binds the account automatically once signed in.</T>
                    </p>
                    <Button size="small" disabled={busy} onClick={() => void signInAndBind()}>
                      {busy ? (
                        <span className={styles.titleLine}>
                          <Spinner size={12} />
                          <T>Signing in…</T>
                        </span>
                      ) : (
                        <T>Sign in &amp; Bind Kiro</T>
                      )}
                    </Button>
                  </div>
                </div>
              )}
            </div>
          </>
        )}

        {error != null && <GatewaySaveError error={error} reload={reload} close={close} />}
        {error != null && !(typeof error === "object" && error !== null && "kind" in error) && (
          <p role="alert" className={styles.error}>
            {gatewayError(error)}
          </p>
        )}
      </div>
    </Dialog>
  );
}
