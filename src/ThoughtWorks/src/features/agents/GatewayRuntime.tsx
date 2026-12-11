import { useState } from "react";
import type {
  GatewayConfig,
  GatewayProxyConfig,
  GatewayProxyMode,
  GatewaySnapshot,
  GatewayStatus,
} from "@/bindings";
import { useTx } from "@/platform/i18n";
import { Badge, Button, Dialog, Input, Select } from "dishui/host";
import { isGatewayConflict, type GatewayBackend, type ReloadGateway, type SaveGateway } from "./gateway";
import { GatewayError, GatewaySaveError } from "./GatewayCommon";
import { useGatewayOperation } from "./gatewayState";
import styles from "./Gateway.module.css";

function normalizeProxy(proxy?: GatewayProxyConfig | null): Required<GatewayProxyConfig> {
  return {
    mode: proxy?.mode ?? "inherit",
    url: proxy?.url ?? "",
    noProxy: proxy?.noProxy ?? "",
  };
}

function redactProxyUrl(raw: string): string {
  const trimmed = raw.trim();
  const sep = trimmed.indexOf("://");
  if (sep < 0) return trimmed;
  const scheme = trimmed.slice(0, sep);
  const rest = trimmed.slice(sep + 3);
  const slash = rest.search(/[/?#]/);
  const authority = slash >= 0 ? rest.slice(0, slash) : rest;
  const suffix = slash >= 0 ? rest.slice(slash) : "";
  const at = authority.lastIndexOf("@");
  const hostport = at >= 0 ? authority.slice(at + 1) : authority;
  return `${scheme}://${hostport}${suffix}`;
}

function proxySummary(proxy: GatewayProxyConfig | undefined, tx: (s: string) => string): string {
  const normalized = normalizeProxy(proxy);
  if (normalized.mode === "direct") return tx("Direct (no proxy)");
  if (normalized.mode === "custom") {
    return normalized.url.trim() ? redactProxyUrl(normalized.url) : tx("Custom proxy");
  }
  return tx("Inherit global proxy");
}

export function GatewayRuntime({
  snapshot,
  backend,
  save,
  reload,
  onStatus,
}: {
  snapshot: GatewaySnapshot & { config: Required<GatewayConfig> };
  backend: GatewayBackend;
  save: SaveGateway;
  reload: ReloadGateway;
  onStatus: (status: GatewayStatus) => void;
}) {
  const tx = useTx();
  const [editing, setEditing] = useState<Required<GatewayConfig> | null>(null);
  const operation = useGatewayOperation();
  const { status, config } = snapshot;
  const toggle = () =>
    void operation.run(async () => onStatus(await (status.running ? backend.stop() : backend.start())));
  return (
    <div className={styles.section}>
      <section className={styles.record} aria-label="Gateway server">
        <div className={styles.row}>
          <div className={styles.grow}>
            <div className={styles.titleLine}>
              <h3>{tx("Internal gateway")}</h3>
              <Badge tone={status.error ? "warning" : status.running ? "success" : undefined}>
                {status.error ? "Error" : status.running ? "Running" : "Stopped"}
              </Badge>
            </div>
            <p className={styles.hint}>
              {status.running
                ? tx("Running internally for bound ThoughtWorks agents. No external port is exposed.")
                : tx("Stopped. Starts automatically on launch for bound ThoughtWorks agents.")}
            </p>
          </div>
          <Button variant="secondary" disabled={operation.pending} onClick={toggle}>
            {operation.pending
              ? status.running
                ? "Stopping…"
                : "Starting…"
              : status.running
                ? "Stop gateway"
                : "Start gateway"}
          </Button>
        </div>
        <GatewayError error={status.error} label="Gateway reported an error" />
        <GatewayError
          error={operation.error}
          label={status.running ? "Could not stop the gateway" : "Could not start the gateway"}
          retry={toggle}
          pending={operation.pending}
        />
      </section>
      <section className={styles.record} aria-label="Gateway settings">
        <div className={styles.row}>
          <div className={styles.grow}>
            <h3>Connection settings</h3>
            <p className={styles.hint}>
              Timeout <span className={styles.number}>{config.settings.timeoutSeconds}</span> seconds ·{" "}
              {tx("Proxy")}: <span className={styles.number}>{proxySummary(config.settings.proxy, tx)}</span>
            </p>
          </div>
          <Button variant="secondary" size="small" disabled={operation.pending} onClick={() => setEditing(config)}>
            Edit settings
          </Button>
        </div>
        <p className={styles.hint}>
          {tx(
            "Timeout and proxy changes apply to subsequent requests. Listening port is managed internally for bound agents only.",
          )}
        </p>
      </section>
      {editing && (
        <SettingsEditor
          base={editing}
          save={save}
          reload={reload}
          close={() => setEditing(null)}
        />
      )}
    </div>
  );
}

function SettingsEditor({
  base,
  save,
  reload,
  close,
}: {
  base: Required<GatewayConfig>;
  save: SaveGateway;
  reload: ReloadGateway;
  close: () => void;
}) {
  const tx = useTx();
  const initialProxy = normalizeProxy(base.settings.proxy);
  const [timeout, setTimeout] = useState(String(base.settings.timeoutSeconds));
  const [proxyMode, setProxyMode] = useState<GatewayProxyMode>(initialProxy.mode);
  const [proxyUrl, setProxyUrl] = useState(initialProxy.url);
  const [noProxy, setNoProxy] = useState(initialProxy.noProxy);
  const [validation, setValidation] = useState<string | null>(null);
  const operation = useGatewayOperation();
  const submit = () => {
    const t = Number(timeout);
    if (!Number.isInteger(t) || t < 1 || t > 3600) {
      setValidation("Timeout must be a whole number between 1 and 3600 seconds.");
      return;
    }
    const trimmedUrl = proxyUrl.trim();
    if (proxyMode === "custom" && !trimmedUrl) {
      setValidation(tx("Proxy URL is required when Custom proxy is selected."));
      return;
    }
    const nextProxy: GatewayProxyConfig = {
      mode: proxyMode,
      url: trimmedUrl,
      noProxy: noProxy.trim(),
    };
    const keepUnset =
      base.settings.proxy === undefined &&
      nextProxy.mode === "inherit" &&
      !nextProxy.url &&
      !nextProxy.noProxy;
    setValidation(null);
    void operation.run(async () => {
      await save({
        ...base,
        settings: keepUnset
          ? { port: base.settings.port, timeoutSeconds: t }
          : { port: base.settings.port, timeoutSeconds: t, proxy: nextProxy },
      });
      close();
    });
  };
  return (
    <Dialog
      open
      title="Gateway connection settings"
      width={460}
      onClose={() => {
        if (!operation.pending) close();
      }}
      buttons={[
        { label: "Cancel", role: "cancel", disabled: operation.pending },
        {
          label: operation.pending ? "Saving…" : "Save settings",
          role: "default",
          disabled: operation.pending || isGatewayConflict(operation.error),
          onClick: submit,
        },
      ]}
    >
      <div className={styles.form} aria-busy={operation.pending}>
        <label className={styles.field}>
          Timeout (seconds)
          <Input
            aria-label="Timeout (seconds)"
            type="number"
            min="1"
            max="3600"
            step="1"
            disabled={operation.pending}
            value={timeout}
            onChange={(e) => setTimeout(e.target.value)}
          />
        </label>
        <label className={styles.field}>
          {tx("Proxy")}
          <Select<GatewayProxyMode>
            aria-label={tx("Proxy")}
            disabled={operation.pending}
            value={proxyMode}
            options={[
              { value: "inherit", label: tx("Inherit global proxy") },
              { value: "direct", label: tx("Direct (no proxy)") },
              { value: "custom", label: tx("Custom proxy") },
            ]}
            onChange={(v) => setProxyMode(v === "direct" || v === "custom" ? v : "inherit")}
          />
        </label>
        {proxyMode === "custom" && (
          <>
            <label className={styles.field}>
              {tx("Proxy URL")}
              <Input
                mono
                aria-label={tx("Proxy URL")}
                disabled={operation.pending}
                placeholder="http://127.0.0.1:7890"
                value={proxyUrl}
                onChange={(e) => setProxyUrl(e.target.value)}
              />
            </label>
            <p className={styles.hint}>
              {tx("HTTP, HTTPS, or SOCKS5 proxy URL (e.g. http://127.0.0.1:7890 or socks5://127.0.0.1:1080).")}
            </p>
            <label className={styles.field}>
              {tx("No proxy")}
              <Input
                mono
                aria-label={tx("No proxy")}
                disabled={operation.pending}
                placeholder="localhost,127.0.0.1,.internal"
                value={noProxy}
                onChange={(e) => setNoProxy(e.target.value)}
              />
            </label>
            <p className={styles.hint}>
              {tx("Comma-separated hosts or domains to bypass this proxy. Defaults to localhost,127.0.0.1,::1.")}
            </p>
          </>
        )}
        {validation && (
          <p className={styles.error} role="alert">
            {validation}
          </p>
        )}
        <GatewaySaveError error={operation.error} reload={reload} close={close} />
      </div>
    </Dialog>
  );
}
