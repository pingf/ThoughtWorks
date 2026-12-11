import { useState } from "react";
import type { GatewayConfig, ModelRoute, RouteStrategy, RouteTarget } from "@/bindings";
import { formatMessage, useTx } from "@/platform/i18n";
import { Badge, Button, Checkbox, Dialog, Input, Select } from "dishui/host";
import {
  gatewayConfigBindingIssue,
  isGatewayConflict,
  protocolLabels,
  strategyLabels,
  type ReloadGateway,
  type SaveGateway,
} from "./gateway";
import { GatewayDeleteDialog, GatewayEnabled, GatewaySaveError } from "./GatewayCommon";
import { useGatewayOperation } from "./gatewayState";
import styles from "./Gateway.module.css";

type Editor = { route: ModelRoute; base: Required<GatewayConfig>; creating: boolean };

export function GatewayRoutes({
  config,
  save,
  reload,
}: {
  config: Required<GatewayConfig>;
  save: SaveGateway;
  reload: ReloadGateway;
}) {
  const [editor, setEditor] = useState<Editor | null>(null);
  const [deleting, setDeleting] = useState<{ route: ModelRoute; base: Required<GatewayConfig> } | null>(null);
  const add = () =>
    setEditor({
      base: config,
      creating: true,
      route: {
        id: crypto.randomUUID(),
        name: "",
        enabled: true,
        strategy: "priority",
        targets: [],
      },
    });
  return (
    <div className={styles.section}>
      <div className={styles.sectionHeading}>
        <div>
          <h3>Routes</h3>
          <p className={styles.hint}>
            Choose ordered provider / model targets. Requests use only enabled targets matching their protocol; no
            protocol translation is performed.
          </p>
        </div>
        {config.routes.length > 0 && (
          <Button variant="secondary" size="small" onClick={add}>
            Add route
          </Button>
        )}
      </div>
      {config.routes.length === 0 ? (
        <div className={styles.empty}>
          <p>Create a route to connect an agent to your providers.</p>
          <Button variant="secondary" onClick={add}>
            Add route
          </Button>
        </div>
      ) : (
        <div className={styles.list}>
          {config.routes.map((route) => (
            <section key={route.id} className={styles.record} aria-label={route.name}>
              <div className={styles.row}>
                <div className={styles.grow}>
                  <div className={styles.titleLine}>
                    <strong>{route.name}</strong>
                    <GatewayEnabled enabled={route.enabled} />
                  </div>
                  <p className={styles.hint}>
                    {strategyLabels[route.strategy]} · {route.targets.length} targets
                  </p>
                </div>
                <div className={styles.actions}>
                  <Button
                    variant="secondary"
                    size="small"
                    onClick={() => setEditor({ route, base: config, creating: false })}
                  >
                    Edit
                  </Button>
                  <Button variant="ghost" size="small" onClick={() => setDeleting({ route, base: config })}>
                    Delete…
                  </Button>
                </div>
              </div>
              <ol className={styles.targets}>
                {route.targets.map((target, index) => {
                  const provider = config.providers.find((p) => p.id === target.providerId);
                  return (
                    // oxlint-disable-next-line react/no-array-index-key -- items may repeat or are positional; index is the stable identity
                    <li key={index}>
                      <span>{provider?.name ?? target.providerId}</span>
                      {provider && <Badge>{protocolLabels[provider.protocol]}</Badge>}
                      <code>{target.model}</code>
                      <span className={styles.hint}>
                        Weight {target.weight}
                        {!provider?.enabled ? " · Provider unavailable" : ""}
                      </span>
                    </li>
                  );
                })}
              </ol>
            </section>
          ))}
        </div>
      )}
      {editor && <RouteEditor {...editor} save={save} reload={reload} close={() => setEditor(null)} />}
      {deleting && (
        <GatewayDeleteDialog
          name={deleting.route.name}
          reload={reload}
          close={() => setDeleting(null)}
          consequence="Its agent bindings will also be removed. Close or archive connected sessions for the bound agents, including idle sessions, before deleting; then retry. After saving, new sessions use the original connection."
          remove={() =>
            save({
              ...deleting.base,
              routes: deleting.base.routes.filter((r) => r.id !== deleting.route.id),
              agentBindings: deleting.base.agentBindings.filter((b) => b.routeId !== deleting.route.id),
            })
          }
        />
      )}
    </div>
  );
}

