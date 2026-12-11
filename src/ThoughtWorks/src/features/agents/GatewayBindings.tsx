import { useCallback, useState } from "react";
import type { GatewayConfig } from "@/bindings";
import { formatMessage, useTx } from "@/platform/i18n";
import { Badge, Button, Dialog, Select } from "dishui/host";
import {
  agentGatewayProtocol,
  compatibleGatewayModelsCount,
  DYNAMIC_GATEWAY_BINDING,
  gatewayBindingIssue,
  gatewayBindingSessionHint,
  gatewayDynamicBindingIssue,
  isGatewayConflict,
  protocolLabels,
  type GatewayBackend,
  type ReloadGateway,
  type SaveGateway,
} from "./gateway";
import { GatewayError, GatewayLoading, GatewaySaveError } from "./GatewayCommon";
import { useGatewayOperation, useGatewayResource } from "./gatewayState";
import styles from "./Gateway.module.css";

const nativeAgents = [
  { id: "claude", name: "Claude Code" },
  { id: "codex", name: "Codex" },
  { id: "thought-agent", name: "ThoughtWorker" },
];

export function GatewayBindings({
  config,
  backend,
  save,
  reload,
}: {
  config: Required<GatewayConfig>;
  backend: GatewayBackend;
  save: SaveGateway;
  reload: ReloadGateway;
}) {
  const agents = useGatewayResource(useCallback(() => backend.agents(), [backend]));
  const [editing, setEditing] = useState<{ id: string; name: string; base: Required<GatewayConfig> } | null>(null);
  const list = [...nativeAgents, ...(agents.data ?? []).filter((a) => !nativeAgents.some((n) => n.id === a.id))];
  return (
    <div className={styles.section}>
      <div className={styles.sectionHeading}>
        <div>
          <h3>Agent bindings</h3>
          <p className={styles.hint}>
            Claude Code uses Anthropic targets; Codex and ThoughtWorker use OpenAI targets. Protocol translation is not
            supported.
          </p>
        </div>
        <Button
          variant="secondary"
          size="small"
          disabled={agents.loading}
          onClick={() => void agents.reload().catch(() => {})}
        >
          Refresh agents
        </Button>
      </div>
      {agents.loading && !agents.data && <GatewayLoading label="Loading available agents…" />}
      {agents.loading && agents.data && (
        <p className={styles.hint} role="status">
          Refreshing agents; showing the previous list.
        </p>
      )}
      <GatewayError
        error={agents.error}
        label={
          agents.data
            ? "Could not refresh agents; showing the previous list"
            : "Could not load other agents; built-in gateway choices are still available"
        }
        retry={() => void agents.reload().catch(() => {})}
        pending={agents.loading}
      />
      <div className={styles.list}>
        {list.map((agent) => {
          const supported = agent.id === "claude" || agent.id === "codex" || agent.id === "thought-agent";
          const binding = supported ? config.agentBindings.find((b) => b.agentId === agent.id) : undefined;
          const isDynamic = binding?.routeId === DYNAMIC_GATEWAY_BINDING;
          const route = !isDynamic ? config.routes.find((r) => r.id === binding?.routeId) : undefined;
          const issue = isDynamic
            ? gatewayDynamicBindingIssue(config, agent.id)
            : route
              ? gatewayBindingIssue(config, route, agent.id)
              : "Route missing";
          const protocol = agentGatewayProtocol(agent.id);
          const requiredProtocol = protocol ? protocolLabels[protocol] : "compatible";
          return (
            <section className={styles.record} key={agent.id} aria-label={agent.name}>
              <div className={styles.row}>
                <div className={styles.grow}>
                  <div className={styles.titleLine}>
                    <strong>{agent.name}</strong>
                    <Badge tone={binding ? (issue ? "warning" : "success") : undefined}>
                      {binding
                        ? issue
                          ? "Route unavailable"
                          : isDynamic
                            ? "Gateway (dynamic)"
                            : "Gateway route"
                        : "Original connection"}
                    </Badge>
                  </div>
                  <p className={styles.hint}>
                    {supported
                      ? binding
                        ? isDynamic
                          ? `All enabled ${requiredProtocol} models & routes${issue ? ` · ${issue}` : ""}`
                          : route
                            ? `${route.name}${issue ? ` · ${issue}` : ""}`
                            : `Missing route: ${binding.routeId}`
                        : "Uses the agent’s existing connection."
                      : "Gateway routing is available only for Claude Code, Codex, and ThoughtWorker. This agent keeps its existing call path."}
                  </p>
                </div>
                {supported && (
                  <Button variant="secondary" size="small" onClick={() => setEditing({ ...agent, base: config })}>
                    Choose route
                  </Button>
                )}
              </div>
            </section>
          );
        })}
      </div>
      {editing && <BindingEditor {...editing} save={save} reload={reload} close={() => setEditing(null)} />}
    </div>
  );
}

