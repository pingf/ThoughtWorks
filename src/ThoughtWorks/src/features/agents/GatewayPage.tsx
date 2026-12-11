import { useCallback, useMemo, useState } from "react";
import type { GatewayConfig, ProviderSecretUpdate } from "@/bindings";
import { Badge, Button, Tabs } from "dishui/host";
import { gatewayBackend, normalizeGatewayConfig, type GatewayBackend } from "./gateway";
import { GatewayError, GatewayLoading } from "./GatewayCommon";
import { GatewayProviders } from "./GatewayProviders";
import { GatewayRoutes } from "./GatewayRoutes";
import { GatewayBindings } from "./GatewayBindings";
import { GatewayRuntime } from "./GatewayRuntime";
import { GatewayUsage } from "./GatewayUsage";
import { GatewayEmbeddings } from "./GatewayEmbeddings";
import { useGatewayResource } from "./gatewayState";
import styles from "./Gateway.module.css";

export function GatewayPage({ backend = gatewayBackend }: { backend?: GatewayBackend }) {
  const [tab, setTab] = useState("providers");
  const resource = useGatewayResource(useCallback(() => backend.snapshot(), [backend]));
  const save = async (config: Required<GatewayConfig>, secrets: ProviderSecretUpdate[] = []) => {
    resource.replace(await backend.save(config, secrets));
  };
  const snapshot = useMemo(
    () =>
      resource.data && {
        ...resource.data,
        config: normalizeGatewayConfig(resource.data.config),
      },
    [resource.data],
  );
  return (
    <div className={styles.body}>
      <div className={styles.row}>
        <div className={styles.titleLine}>
          <h2>Model Gateway</h2>
          {snapshot && (
            <Badge tone={snapshot.status.error ? "warning" : snapshot.status.running ? "success" : undefined}>
              {snapshot.status.error ? "Error" : snapshot.status.running ? "Running" : "Stopped"}
            </Badge>
          )}
        </div>
        <Button
          variant="secondary"
          size="small"
          disabled={resource.loading}
          onClick={() => void resource.reload().catch(() => {})}
        >
          Refresh gateway
        </Button>
      </div>
      {resource.loading && !snapshot && <GatewayLoading label="Loading Model Gateway…" />}
      {resource.loading && snapshot && (
        <p className={styles.hint} role="status">
          Refreshing configuration; showing the previous snapshot.
        </p>
      )}
      <GatewayError
        error={resource.error}
        label={
          snapshot ? "Could not refresh Model Gateway; showing stale configuration" : "Could not load Model Gateway"
        }
        retry={() => void resource.reload().catch(() => {})}
        pending={resource.loading}
      />
      {snapshot && (
        <>
          {tab !== "gateway" && <GatewayError error={snapshot.status.error} label="Gateway reported an error" />}
          <Tabs
            variant="compact"
            className={styles.tabs}
            activeId={tab}
            onSelect={setTab}
            aria-label="Model Gateway sections"
            items={[
              { id: "providers", label: "Providers" },
              { id: "routes", label: "Routes" },
              { id: "agents", label: "Agent bindings" },
              { id: "gateway", label: "Gateway" },
              { id: "usage", label: "Usage" },
              { id: "knowledge", label: "Knowledge" },
            ]}
          />
          <div className={styles.content} role="region" aria-label={`Model Gateway ${tab}`}>
            {tab === "providers" && (
              <GatewayProviders config={snapshot.config} backend={backend} save={save} reload={resource.reload} />
            )}
            {tab === "routes" && <GatewayRoutes config={snapshot.config} save={save} reload={resource.reload} />}
            {tab === "agents" && (
              <GatewayBindings config={snapshot.config} backend={backend} save={save} reload={resource.reload} />
            )}
            {tab === "gateway" && (
              <GatewayRuntime
                snapshot={snapshot}
                backend={backend}
                save={save}
                reload={resource.reload}
                onStatus={(status) => resource.replace((current) => current && { ...current, status })}
              />
            )}
            {tab === "usage" && <GatewayUsage config={snapshot.config} backend={backend} />}
            {tab === "knowledge" && <GatewayEmbeddings config={snapshot.config} save={save} reload={resource.reload} />}
          </div>
        </>
      )}
    </div>
  );
}
