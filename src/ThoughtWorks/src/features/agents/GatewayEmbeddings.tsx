import { useState } from "react";
import type { EmbeddingSettings, GatewayConfig } from "@/bindings";
import { Badge, Button, Checkbox, Dialog, Input, Select } from "dishui/host";
import { isGatewayConflict, type ReloadGateway, type SaveGateway } from "./gateway";
import { GatewaySaveError } from "./GatewayCommon";
import { useGatewayOperation } from "./gatewayState";
import styles from "./Gateway.module.css";

export function GatewayEmbeddings({
  config,
  save,
  reload,
}: {
  config: Required<GatewayConfig>;
  save: SaveGateway;
  reload: ReloadGateway;
}) {
  const [editing, setEditing] = useState(false);
  const embedding = config.embedding;
  const provider = config.providers.find((candidate) => candidate.id === embedding?.providerId);
  const available = config.providers.some(
    (candidate) => candidate.enabled && candidate.protocol === "openAi" && candidate.models.length > 0,
  );
  return (
    <div className={styles.section}>
      <div className={styles.sectionHeading}>
        <div>
          <h3>Wiki semantic search</h3>
          <p className={styles.hint}>Use a configured model to find related pages by meaning.</p>
        </div>
        <Badge>{embedding ? "Enabled" : "Disabled"}</Badge>
      </div>
      {embedding ? (
        <p>
          {provider?.name ?? embedding.providerId} · {embedding.model} · {embedding.dimensions} dimensions
        </p>
      ) : (
        <p className={styles.hint}>Keyword and fuzzy search remain available without embeddings.</p>
      )}
      <p className={styles.hint}>
        Changing the model rebuilds page vectors in the background. Search uses keywords while indexing or when the
        provider is unavailable.
      </p>
      {!available && (
        <p className={styles.hint}>Add an enabled OpenAI-compatible provider and its embedding model in Providers.</p>
      )}
      <Button variant="secondary" disabled={!available && !embedding} onClick={() => setEditing(true)}>
        Configure semantic search
      </Button>
      {editing && <EmbeddingEditor base={config} save={save} reload={reload} close={() => setEditing(false)} />}
    </div>
  );
}

function EmbeddingEditor({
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
  const providers = base.providers.filter(
    (provider) => provider.enabled && provider.protocol === "openAi" && provider.models.length > 0,
  );
  const [enabled, setEnabled] = useState(base.embedding !== null);
  const [draft, setDraft] = useState<EmbeddingSettings>(
    () =>
      base.embedding ?? {
        providerId: providers[0]?.id ?? "",
        model: providers[0]?.models[0]?.id ?? "",
        dimensions: 1024,
        localOnly: true,
        consent: false,
      },
  );
  const provider = providers.find((candidate) => candidate.id === draft.providerId);
  const operation = useGatewayOperation();
  const [validation, setValidation] = useState<string | null>(null);
  const submit = () => {
    if (enabled && (!provider || !provider.models.some((model) => model.id === draft.model))) {
      setValidation("Choose an enabled provider and a configured embedding model.");
      return;
    }
    if (enabled && (!Number.isInteger(draft.dimensions) || draft.dimensions < 1 || draft.dimensions > 8192)) {
      setValidation("Dimensions must be a whole number between 1 and 8192.");
      return;
    }
    if (enabled && !draft.consent) {
      setValidation("Allow sending Wiki text to the selected provider before enabling semantic search.");
      return;
    }
    setValidation(null);
    void operation.run(async () => {
      await save({ ...base, embedding: enabled ? draft : null });
      close();
    });
  };
  return (
    <Dialog
      open
      title="Wiki semantic search"
      width={520}
      onClose={() => {
        if (!operation.pending) close();
      }}
      buttons={[
        { label: "Cancel", role: "cancel", disabled: operation.pending },
        {
          label: operation.pending ? "Saving…" : "Save",
          role: "default",
          disabled: operation.pending || isGatewayConflict(operation.error),
          onClick: submit,
        },
      ]}
    >
      <div className={styles.form} aria-busy={operation.pending}>
        <Checkbox checked={enabled} onChange={setEnabled} disabled={operation.pending} label="Enable semantic search" />
        <label className={styles.field}>
          <span>Embedding provider</span>
          <Select
            aria-label="Embedding provider"
            value={draft.providerId}
            disabled={!enabled || operation.pending}
            options={providers.map((item) => ({ value: item.id, label: item.name }))}
            onChange={(providerId) => {
              const next = providers.find((item) => item.id === providerId);
              setDraft({ ...draft, providerId, model: next?.models[0]?.id ?? "", consent: false });
            }}
          />
        </label>
        <label className={styles.field}>
          <span>Embedding model</span>
          <Select
            aria-label="Embedding model"
            value={draft.model}
            disabled={!enabled || operation.pending}
            options={(provider?.models ?? []).map((model) => ({ value: model.id, label: model.id }))}
            onChange={(model) => setDraft({ ...draft, model })}
          />
        </label>
        <label className={styles.field}>
          <span>Vector dimensions</span>
          <Input
            aria-label="Vector dimensions"
            type="number"
            min="1"
            max="8192"
            step="1"
            value={String(draft.dimensions)}
            disabled={!enabled || operation.pending}
            onChange={(event) => setDraft({ ...draft, dimensions: Number(event.target.value) })}
          />
        </label>
        <Checkbox
          checked={draft.localOnly}
          disabled={!enabled || operation.pending}
          onChange={(localOnly) => setDraft({ ...draft, localOnly })}
          label="Only use a local model"
        />
        <p className={styles.hint}>Local models require a loopback IP address such as 127.0.0.1 or [::1].</p>
        <p className={styles.hint}>
          Page text and search queries will be sent to {provider?.baseUrl ?? "the selected provider"}. Existing pages
          are processed in the background; provider charges may apply.
        </p>
        <Checkbox
          checked={draft.consent}
          disabled={!enabled || operation.pending}
          onChange={(consent) => setDraft({ ...draft, consent })}
          label="I allow Wiki text and queries to be sent to this provider."
        />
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
