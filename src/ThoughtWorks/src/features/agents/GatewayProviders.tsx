import { useState } from "react";
import type { GatewayConfig, GatewayModel, ModelProtocol, ModelProvider, ProviderProbe } from "@/bindings";
import { formatMessage, useTx } from "@/platform/i18n";
import { usePlugins } from "@/features/plugins/store";
import { Badge, Button, Checkbox, Dialog, Icon, Input, Select } from "dishui/host";
import {
  CURSOR_PROVIDER_PLUGIN_ID,
  KIRO_PROVIDER_PLUGIN_ID,
  emptyModel,
  gatewayConfigBindingIssue,
  isCursorProvider,
  isGatewayConflict,
  isKiroProvider,
  priceFields,
  protocolLabels,
  type GatewayBackend,
  type ReloadGateway,
  type SaveGateway,
} from "./gateway";
import { CursorProviderDialog } from "./CursorProviderDialog";
import { KiroProviderDialog } from "./KiroProviderDialog";
import { GatewayDeleteDialog, GatewayEnabled, GatewayError, GatewaySaveError } from "./GatewayCommon";
import { useGatewayOperation } from "./gatewayState";
import styles from "./Gateway.module.css";

function useOfficialProviderPluginEnabled(pluginId: string): boolean {
  return usePlugins((s) =>
    s.plugins.some(
      (p) =>
        p.id === pluginId &&
        p.enabled &&
        (p.status === "active" || p.status === "static" || p.status === "inactive"),
    ),
  );
}

function useCursorProviderEnabled(): boolean {
  return useOfficialProviderPluginEnabled(CURSOR_PROVIDER_PLUGIN_ID);
}

function useKiroProviderEnabled(): boolean {
  return useOfficialProviderPluginEnabled(KIRO_PROVIDER_PLUGIN_ID);
}

type Editor = { provider: ModelProvider; base: Required<GatewayConfig>; creating: boolean };

/** Why `id` cannot be deleted: the routes whose targets still use it. */
function providerInUse(config: Required<GatewayConfig>, id: string): string | undefined {
  const routes = config.routes.filter((r) => r.targets.some((t) => t.providerId === id)).map((r) => `“${r.name}”`);
  if (!routes.length) return undefined;
  return `${routes.length === 1 ? "Route" : "Routes"} ${routes.join(", ")} still ${routes.length === 1 ? "targets" : "target"} it. Remove those targets in Routes first.`;
}