function BindingEditor({
  id,
  name,
  base,
  save,
  reload,
  close,
}: {
  id: string;
  name: string;
  base: Required<GatewayConfig>;
  save: SaveGateway;
  reload: ReloadGateway;
  close: () => void;
}) {
  const tx = useTx();
  const [routeId, setRouteId] = useState(base.agentBindings.find((b) => b.agentId === id)?.routeId ?? "");
  const operation = useGatewayOperation();
  const protocol = agentGatewayProtocol(id);
  const requiredProtocol = protocol ? protocolLabels[protocol] : "compatible";
  const compatibleModelCount = compatibleGatewayModelsCount(base, id);
  const dynamicIssue = gatewayDynamicBindingIssue(base, id);
  const compatibleRoutes = base.routes.filter((route) => !gatewayBindingIssue(base, route, id));
  const incompatibleRoutes = base.routes
    .map((route) => ({ route, issue: gatewayBindingIssue(base, route, id) }))
    .filter((entry): entry is { route: (typeof base.routes)[number]; issue: string } => entry.issue !== null);
  const isDynamicSelected = routeId === DYNAMIC_GATEWAY_BINDING;
  const selected = !isDynamicSelected ? base.routes.find((route) => route.id === routeId) : undefined;
  const selectedIssue = isDynamicSelected
    ? dynamicIssue
    : selected
      ? gatewayBindingIssue(base, selected, id)
      : "Route missing";
  return (
    <Dialog
      open
      title={formatMessage(tx("Route for {name}"), { name })}
      width={440}
      onClose={() => {
        if (!operation.pending) close();
      }}
      buttons={[
        { label: "Cancel", role: "cancel", disabled: operation.pending },
        {
          label: operation.pending ? "Saving…" : "Save binding",
          role: "default",
          disabled: operation.pending || isGatewayConflict(operation.error),
          onClick: () =>
            void operation.run(async () => {
              if (routeId && selectedIssue)
                throw new Error(
                  isDynamicSelected
                    ? `Enable at least one ${requiredProtocol} provider with a saved model, or choose the original connection.`
                    : `Choose an enabled route with an enabled ${requiredProtocol} target, or the original connection.`,
                );
              await save({
                ...base,
                agentBindings: [
                  ...base.agentBindings.filter((b) => b.agentId !== id),
                  ...(routeId ? [{ agentId: id, routeId }] : []),
                ],
              });
              close();
            }),
        },
      ]}
    >
      <div className={styles.form} aria-busy={operation.pending}>
        <div className={styles.field}>
          <span>Route</span>
          <Select
            aria-label={formatMessage(tx("{name} route"), { name })}
            value={routeId}
            disabled={operation.pending}
            options={[
              { value: "", label: "Original connection" },
              ...(!dynamicIssue || isDynamicSelected
                ? [
                    {
                      value: DYNAMIC_GATEWAY_BINDING,
                      label: "All compatible models & routes (Dynamic)",
                      detail: dynamicIssue ?? `${compatibleModelCount} ${requiredProtocol} models`,
                      disabled: Boolean(dynamicIssue),
                    },
                  ]
                : []),
              ...compatibleRoutes.map((r) => ({
                value: r.id,
                label: r.name,
                detail: formatMessage(tx("{requiredProtocol} targets"), { requiredProtocol }),
              })),
              ...(routeId && !isDynamicSelected && selectedIssue
                ? [
                    {
                      value: routeId,
                      label: selected?.name ?? formatMessage(tx("{name} (missing)"), { name: routeId }),
                      detail: selectedIssue,
                      disabled: true,
                    },
                  ]
                : []),
            ]}
            onChange={setRouteId}
          />
        </div>
        <p className={styles.hint}>
          Choose Dynamic to switch freely among all enabled {requiredProtocol} provider models and routes inside the
          agent, or choose a specific default route. Mixed routes use only their {requiredProtocol} targets.
        </p>
        <p className={styles.hint}>{gatewayBindingSessionHint}</p>
        <p className={styles.hint}>
          After saving, new sessions use the selected route. Select Original connection to remove this binding.
        </p>
        {compatibleRoutes.length === 0 && dynamicIssue && (
          <p className={styles.hint}>
            Enable a {requiredProtocol} provider with a saved model in Providers, or create an enabled route in Routes.
          </p>
        )}
        {incompatibleRoutes.length > 0 && (
          <div className={styles.hint}>
            <strong>{tx("Unavailable routes")}</strong>
            {incompatibleRoutes.map(({ route, issue }) => (
              <div key={route.id}>
                {route.name} · {tx(issue)}
              </div>
            ))}
          </div>
        )}
        <GatewaySaveError error={operation.error} reload={reload} close={close} />
      </div>
    </Dialog>
  );
}
