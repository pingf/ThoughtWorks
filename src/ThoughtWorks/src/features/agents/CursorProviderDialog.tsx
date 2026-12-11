import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import type { GatewayConfig, ModelProtocol, ModelProvider } from "@/bindings";
import { Badge, Button, Dialog, Icon, Input, Select, Spinner } from "dishui/host";
import { useTx } from "@/platform/i18n";
import { T } from "@/ui";
import {
  CURSOR_BASE_URL,
  DEFAULT_CURSOR_MODELS,
  emptyModel,
  gatewayError,
  isCursorProvider,
  protocolLabels,
  type GatewayBackend,
  type ReloadGateway,
  type SaveGateway,
} from "./gateway";
import { GatewaySaveError } from "./GatewayCommon";
import styles from "./Gateway.module.css";

const POLL_INTERVAL_MS = 1500;

function cursorProviderInUse(config: Required<GatewayConfig>, id: string): string | undefined {
  const routes = config.routes.filter((r) => r.targets.some((t) => t.providerId === id)).map((r) => `“${r.name}”`);
  if (!routes.length) return undefined;
  return `${routes.length === 1 ? "Route" : "Routes"} ${routes.join(", ")} still ${routes.length === 1 ? "targets" : "target"} it. Remove those targets in Routes first before unbinding.`;
}

/**
 * Single-account Cursor Provider binding / unbinding dialog (unlocked by official plugin
 * `thoughtworks.cursor-provider`). Only one Cursor provider may be bound at a time;
 * users must unbind the existing Cursor provider before binding another Cursor account.
 */