export function GatewayProviders({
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
  const cursorProviderEnabled = useCursorProviderEnabled();
  const kiroProviderEnabled = useKiroProviderEnabled();
  const hasCursorProvider = config.providers.some((p) => isCursorProvider(p));
  const hasKiroProvider = config.providers.some((p) => isKiroProvider(p));
  const [editor, setEditor] = useState<Editor | null>(null);
  const [cursorDialogOpen, setCursorDialogOpen] = useState(false);
  const [kiroDialogOpen, setKiroDialogOpen] = useState(false);
  const [deleting, setDeleting] = useState<{ provider: ModelProvider; base: Required<GatewayConfig> } | null>(null);
  const add = () =>
    setEditor({
      base: config,
      creating: true,
      provider: {
        id: crypto.randomUUID(),
        name: "",
        protocol: "openAi",
        baseUrl: "",
        enabled: true,
        models: [],
        hasApiKey: false,
      },
    });
  return (
    <div className={styles.section}>
      <div className={styles.sectionHeading}>
        <div>
          <h3>Providers</h3>
          <p className={styles.hint}>Manage connections and model prices. Save each edit to apply it.</p>
        </div>
        {config.providers.length > 0 && (
          <div className={styles.actions}>
            {cursorProviderEnabled && (
              <Button size="small" variant="secondary" onClick={() => setCursorDialogOpen(true)}>
                <Icon name="agent-cursor" size={14} />
                {hasCursorProvider ? "Cursor provider" : "Bind Cursor provider"}
              </Button>
            )}
            {kiroProviderEnabled && (
              <Button size="small" variant="secondary" onClick={() => setKiroDialogOpen(true)}>
                <Icon name="agent-kiro" size={14} />
                {hasKiroProvider ? "Kiro provider" : "Bind Kiro provider"}
              </Button>
            )}
            <Button size="small" variant="secondary" onClick={add}>
              Add provider
            </Button>
          </div>
        )}
      </div>
      {config.providers.length === 0 ? (
        <div className={styles.empty}>
          <p>Add a provider to make its models available to routes.</p>
          <div className={styles.actions}>
            {cursorProviderEnabled && (
              <Button variant="secondary" onClick={() => setCursorDialogOpen(true)}>
                <Icon name="agent-cursor" size={14} />
                Bind Cursor provider
              </Button>
            )}
            {kiroProviderEnabled && (
              <Button variant="secondary" onClick={() => setKiroDialogOpen(true)}>
                <Icon name="agent-kiro" size={14} />
                Bind Kiro provider
              </Button>
            )}
            <Button variant="secondary" onClick={add}>
              Add provider
            </Button>
          </div>
        </div>
      ) : (
        <div className={styles.list}>
          {config.providers.map((provider) => (
            <ProviderRow
              key={provider.id}
              provider={provider}
              revision={config.revision}
              backend={backend}
              edit={(value = provider) => setEditor({ provider: value, base: config, creating: false })}
              remove={() => setDeleting({ provider, base: config })}
            />
          ))}
        </div>
      )}
      {editor && (
        <ProviderEditor
          key={editor.provider.id}
          {...editor}
          cursorProviderEnabled={cursorProviderEnabled}
          hasCursorProvider={hasCursorProvider}
          onOpenCursorProvider={() => {
            setEditor(null);
            setCursorDialogOpen(true);
          }}
          kiroProviderEnabled={kiroProviderEnabled}
          hasKiroProvider={hasKiroProvider}
          onOpenKiroProvider={() => {
            setEditor(null);
            setKiroDialogOpen(true);
          }}
          save={save}
          reload={reload}
          close={() => setEditor(null)}
        />
      )}
      {cursorDialogOpen && cursorProviderEnabled && (
        <CursorProviderDialog
          config={config}
          backend={backend}
          save={save}
          reload={reload}
          close={() => setCursorDialogOpen(false)}
        />
      )}
      {kiroDialogOpen && kiroProviderEnabled && (
        <KiroProviderDialog
          config={config}
          backend={backend}
          save={save}
          reload={reload}
          close={() => setKiroDialogOpen(false)}
        />
      )}
      {deleting && (
        <GatewayDeleteDialog
          name={deleting.provider.name}
          reload={reload}
          close={() => setDeleting(null)}
          consequence="Its saved key and model catalog will be removed."
          blocked={providerInUse(deleting.base, deleting.provider.id)}
          remove={async () => {
            if (providerInUse(deleting.base, deleting.provider.id))
              throw new Error("Remove this provider from its routes first, then retry deletion.");
            await save({
              ...deleting.base,
              providers: deleting.base.providers.filter((p) => p.id !== deleting.provider.id),
            });
          }}
        />
      )}
    </div>
  );
}

function ProviderRow({
  provider,
  revision,
  backend,
  edit,
  remove,
}: {
  provider: ModelProvider;
  revision: number;
  backend: GatewayBackend;
  edit: (provider?: ModelProvider) => void;
  remove: () => void;
}) {
  const operation = useGatewayOperation();
  const [discovered, setDiscovered] = useState<{ revision: number; result: ProviderProbe } | null>(null);
  const probe = discovered?.revision === revision ? discovered.result : null;
  const discover = () =>
    void operation.run(async () => {
      setDiscovered({ revision, result: await backend.probe(provider.id) });
    });
  const missing = [...new Set(probe?.models ?? [])].filter((id) => !provider.models.some((m) => m.id === id));
  return (
    <section className={styles.record} aria-label={provider.name}>
      <div className={styles.row}>
        <div className={styles.grow}>
          <div className={styles.titleLine}>
            {isCursorProvider(provider) && <Icon name="agent-cursor" size={14} />}
            {isKiroProvider(provider) && <Icon name="agent-kiro" size={14} />}
            <strong>{provider.name}</strong>
            <GatewayEnabled enabled={provider.enabled} />
            <Badge>{protocolLabels[provider.protocol]}</Badge>
          </div>
          <p className={styles.code} title={provider.baseUrl}>
            {provider.baseUrl}
          </p>
          <p className={styles.hint}>
            {provider.models.length} models ·{" "}
            {isKiroProvider(provider) ? "Kiro CLI session" : provider.hasApiKey ? "Key saved" : "No key saved"}
          </p>
        </div>
        <div className={styles.actions}>
          <Button variant="secondary" size="small" disabled={operation.pending} onClick={discover}>
            {operation.pending ? "Probing…" : "Probe / discover"}
          </Button>
          <Button variant="secondary" size="small" disabled={operation.pending} onClick={() => edit()}>
            Edit
          </Button>
          <Button variant="ghost" size="small" disabled={operation.pending} onClick={remove}>
            Delete…
          </Button>
        </div>
      </div>
      {probe && (
        <div className={styles.probe} role="status">
          <Badge tone={operation.error ? "warning" : "success"}>
            {operation.error ? "Previous probe" : "Connected"}
          </Badge>
          <span>
            {probe.models.length} discovered · {probe.latencyMs} ms{operation.pending ? " · Refreshing…" : ""}
          </span>
          {missing.length > 0 && (
            <Button
              variant="secondary"
              size="small"
              disabled={operation.pending}
              onClick={() => edit({ ...provider, models: [...provider.models, ...missing.map(emptyModel)] })}
            >
              Review {missing.length} discovered models
            </Button>
          )}
          {probe.models.length === 0 && <span>No model IDs returned. Add model IDs manually in Edit.</span>}
        </div>
      )}
      <GatewayError
        error={operation.error}
        label="Probe failed; check the saved URL and key"
        retry={discover}
        pending={operation.pending}
      />
    </section>
  );
}

function ProviderEditor({
  provider,
  base,
  creating,
  cursorProviderEnabled,
  hasCursorProvider,
  onOpenCursorProvider,
  kiroProviderEnabled,
  hasKiroProvider,
  onOpenKiroProvider,
  save,
  reload,
  close,
}: Editor & {
  cursorProviderEnabled: boolean;
  hasCursorProvider: boolean;
  onOpenCursorProvider: () => void;
  kiroProviderEnabled: boolean;
  hasKiroProvider: boolean;
  onOpenKiroProvider: () => void;
  save: SaveGateway;
  reload: ReloadGateway;
  close: () => void;
}) {
  const tx = useTx();
  const priceLabels = {
    inputPrice: tx("Model {index} input price"),
    outputPrice: tx("Model {index} output price"),
    cacheReadPrice: tx("Model {index} cache read price"),
    cacheWritePrice: tx("Model {index} cache write price"),
  };
  const [draft, setDraft] = useState(provider);
  const [key, setKey] = useState("");
  const [clearKey, setClearKey] = useState(false);
  const [validation, setValidation] = useState<string | null>(null);
  const [removeModel, setRemoveModel] = useState<number | null>(null);
  const operation = useGatewayOperation();
  const bindingIssue = gatewayConfigBindingIssue({
    ...base,
    providers: creating ? [...base.providers, draft] : base.providers.map((p) => (p.id === draft.id ? draft : p)),
  });
  const changeModel = (index: number, patch: Partial<GatewayModel>) =>
    setDraft((d) => ({
      ...d,
      models: d.models.map((model, i) => (i === index ? { ...model, ...patch } : model)),
    }));
  const submit = () => {
    const name = draft.name.trim();
    const models = draft.models.map((m) => ({ ...m, id: m.id.trim(), name: m.name.trim() || m.id.trim() }));
    let problem: string | null = null;
    if (!name) problem = "Enter a provider name.";
    try {
      const url = new URL(draft.baseUrl.trim());
      if (
        !["http:", "https:"].includes(url.protocol) ||
        !url.hostname ||
        url.username ||
        url.password ||
        url.search ||
        url.hash ||
        url.port === "0"
      )
        problem = "Use an HTTP or HTTPS URL without credentials, query, fragment, or port zero.";
    } catch {
      problem = "Enter a valid provider URL.";
    }
    if (
      !problem &&
      isCursorProvider({ baseUrl: draft.baseUrl.trim() }) &&
      base.providers.some((p) => p.id !== draft.id && isCursorProvider(p))
    ) {
      problem = "Only one Cursor provider can be bound at a time. Unbind the existing Cursor provider first.";
    }
    if (
      !problem &&
      isKiroProvider({ baseUrl: draft.baseUrl.trim() }) &&
      base.providers.some((p) => p.id !== draft.id && isKiroProvider(p))
    ) {
      problem = "Only one Kiro provider can be bound at a time. Unbind the existing Kiro provider first.";
    }
    if (models.some((m) => !m.id)) problem = "Every model needs an ID.";
    else if (
      models.some((m) => /\s/.test(m.id) || m.id.split("/").some((part) => !part || part === "." || part === ".."))
    )
      problem = "Model IDs cannot contain whitespace, empty path segments, or dot path segments.";
    if (new Set(models.map((m) => m.id)).size !== models.length)
      problem = "Model IDs must be unique within this provider.";
    if (
      models.some((m) =>
        priceFields.some(
          ([field]) => m[field] != null && (!Number.isFinite(m[field]) || m[field]! < 0 || m[field]! > 1_000_000_000),
        ),
      )
    )
      problem =
        "Prices must be non-negative numbers up to 1,000,000,000 per million tokens. Leave unknown prices blank.";
    const removed = provider.models.filter((old) => !models.some((m) => m.id === old.id));
    if (
      base.routes.some((r) =>
        r.targets.some((t) => t.providerId === provider.id && removed.some((m) => m.id === t.model)),
      )
    )
      problem = "A removed or renamed model is still used by a route. Update that route first.";
    setValidation(problem);
    if (problem || bindingIssue) return;
    void operation.run(async () => {
      const next = { ...draft, name, baseUrl: draft.baseUrl.trim(), models };
      const providers = creating ? [...base.providers, next] : base.providers.map((p) => (p.id === next.id ? next : p));
      const secrets = clearKey
        ? [{ providerId: next.id, apiKey: "" }]
        : key.trim()
          ? [{ providerId: next.id, apiKey: key.trim() }]
          : [];
      await save({ ...base, providers }, secrets);
      close();
    });
  };
  return (
    <Dialog
      open
      title={creating ? "Add provider" : formatMessage(tx("Edit {name}"), { name: provider.name })}
      width={760}
      onClose={() => {
        if (!operation.pending) close();
      }}
      buttons={[
        { label: "Cancel", role: "cancel", disabled: operation.pending },
        {
          label: operation.pending ? "Saving…" : "Save provider",
          role: "default",
          disabled: operation.pending || isGatewayConflict(operation.error),
          onClick: submit,
        },
      ]}
    >
      <div className={styles.form} aria-busy={operation.pending}>
        {creating && cursorProviderEnabled && (
          <div className={styles.record}>
            <div className={styles.row}>
              <div className={styles.titleLine}>
                <Icon name="agent-cursor" size={14} />
                <span>
                  {hasCursorProvider
                    ? "A Cursor provider is already bound; unbind it first to switch accounts"
                    : "Bind a Cursor account as a Gateway provider"}
                </span>
              </div>
              <Button size="small" variant="secondary" disabled={operation.pending} onClick={onOpenCursorProvider}>
                {hasCursorProvider ? "Manage Cursor provider…" : "Bind Cursor provider…"}
              </Button>
            </div>
          </div>
        )}
        {creating && kiroProviderEnabled && (
          <div className={styles.record}>
            <div className={styles.row}>
              <div className={styles.titleLine}>
                <Icon name="agent-kiro" size={14} />
                <span>
                  {hasKiroProvider
                    ? "A Kiro provider is already bound; unbind it first to switch accounts"
                    : "Bind a Kiro account as a Gateway provider"}
                </span>
              </div>
              <Button size="small" variant="secondary" disabled={operation.pending} onClick={onOpenKiroProvider}>
                {hasKiroProvider ? "Manage Kiro provider…" : "Bind Kiro provider…"}
              </Button>
            </div>
          </div>
        )}
        <fieldset className={styles.fields} disabled={operation.pending}>
          <div className={styles.grid}>
            <label className={styles.field}>
              Provider name
              <Input
                aria-label="Provider name"
                value={draft.name}
                onChange={(e) => setDraft({ ...draft, name: e.target.value })}
              />
            </label>
            <div className={styles.field}>
              <span>Protocol</span>
              <Select<ModelProtocol>
                aria-label="Protocol"
                disabled={operation.pending}
                value={draft.protocol}
                options={Object.entries(protocolLabels).map(([value, label]) => ({
                  value: value as ModelProtocol,
                  label,
                }))}
                onChange={(protocol) => setDraft({ ...draft, protocol })}
              />
            </div>
          </div>
          <label className={styles.field}>
            Base URL
            <Input
              mono
              aria-label="Base URL"
              placeholder="https://api.example.com/v1"
              value={draft.baseUrl}
              onChange={(e) => setDraft({ ...draft, baseUrl: e.target.value })}
            />
          </label>
          <label className={styles.field}>
            API key
            <Input
              type="password"
              autoComplete="new-password"
              aria-label="API key"
              value={key}
              disabled={clearKey}
              placeholder={provider.hasApiKey ? "Leave blank to keep saved key" : "No key saved"}
              onChange={(e) => setKey(e.target.value)}
            />
          </label>
          <div className={styles.row}>
            <p className={styles.hint}>Blank keeps the saved key. Keys are never loaded into this form.</p>
            <Checkbox
              checked={clearKey}
              disabled={operation.pending}
              onChange={setClearKey}
              label="Clear saved key on save"
            />
          </div>
          <Checkbox
            checked={draft.enabled}
            disabled={operation.pending}
            onChange={(enabled) => setDraft({ ...draft, enabled })}
            label="Provider enabled"
          />
          {bindingIssue && (
            <p className={styles.warning} role="alert">
              {bindingIssue}
            </p>
          )}
          <div className={styles.sectionHeading}>
            <h3>Models</h3>
            <Button
              variant="secondary"
              size="small"
              onClick={() => setDraft({ ...draft, models: [...draft.models, emptyModel()] })}
            >
              Add model
            </Button>
          </div>
          <p className={styles.hint}>
            USD per million tokens. Blank means unknown; 0 means free. Save this provider before probing for models.
          </p>
          {draft.models.length === 0 && (
            <p className={styles.empty}>No models yet. Add a model ID, or save and use Probe / discover.</p>
          )}
          {draft.models.length > 0 && (
            <div className={styles.tableScroll}>
              <table className={styles.table}>
                <caption className={styles.srOnly}>Model catalog and USD prices per million tokens</caption>
                <thead>
                  <tr>
                    <th>Model ID / name</th>
                    {priceFields.map(([field, label]) => (
                      <th key={field} className={styles.number}>
                        {label}
                      </th>
                    ))}
                    <th>
                      <span className={styles.srOnly}>Actions</span>
                    </th>
                  </tr>
                </thead>
                <tbody>
                  {draft.models.map((model, index) => (
                    // oxlint-disable-next-line react/no-array-index-key -- items may repeat or are positional; index is the stable identity
                    <tr key={index}>
                      <td>
                        <div className={styles.modelName}>
                          <Input
                            mono
                            aria-label={formatMessage(tx("Model {index} ID"), { index: index + 1 })}
                            value={model.id}
                            onChange={(e) => changeModel(index, { id: e.target.value })}
                          />
                          <Input
                            aria-label={formatMessage(tx("Model {index} name"), { index: index + 1 })}
                            placeholder="Display name (optional)"
                            value={model.name}
                            onChange={(e) => changeModel(index, { name: e.target.value })}
                          />
                        </div>
                      </td>
                      {priceFields.map(([field]) => (
                        <td key={field}>
                          <Input
                            className={styles.price}
                            type="number"
                            min="0"
                            max="1000000000"
                            step="any"
                            aria-label={formatMessage(priceLabels[field], { index: index + 1 })}
                            placeholder="Unknown"
                            value={model[field] ?? ""}
                            onChange={(e) =>
                              changeModel(index, { [field]: e.target.value === "" ? null : Number(e.target.value) })
                            }
                          />
                        </td>
                      ))}
                      <td>
                        <Button
                          variant="ghost"
                          size="small"
                          aria-label={formatMessage(tx("Remove model {index}"), { index: model.id || index + 1 })}
                          onClick={() => setRemoveModel(index)}
                        >
                          Remove…
                        </Button>
                      </td>
                    </tr>
                  ))}
                </tbody>
              </table>
            </div>
          )}
        </fieldset>
        {validation && (
          <p role="alert" className={styles.error}>
            {validation}
          </p>
        )}
        <GatewaySaveError error={operation.error} reload={reload} close={close} />
      </div>
      {removeModel !== null && (
        <GatewayDeleteDialog
          name={draft.models[removeModel]?.id || "new model"}
          consequence="The model will be removed when you save this provider."
          reload={reload}
          close={() => setRemoveModel(null)}
          remove={async () => setDraft({ ...draft, models: draft.models.filter((_, i) => i !== removeModel) })}
        />
      )}
    </Dialog>
  );
}