function RouteEditor({
  route,
  base,
  creating,
  save,
  reload,
  close,
}: Editor & {
  save: SaveGateway;
  reload: ReloadGateway;
  close: () => void;
}) {
  const tx = useTx();
  const [draft, setDraft] = useState(route);
  const [removing, setRemoving] = useState<number | null>(null);
  const [validation, setValidation] = useState<string | null>(null);
  const operation = useGatewayOperation();
  const bindingIssue = gatewayConfigBindingIssue({
    ...base,
    routes: creating ? [...base.routes, draft] : base.routes.map((r) => (r.id === draft.id ? draft : r)),
  });
  const changeTarget = (index: number, patch: Partial<RouteTarget>) =>
    setDraft((d) => ({
      ...d,
      targets: d.targets.map((t, i) => (i === index ? { ...t, ...patch } : t)),
    }));
  const move = (index: number, step: number) =>
    setDraft((d) => {
      const targets = [...d.targets];
      const [target] = targets.splice(index, 1);
      if (target) targets.splice(index + step, 0, target);
      return { ...d, targets };
    });
  const submit = () => {
    let problem: string | null = null;
    if (!draft.name.trim()) problem = "Enter a route name.";
    else if (!draft.targets.length) problem = "Add at least one target.";
    else if (draft.targets.length > 64) problem = "Routes support up to 64 targets.";
    else if (new Set(draft.targets.map((t) => JSON.stringify([t.providerId, t.model]))).size !== draft.targets.length)
      problem = "Each provider / model target must be unique.";
    else if (
      draft.targets.some(
        (t) => !base.providers.some((p) => p.id === t.providerId && p.models.some((m) => m.id === t.model)),
      )
    )
      problem = "Each target must select a saved provider and model.";
    else if (draft.targets.some((t) => !Number.isInteger(t.weight) || t.weight < 1 || t.weight > 1_000_000))
      problem = "Weights must be whole numbers between 1 and 1,000,000.";
    setValidation(problem);
    if (problem || bindingIssue) return;
    void operation.run(async () => {
      const next = { ...draft, name: draft.name.trim() };
      await save({
        ...base,
        routes: creating ? [...base.routes, next] : base.routes.map((r) => (r.id === next.id ? next : r)),
      });
      close();
    });
  };
  const nextTarget = base.providers
    .flatMap((p) => p.models.map((m) => ({ providerId: p.id, model: m.id, weight: 1 })))
    .find(
      (candidate) => !draft.targets.some((t) => t.providerId === candidate.providerId && t.model === candidate.model),
    );
  return (
    <Dialog
      open
      title={creating ? "Add route" : formatMessage(tx("Edit {name}"), { name: route.name })}
      width={740}
      onClose={() => {
        if (!operation.pending) close();
      }}
      buttons={[
        { label: "Cancel", role: "cancel", disabled: operation.pending },
        {
          label: operation.pending ? "Saving…" : "Save route",
          role: "default",
          onClick: submit,
          disabled: operation.pending || isGatewayConflict(operation.error),
        },
      ]}
    >
      <div className={styles.form} aria-busy={operation.pending}>
        <fieldset className={styles.fields} disabled={operation.pending}>
          <div className={styles.grid}>
            <label className={styles.field}>
              Route name
              <Input
                aria-label="Route name"
                value={draft.name}
                onChange={(e) => setDraft({ ...draft, name: e.target.value })}
              />
            </label>
            <div className={styles.field}>
              <span>Strategy</span>
              <Select<RouteStrategy>
                aria-label="Strategy"
                value={draft.strategy}
                disabled={operation.pending}
                options={Object.entries(strategyLabels).map(([value, label]) => ({
                  value: value as RouteStrategy,
                  label,
                }))}
                onChange={(strategy) => setDraft({ ...draft, strategy })}
              />
            </div>
          </div>
          <Checkbox
            checked={draft.enabled}
            disabled={operation.pending}
            onChange={(enabled) => setDraft({ ...draft, enabled })}
            label="Route enabled"
          />
          {bindingIssue && (
            <p className={styles.warning} role="alert">
              {bindingIssue}
            </p>
          )}
          <p className={styles.hint}>
            {draft.strategy === "priority"
              ? "Try compatible, enabled targets in the order shown. Move targets to set priority."
              : draft.strategy === "roundRobin"
                ? "Rotate requests across compatible, enabled targets in order."
                : "Distribute requests using relative weights of compatible, enabled targets."}
          </p>
          <p className={styles.hint}>
            Mixed protocols are allowed. Claude Code uses only Anthropic targets; Codex uses only OpenAI targets. Gemini
            targets serve Gemini requests.
          </p>
          <div className={styles.sectionHeading}>
            <h3>Targets</h3>
            <Button
              variant="secondary"
              size="small"
              disabled={!nextTarget || draft.targets.length >= 64}
              onClick={() => nextTarget && setDraft({ ...draft, targets: [...draft.targets, nextTarget] })}
            >
              Add target
            </Button>
          </div>
          {!nextTarget && <p className={styles.hint}>Save another provider / model to add a unique target.</p>}
          {draft.targets.length >= 64 && <p className={styles.hint}>Routes support up to 64 targets.</p>}
          <ol className={styles.targetEditor}>
            {draft.targets.map((target, index) => {
              const provider = base.providers.find((p) => p.id === target.providerId);
              const models = provider?.models ?? [];
              return (
                // oxlint-disable-next-line react/no-array-index-key -- items may repeat or are positional; index is the stable identity
                <li key={index} aria-label={`Target ${index + 1}`}>
                  <span className={styles.ordinal}>{index + 1}</span>
                  <div className={styles.targetFields}>
                    <div className={styles.field}>
                      <span>Provider</span>
                      <Select
                        aria-label={formatMessage(tx("Target {index} provider"), { index: index + 1 })}
                        value={target.providerId}
                        disabled={operation.pending}
                        options={[
                          ...base.providers.map((p) => ({
                            value: p.id,
                            label: p.name,
                            detail: p.enabled
                              ? protocolLabels[p.protocol]
                              : formatMessage(tx("{protocol} · Disabled"), { protocol: protocolLabels[p.protocol] }),
                            disabled: p.models.length === 0,
                          })),
                          ...(!provider
                            ? [
                                {
                                  value: target.providerId,
                                  label: formatMessage(tx("{name} (missing)"), { name: target.providerId }),
                                  disabled: true,
                                },
                              ]
                            : []),
                        ]}
                        onChange={(providerId) =>
                          changeTarget(index, {
                            providerId,
                            model: base.providers.find((p) => p.id === providerId)?.models[0]?.id ?? "",
                          })
                        }
                      />
                    </div>
                    <div className={styles.field}>
                      <span>Model</span>
                      <Select
                        aria-label={formatMessage(tx("Target {index} model"), { index: index + 1 })}
                        value={target.model}
                        disabled={operation.pending}
                        options={[
                          ...models.map((m) => ({ value: m.id, label: m.id })),
                          ...(!models.some((m) => m.id === target.model)
                            ? [
                                {
                                  value: target.model,
                                  label: formatMessage(tx("{name} (missing)"), {
                                    name: target.model || tx("Select model"),
                                  }),
                                  disabled: true,
                                },
                              ]
                            : []),
                        ]}
                        onChange={(model) => changeTarget(index, { model })}
                      />
                    </div>
                    <label className={styles.field}>
                      Weight
                      <Input
                        aria-label={formatMessage(tx("Target {index} weight"), { index: index + 1 })}
                        type="number"
                        min="1"
                        max="1000000"
                        step="1"
                        value={target.weight || ""}
                        onChange={(e) => changeTarget(index, { weight: Number(e.target.value) })}
                      />
                    </label>
                  </div>
                  <div className={styles.actions}>
                    <Button
                      variant="secondary"
                      size="small"
                      aria-label={formatMessage(tx("Move target {index} up"), { index: index + 1 })}
                      disabled={index === 0}
                      onClick={() => move(index, -1)}
                    >
                      ↑
                    </Button>
                    <Button
                      variant="secondary"
                      size="small"
                      aria-label={formatMessage(tx("Move target {index} down"), { index: index + 1 })}
                      disabled={index === draft.targets.length - 1}
                      onClick={() => move(index, 1)}
                    >
                      ↓
                    </Button>
                    <Button
                      variant="ghost"
                      size="small"
                      aria-label={formatMessage(tx("Remove target {index}"), { index: index + 1 })}
                      onClick={() => setRemoving(index)}
                    >
                      Remove…
                    </Button>
                  </div>
                </li>
              );
            })}
          </ol>
        </fieldset>
        {validation && (
          <p className={styles.error} role="alert">
            {validation}
          </p>
        )}
        <GatewaySaveError error={operation.error} reload={reload} close={close} />
      </div>
      {removing !== null && (
        <GatewayDeleteDialog
          name={`${base.providers.find((p) => p.id === draft.targets[removing]?.providerId)?.name ?? "Provider"} / ${draft.targets[removing]?.model}`}
          consequence="The target will be removed when you save this route."
          reload={reload}
          close={() => setRemoving(null)}
          remove={async () => setDraft({ ...draft, targets: draft.targets.filter((_, i) => i !== removing) })}
        />
      )}
    </Dialog>
  );
}