export function CursorProviderDialog({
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
  const [mode, setMode] = useState<"oauth" | "apiKey">("oauth");
  const [apiKey, setApiKey] = useState("");
  const [session, setSession] = useState<{ sessionId: string; loginUrl: string } | null>(null);
  const [busy, setBusy] = useState(false);
  const [copied, setCopied] = useState(false);
  const [error, setError] = useState<unknown>(null);

  const configRef = useRef(config);
  const sessionRef = useRef(session);
  const protocolRef = useRef(protocol);
  const customNameRef = useRef(customName);

  useEffect(() => {
    configRef.current = config;
    sessionRef.current = session;
    protocolRef.current = protocol;
    customNameRef.current = customName;
  }, [config, session, protocol, customName]);

  const boundProvider = useMemo(
    () => config.providers.find((p) => isCursorProvider(p)) ?? null,
    [config.providers],
  );
  const unbindBlocked = boundProvider ? cursorProviderInUse(config, boundProvider.id) : undefined;

  const cancelPendingSession = useCallback(
    (sessionId: string | null | undefined) => {
      if (sessionId && backend.cursorLoginCancel) {
        void backend.cursorLoginCancel(sessionId).catch(() => {});
      }
    },
    [backend],
  );

  useEffect(() => {
    return () => {
      cancelPendingSession(sessionRef.current?.sessionId);
    };
  }, [cancelPendingSession]);

  const bindCursorProvider = useCallback(
    async ({
      name,
      token,
      baseUrl,
      models,
      chosenProtocol,
    }: {
      name: string;
      token: string;
      baseUrl: string;
      models: string[];
      chosenProtocol: ModelProtocol;
    }) => {
      const latest = configRef.current;
      if (latest.providers.some((p) => isCursorProvider(p))) {
        throw new Error(tx("A Cursor provider is already bound. Unbind it first before binding another account."));
      }
      const modelIds = models.length > 0 ? models : [...DEFAULT_CURSOR_MODELS];
      const providerId = crypto.randomUUID();
      const nextProvider: ModelProvider = {
        id: providerId,
        name: name.trim() || "Cursor",
        protocol: chosenProtocol,
        baseUrl: baseUrl.trim() || CURSOR_BASE_URL,
        enabled: true,
        models: modelIds.map((id) => emptyModel(id)),
        hasApiKey: true,
      };
      await save(
        {
          ...latest,
          providers: [...latest.providers, nextProvider],
        },
        [{ providerId, apiKey: token }],
      );
      setCustomName("");
      setApiKey("");
    },
    [save, tx],
  );

  useEffect(() => {
    if (!session || !backend.cursorLoginPoll) return;
    let alive = true;
    let timer: ReturnType<typeof setTimeout> | null = null;
    const pollOnce = async () => {
      if (!alive) return;
      try {
        const res = await backend.cursorLoginPoll!(session.sessionId);
        if (!alive) return;
        if (res.status === "pending") {
          timer = setTimeout(() => void pollOnce(), POLL_INTERVAL_MS);
          return;
        }
        if (res.status === "failed") {
          setSession(null);
          setError(new Error(res.error));
          return;
        }
        setSession(null);
        setBusy(true);
        try {
          await bindCursorProvider({
            name: customNameRef.current.trim() || res.suggestedName,
            token: res.accessToken,
            baseUrl: res.baseUrl,
            models: res.models,
            chosenProtocol: protocolRef.current,
          });
        } catch (e) {
          setError(e);
        } finally {
          if (alive) setBusy(false);
        }
      } catch (e) {
        if (!alive) return;
        setSession(null);
        setError(e);
      }
    };
    timer = setTimeout(() => void pollOnce(), 300);
    return () => {
      alive = false;
      if (timer) clearTimeout(timer);
    };
  }, [session, backend, bindCursorProvider]);

  const startLogin = async (openBrowser: boolean) => {
    if (boundProvider) {
      setError(new Error(tx("Unbind the existing Cursor provider first before signing in with another account.")));
      return;
    }
    if (!backend.cursorLoginStart) {
      setError(new Error("Cursor provider login is unavailable in this host."));
      return;
    }
    setError(null);
    setCopied(false);
    setBusy(true);
    try {
      const started = await backend.cursorLoginStart(openBrowser);
      setSession(started);
      if (!openBrowser && navigator.clipboard?.writeText) {
        await navigator.clipboard.writeText(started.loginUrl).catch(() => {});
        setCopied(true);
      }
    } catch (e) {
      setError(e);
    } finally {
      setBusy(false);
    }
  };

  const copyLoginUrl = async () => {
    if (!session) return;
    try {
      await navigator.clipboard?.writeText(session.loginUrl);
      setCopied(true);
    } catch {
      setCopied(false);
    }
  };

  const submitManualKey = async () => {
    if (boundProvider) {
      setError(new Error(tx("Unbind the existing Cursor provider first before binding another account.")));
      return;
    }
    const trimmedKey = apiKey.trim();
    if (!trimmedKey) {
      setError(new Error(tx("Enter a Cursor API key or access token.")));
      return;
    }
    setError(null);
    setBusy(true);
    try {
      await bindCursorProvider({
        name: customName.trim() || "Cursor",
        token: trimmedKey,
        baseUrl: CURSOR_BASE_URL,
        models: [...DEFAULT_CURSOR_MODELS],
        chosenProtocol: protocol,
      });
    } catch (e) {
      setError(e);
    } finally {
      setBusy(false);
    }
  };

  const unbindCursorProvider = async () => {
    if (!boundProvider || unbindBlocked) return;
    setError(null);
    setBusy(true);
    try {
      const latest = configRef.current;
      await save({
        ...latest,
        providers: latest.providers.filter((p) => p.id !== boundProvider.id),
      });
    } catch (e) {
      setError(e);
    } finally {
      setBusy(false);
    }
  };

  const handleClose = () => {
    cancelPendingSession(session?.sessionId);
    setSession(null);
    close();
  };

  return (
    <Dialog
      open
      title={tx("Cursor Provider")}
      width={680}
      onClose={handleClose}
      buttons={[
        {
          label: tx("Done"),
          role: "default",
          disabled: busy,
          onClick: handleClose,
        },
      ]}
    >
      <div className={styles.form} data-testid="cursor-provider-dialog">
        <p className={styles.hint}>
          <T>
            Bind one Cursor account as a Model Gateway provider. Because Cursor CLI uses a single active login session
            per machine, unbind the existing Cursor provider first before binding another account.
          </T>
        </p>

        {boundProvider ? (
          <div className={styles.record} data-testid="cursor-provider-bound">
            <div className={styles.row}>
              <div className={styles.grow}>
                <div className={styles.titleLine}>
                  <Icon name="agent-cursor" size={14} />
                  <strong>{boundProvider.name}</strong>
                  <Badge tone="success">
                    <T>Bound</T>
                  </Badge>
                  <Badge>{protocolLabels[boundProvider.protocol]}</Badge>
                  <Badge tone={boundProvider.hasApiKey ? "success" : "warning"}>
                    {boundProvider.hasApiKey ? <T>Key saved</T> : <T>No key</T>}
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
                  onClick={() => void unbindCursorProvider()}
                >
                  {busy ? <T>Unbinding…</T> : <T>Unbind Cursor Provider</T>}
                </Button>
              </div>
            </div>
            {unbindBlocked ? (
              <p className={styles.warning} role="alert">
                {unbindBlocked}
              </p>
            ) : (
              <p className={styles.hint}>
                <T>To bind a different Cursor account, unbind the current provider first.</T>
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
                  aria-label={tx("Cursor provider name")}
                  placeholder={tx("Auto-filled from signed-in Cursor account")}
                  value={customName}
                  disabled={busy || session != null}
                  onChange={(e) => setCustomName(e.target.value)}
                />
              </label>
              <div className={styles.field}>
                <span>
                  <T>Gateway protocol</T>
                </span>
                <Select<ModelProtocol>
                  aria-label={tx("Cursor provider protocol")}
                  disabled={busy || session != null}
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
              <div className={styles.row}>
                <div className={styles.titleLine}>
                  <Icon name="agent-cursor" size={14} />
                  <strong>
                    <T>Sign in to bind Cursor provider</T>
                  </strong>
                </div>
                <div className={styles.actions}>
                  <Button
                    size="small"
                    variant={mode === "oauth" ? "secondary" : "ghost"}
                    disabled={busy || session != null}
                    onClick={() => {
                      setMode("oauth");
                      setError(null);
                    }}
                  >
                    <T>Browser OAuth</T>
                  </Button>
                  <Button
                    size="small"
                    variant={mode === "apiKey" ? "secondary" : "ghost"}
                    disabled={busy || session != null}
                    onClick={() => {
                      setMode("apiKey");
                      setError(null);
                    }}
                  >
                    <T>API Key</T>
                  </Button>
                </div>
              </div>

              {mode === "oauth" ? (
                session ? (
                  <div className={styles.form} style={{ padding: 0 }}>
                    <div className={styles.row}>
                      <span className={styles.titleLine}>
                        <Spinner size={14} />
                        <span>
                          <T>Waiting for Cursor browser sign-in to complete…</T>
                        </span>
                      </span>
                      <div className={styles.actions}>
                        <Button size="small" variant="secondary" onClick={() => void copyLoginUrl()}>
                          {copied ? <T>Copied!</T> : <T>Copy Link</T>}
                        </Button>
                        <Button
                          size="small"
                          variant="ghost"
                          onClick={() => {
                            cancelPendingSession(session.sessionId);
                            setSession(null);
                          }}
                        >
                          <T>Cancel</T>
                        </Button>
                      </div>
                    </div>
                    <code className={styles.code}>{session.loginUrl}</code>
                  </div>
                ) : (
                  <div className={styles.row}>
                    <p className={styles.hint}>
                      <T>Complete login in the browser to bind this Cursor account as your Gateway provider.</T>
                    </p>
                    <div className={styles.actions}>
                      <Button size="small" variant="secondary" disabled={busy} onClick={() => void startLogin(false)}>
                        <T>Get Login Link</T>
                      </Button>
                      <Button size="small" disabled={busy} onClick={() => void startLogin(true)}>
                        <T>Sign in with Browser</T>
                      </Button>
                    </div>
                  </div>
                )
              ) : (
                <div className={styles.form} style={{ padding: 0 }}>
                  <label className={styles.field}>
                    <span>
                      <T>Cursor API Key or Access Token</T>
                    </span>
                    <Input
                      type="password"
                      autoComplete="new-password"
                      aria-label={tx("Cursor API Key")}
                      placeholder="key_... / crsr_..."
                      value={apiKey}
                      disabled={busy}
                      onChange={(e) => setApiKey(e.target.value)}
                    />
                  </label>
                  <div className={styles.row}>
                    <p className={styles.hint}>
                      <T>Stored in your local Model Gateway configuration as your bound Cursor provider.</T>
                    </p>
                    <Button size="small" disabled={busy} onClick={() => void submitManualKey()}>
                      <T>Bind Cursor Provider</T>
                    </Button>
                  </div>
                </div>
              )}
            </div>
          </>
        )}

        {error != null && <GatewaySaveError error={error} reload={reload} close={handleClose} />}
        {error != null && !(typeof error === "object" && error !== null && "kind" in error) && (
          <p role="alert" className={styles.error}>
            {gatewayError(error)}
          </p>
        )}
      </div>
    </Dialog>
  );
}
