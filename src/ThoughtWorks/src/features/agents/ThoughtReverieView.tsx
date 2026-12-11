/**
 * ThoughtReverie: Dedicated background dreaming & meditation agent panel.
 *
 * Provides one-stop monitoring (live meditation phase, KPI metrics, latest distilled
 * Q&A memories & LLM Wiki insights, full run history) and configuration (independent
 * model endpoint or Model Gateway binding, scan lookback/scope/idle strategy, and
 * Memory/Wiki consolidation budgets).
 */
import { useCallback, useEffect, useMemo, useState } from "react";
import clsx from "clsx";
import type {
  AgentProvider,
  GatewayProxyConfig,
  GatewayProxyMode,
  GatewaySnapshot,
  ModelProtocol,
  ReverieConfig,
  ReverieConnectionTest,
  ReverieContextSource,
  ReverieExecutionStep,
  ReverieLayerConfig,
  ReverieMemoryChange,
  ReverieModelMode,
  ReveriePhase,
  ReverieReasoningEffort,
  ReverieRunDetail,
  ReverieRunRecord,
  ReverieRunStatus,
  ReverieScope,
  ReverieSnapshot,
  ReverieTier,
  ReverieTrigger,
  ReverieWikiChange,
  ReverieWikiTarget,
} from "@/bindings";
import { Badge, Button, Checkbox, Dialog, EmptyState, Icon, Input, Select, Spinner, Tabs } from "dishui/host";
import { executeAction } from "@/platform/actions";
import { formatMessage, useTx } from "@/platform/i18n";
import { T } from "@/platform/i18n/T";
import { call, commands, onIdeEvent } from "@/platform/ipc";
import { GATEWAY_PAGE, normalizeGatewayConfig } from "./gateway";
import { age, providerIcon, REGISTRY_PAGE, THOUGHT_REVERIE_ID } from "./model";
import { ThoughtMemoryExplorerDialog } from "./ThoughtMemoryExplorer";
import styles from "./ThoughtReverieView.module.css";

export interface ReverieBackend {
  snapshot(): Promise<ReverieSnapshot>;
  saveConfig(
    config: ReverieConfig,
    customApiKey: string | null,
    l2CustomApiKey?: string | null,
    l3CustomApiKey?: string | null,
  ): Promise<ReverieSnapshot>;
  runNow(dryRun: boolean, tier?: ReverieTier): Promise<ReverieRunRecord>;
  runDetail(runId: string): Promise<ReverieRunDetail>;
  cancel(): Promise<boolean>;
  testConnection(
    config: ReverieConfig | null,
    customApiKey: string | null,
    tier?: ReverieTier,
  ): Promise<ReverieConnectionTest>;
  clearHistory(): Promise<ReverieSnapshot>;
  gatewaySnapshot(): Promise<GatewaySnapshot>;
  agentProviders?(): Promise<AgentProvider[]>;
}

export const defaultReverieBackend: ReverieBackend = {
  snapshot: () => call(commands.reverieSnapshot()),
  saveConfig: (config, customApiKey, l2CustomApiKey = null, l3CustomApiKey = null) =>
    call(commands.reverieSaveConfig(config, customApiKey, l2CustomApiKey, l3CustomApiKey)),
  runNow: (dryRun, tier = "l1") => call(commands.reverieRunNow(dryRun, tier)),
  runDetail: (runId) => call(commands.reverieRunDetail(runId)),
  cancel: () => call(commands.reverieCancel()),
  testConnection: (config, customApiKey, tier = "l1") =>
    call(commands.reverieTestConnection(config, customApiKey, tier)),
  clearHistory: () => call(commands.reverieClearHistory()),
  gatewaySnapshot: () => call(commands.gatewaySnapshot()),
  agentProviders: () => call(commands.agentProviders()),
};

type PanelTab = "monitor" | "history" | "configure";

type NormalizedLayerConfig = Required<ReverieLayerConfig>;
type NormalizedProxyConfig = Required<GatewayProxyConfig>;
type NormalizedReverieConfig = Omit<Required<ReverieConfig>, "l2Layer" | "l3Layer" | "proxy"> & {
  proxy: NormalizedProxyConfig;
  l2Layer: NormalizedLayerConfig;
  l3Layer: NormalizedLayerConfig;
};

function normalizeProxyConfig(proxy: Partial<GatewayProxyConfig> | null | undefined): NormalizedProxyConfig {
  return {
    mode: proxy?.mode ?? "inherit",
    url: proxy?.url ?? "",
    noProxy: proxy?.noProxy ?? "",
  };
}

function defaultLayerConfig(tier: "l2" | "l3"): NormalizedLayerConfig {
  if (tier === "l3") {
    return {
      enabled: false,
      intervalMinutes: 1440,
      onlyWhenIdle: true,
      minInputItems: 3,
      modelMode: "gateway",
      gatewayTarget: "",
      proxyAgentId: "",
      proxyAgentModel: "",
      customProtocol: "openAi",
      customBaseUrl: "https://api.openai.com/v1",
      customModel: "o3",
      hasCustomApiKey: false,
      reasoningEffort: "high",
      thinkingBudgetTokens: 12288,
      temperature: 0.15,
      maxOutputTokens: 8192,
      maxInputsPerRun: 12,
      maxOutputsPerRun: 4,
      allowSourceLookup: true,
      allowWebSearch: true,
      minEvidenceForPromotion: 2,
      customInstructions: "",
    };
  }
  return {
    enabled: false,
    intervalMinutes: 360,
    onlyWhenIdle: true,
    minInputItems: 3,
    modelMode: "gateway",
    gatewayTarget: "",
    proxyAgentId: "",
    proxyAgentModel: "",
    customProtocol: "openAi",
    customBaseUrl: "https://api.openai.com/v1",
    customModel: "gpt-4o",
    hasCustomApiKey: false,
    reasoningEffort: "medium",
    thinkingBudgetTokens: 4096,
    temperature: 0.25,
    maxOutputTokens: 6144,
    maxInputsPerRun: 16,
    maxOutputsPerRun: 6,
    allowSourceLookup: true,
    allowWebSearch: true,
    minEvidenceForPromotion: 2,
    customInstructions: "",
  };
}

function normalizeLayerConfig(
  layer: Partial<ReverieLayerConfig> | null | undefined,
  tier: "l2" | "l3",
): NormalizedLayerConfig {
  const base = defaultLayerConfig(tier);
  if (!layer) return base;
  return {
    enabled: layer.enabled ?? base.enabled,
    intervalMinutes: layer.intervalMinutes ?? base.intervalMinutes,
    onlyWhenIdle: layer.onlyWhenIdle ?? base.onlyWhenIdle,
    minInputItems: layer.minInputItems ?? base.minInputItems,
    modelMode: layer.modelMode ?? base.modelMode,
    gatewayTarget: layer.gatewayTarget ?? base.gatewayTarget,
    proxyAgentId: layer.proxyAgentId ?? base.proxyAgentId,
    proxyAgentModel: layer.proxyAgentModel ?? base.proxyAgentModel,
    customProtocol: layer.customProtocol ?? base.customProtocol,
    customBaseUrl: layer.customBaseUrl ?? base.customBaseUrl,
    customModel: layer.customModel ?? base.customModel,
    hasCustomApiKey: layer.hasCustomApiKey ?? base.hasCustomApiKey,
    reasoningEffort: layer.reasoningEffort ?? base.reasoningEffort,
    thinkingBudgetTokens: layer.thinkingBudgetTokens ?? base.thinkingBudgetTokens,
    temperature: layer.temperature ?? base.temperature,
    maxOutputTokens: layer.maxOutputTokens ?? base.maxOutputTokens,
    maxInputsPerRun: layer.maxInputsPerRun ?? base.maxInputsPerRun,
    maxOutputsPerRun: layer.maxOutputsPerRun ?? base.maxOutputsPerRun,
    allowSourceLookup: layer.allowSourceLookup ?? base.allowSourceLookup,
    allowWebSearch: layer.allowWebSearch ?? base.allowWebSearch,
    minEvidenceForPromotion: layer.minEvidenceForPromotion ?? base.minEvidenceForPromotion,
    customInstructions: layer.customInstructions ?? base.customInstructions,
  };
}

function normalizeReverieConfig(config: ReverieConfig): NormalizedReverieConfig {
  return {
    enabled: config.enabled ?? false,
    intervalMinutes: config.intervalMinutes ?? 60,
    onlyWhenIdle: config.onlyWhenIdle ?? true,
    minNewMessages: config.minNewMessages ?? 4,
    modelMode: config.modelMode ?? "gateway",
    gatewayTarget: config.gatewayTarget ?? "",
    proxyAgentId: config.proxyAgentId ?? "",
    proxyAgentModel: config.proxyAgentModel ?? "",
    customProtocol: config.customProtocol ?? "openAi",
    customBaseUrl: config.customBaseUrl ?? "https://api.openai.com/v1",
    customModel: config.customModel ?? "gpt-4o-mini",
    hasCustomApiKey: config.hasCustomApiKey ?? false,
    reasoningEffort: config.reasoningEffort ?? "auto",
    thinkingBudgetTokens: config.thinkingBudgetTokens ?? 0,
    temperature: config.temperature ?? 0.2,
    maxOutputTokens: config.maxOutputTokens ?? 4096,
    lookbackHours: config.lookbackHours ?? 24,
    scope: config.scope ?? "allProjects",
    maxSessionsPerRun: config.maxSessionsPerRun ?? 8,
    maxCharsPerSession: config.maxCharsPerSession ?? 4000,
    includeMemoryComparison: config.includeMemoryComparison ?? true,
    includeWikiComparison: config.includeWikiComparison ?? true,
    updateMemory: config.updateMemory ?? true,
    updateWiki: config.updateWiki ?? true,
    maxMemoryUpdatesPerRun: config.maxMemoryUpdatesPerRun ?? 8,
    maxWikiUpdatesPerRun: config.maxWikiUpdatesPerRun ?? 4,
    wikiTargetSpace: config.wikiTargetSpace ?? "auto",
    customInstructions: config.customInstructions ?? "",
    proxy: normalizeProxyConfig(config.proxy),
    l2Layer: normalizeLayerConfig(config.l2Layer, "l2"),
    l3Layer: normalizeLayerConfig(config.l3Layer, "l3"),
  };
}

function tierTagLabel(tier?: ReverieTier | null): string {
  if (tier === "l2") return "L2";
  if (tier === "l3") return "L3";
  return "L1";
}

function reasoningEffortLabel(effort: ReverieReasoningEffort, tx: (s: string) => string): string {
  switch (effort) {
    case "auto":
      return tx("Auto");
    case "low":
      return tx("Low");
    case "medium":
      return tx("Medium");
    case "high":
      return tx("High");
    case "xhigh":
      return tx("Extra High");
  }
}

function summarizeLayerModel(
  modelMode: ReverieModelMode,
  gatewayTarget: string,
  proxyAgentId: string,
  proxyAgentModel: string,
  customProtocol: ModelProtocol,
  customModel: string,
  gateway: GatewaySnapshot | null,
  providers: readonly AgentProvider[],
  tx: (s: string) => string,
): string {
  if (modelMode === "agentProxy") {
    const id = proxyAgentId.trim();
    const model = proxyAgentModel.trim();
    if (!id) return model ? `${tx("Agent Proxy (Auto)")} / ${model}` : tx("Agent Proxy (Auto)");
    const matched = providers.find((p) => p.id.toLowerCase() === id.toLowerCase());
    const label = matched?.name || id;
    return model ? `${tx("Agent Proxy")}: ${label} / ${model}` : `${tx("Agent Proxy")}: ${label}`;
  }
  if (modelMode === "custom") {
    const model = customModel.trim() || tx("Unconfigured");
    return `${customProtocol.toUpperCase()} · ${model}`;
  }
  const target = gatewayTarget.trim();
  if (!target) return tx("Model Gateway (Auto)");
  if (target.startsWith("route:")) {
    const routeId = target.slice("route:".length);
    const routes = gateway ? normalizeGatewayConfig(gateway.config).routes : [];
    const route = routes.find((r) => r.id === routeId);
    return route ? `${tx("Route")}: ${route.name}` : `${tx("Route")}: ${routeId}`;
  }
  return `${tx("Gateway")}: ${target}`;
}

const PHASE_ORDER: ReveriePhase[] = ["scanning", "comparing", "meditating", "consolidating"];

function formatDateTime(ms: number | null | undefined): string {
  if (!ms || !Number.isFinite(ms)) return "—";
  const d = new Date(ms);
  const pad = (n: number) => String(n).padStart(2, "0");
  return `${d.getFullYear()}-${pad(d.getMonth() + 1)}-${pad(d.getDate())} ${pad(d.getHours())}:${pad(d.getMinutes())}`;
}

function formatDuration(ms: number): string {
  if (ms < 1000) return `${ms}ms`;
  const secs = ms / 1000;
  if (secs < 60) return `${secs.toFixed(1)}s`;
  const mins = Math.floor(secs / 60);
  const rem = Math.round(secs % 60);
  return `${mins}m ${rem}s`;
}

function formatTokens(n: number): string {
  if (n >= 1_000_000) return `${(n / 1_000_000).toFixed(2)}M`;
  if (n >= 1_000) return `${(n / 1_000).toFixed(1)}k`;
  return String(n);
}

function formatCountdown(targetMs: number | null | undefined): string {
  if (!targetMs || !Number.isFinite(targetMs)) return "—";
  const diff = targetMs - Date.now();
  if (diff <= 60_000) return "< 1m";
  const mins = Math.round(diff / 60_000);
  if (mins < 60) return `${mins}m`;
  const hrs = Math.floor(mins / 60);
  const rem = mins % 60;
  return rem ? `${hrs}h ${rem}m` : `${hrs}h`;
}

function statusTone(status: ReverieRunStatus): "success" | "warning" | "danger" | undefined {
  switch (status) {
    case "succeeded":
      return "success";
    case "failed":
      return "danger";
    case "skipped":
    case "cancelled":
      return "warning";
    case "running":
      return undefined;
  }
}

function statusLabel(status: ReverieRunStatus, tx: (s: string) => string): string {
  switch (status) {
    case "running":
      return tx("Meditating");
    case "succeeded":
      return tx("Succeeded");
    case "skipped":
      return tx("Skipped");
    case "failed":
      return tx("Failed");
    case "cancelled":
      return tx("Cancelled");
  }
}

function triggerLabel(trigger: ReverieTrigger, tx: (s: string) => string): string {
  switch (trigger) {
    case "manual":
      return tx("Manual");
    case "scheduled":
      return tx("Scheduled");
    case "dryRun":
      return tx("Preview");
  }
}

function phaseLabel(phase: ReveriePhase, tx: (s: string) => string): string {
  switch (phase) {
    case "idle":
      return tx("Idle");
    case "scanning":
      return tx("Scanning");
    case "comparing":
      return tx("Comparing");
    case "meditating":
      return tx("Meditating");
    case "consolidating":
      return tx("Consolidating");
  }
}

function activeModelSummary(
  config: Required<ReverieConfig>,
  gateway: GatewaySnapshot | null,
  providers: readonly AgentProvider[],
  tx: (s: string) => string,
): string {
  return summarizeLayerModel(
    config.modelMode,
    config.gatewayTarget,
    config.proxyAgentId,
    config.proxyAgentModel,
    config.customProtocol,
    config.customModel,
    gateway,
    providers,
    tx,
  );
}

export function ThoughtReverieView({
  mode = "toolWindow",
  backend = defaultReverieBackend,
}: {
  mode?: "toolWindow" | "settings";
  backend?: ReverieBackend;
}) {
  const tx = useTx();
  const [tab, setTab] = useState<PanelTab>("monitor");
  const [configTier, setConfigTier] = useState<ReverieTier>("l1");
  const [snapshot, setSnapshot] = useState<ReverieSnapshot | null>(null);
  const [gateway, setGateway] = useState<GatewaySnapshot | null>(null);
  const [providers, setProviders] = useState<AgentProvider[]>([]);
  const [draftEdits, setDraftEdits] = useState<Partial<NormalizedReverieConfig> | null>(null);
  const [apiKeyInput, setApiKeyInput] = useState("");
  const [clearApiKey, setClearApiKey] = useState(false);
  const [l2ApiKeyInput, setL2ApiKeyInput] = useState("");
  const [clearL2ApiKey, setClearL2ApiKey] = useState(false);
  const [l3ApiKeyInput, setL3ApiKeyInput] = useState("");
  const [clearL3ApiKey, setClearL3ApiKey] = useState(false);

  const [loading, setLoading] = useState(true);
  const [saving, setSaving] = useState(false);
  const [startingRun, setStartingRun] = useState(false);
  const [testing, setTesting] = useState(false);
  const [testResult, setTestResult] = useState<ReverieConnectionTest | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [expandedRunId, setExpandedRunId] = useState<string | null>(null);
  const [inspectRunId, setInspectRunId] = useState<string | null>(null);
  const [memoryDialogOpen, setMemoryDialogOpen] = useState(false);

  const snapshotConfig = useMemo(
    () => (snapshot ? normalizeReverieConfig(snapshot.config) : null),
    [snapshot],
  );
  const draft = useMemo(
    () => (snapshotConfig ? { ...snapshotConfig, ...draftEdits } : null),
    [snapshotConfig, draftEdits],
  );
  const dirty =
    draftEdits !== null ||
    apiKeyInput.length > 0 ||
    clearApiKey ||
    l2ApiKeyInput.length > 0 ||
    clearL2ApiKey ||
    l3ApiKeyInput.length > 0 ||
    clearL3ApiKey;

  const reload = useCallback(
    async (resetEdits: boolean) => {
      try {
        const [snap, gw, agentList] = await Promise.all([
          backend.snapshot(),
          backend.gatewaySnapshot().catch(() => null),
          backend.agentProviders ? backend.agentProviders().catch(() => null) : Promise.resolve(null),
        ]);
        setSnapshot(snap);
        if (gw) setGateway(gw);
        if (agentList) setProviders(agentList);
        if (resetEdits) {
          setDraftEdits(null);
          setApiKeyInput("");
          setClearApiKey(false);
          setL2ApiKeyInput("");
          setClearL2ApiKey(false);
          setL3ApiKeyInput("");
          setClearL3ApiKey(false);
        }
        setError(null);
      } catch (e) {
        setError(e instanceof Error ? e.message : String(e));
      } finally {
        setLoading(false);
      }
    },
    [backend],
  );

  useEffect(() => {
    let alive = true;
    const sync = () => {
      void Promise.all([
        backend.snapshot(),
        backend.gatewaySnapshot().catch(() => null),
        backend.agentProviders ? backend.agentProviders().catch(() => null) : Promise.resolve(null),
      ])
        .then(([snap, gw, agentList]) => {
          if (!alive) return;
          setSnapshot(snap);
          if (gw) setGateway(gw);
          if (agentList) setProviders(agentList);
          setError(null);
        })
        .catch((e: unknown) => {
          if (!alive) return;
          setError(e instanceof Error ? e.message : String(e));
        })
        .finally(() => {
          if (alive) setLoading(false);
        });
    };
    sync();
    const unlisten = onIdeEvent("reverieChanged", sync);
    return () => {
      alive = false;
      unlisten();
    };
  }, [backend]);

  const updateDraft = useCallback((patch: Partial<NormalizedReverieConfig>) => {
    setDraftEdits((prev) => ({ ...(prev ?? {}), ...patch }));
    setTestResult(null);
  }, []);

  const updateLayerDraft = useCallback(
    (tier: "l2" | "l3", patch: Partial<NormalizedLayerConfig>) => {
      if (!snapshotConfig) return;
      setDraftEdits((prev) => {
        const cur =
          tier === "l2"
            ? (prev?.l2Layer ?? snapshotConfig.l2Layer)
            : (prev?.l3Layer ?? snapshotConfig.l3Layer);
        const nextLayer: NormalizedLayerConfig = { ...cur, ...patch };
        return tier === "l2"
          ? { ...(prev ?? {}), l2Layer: nextLayer }
          : { ...(prev ?? {}), l3Layer: nextLayer };
      });
      setTestResult(null);
    },
    [snapshotConfig],
  );

  const handleSave = useCallback(async () => {
    if (!draft) return;
    setSaving(true);
    setError(null);
    try {
      const secretArg = clearApiKey ? "" : apiKeyInput.trim() ? apiKeyInput.trim() : null;
      const l2SecretArg = clearL2ApiKey ? "" : l2ApiKeyInput.trim() ? l2ApiKeyInput.trim() : null;
      const l3SecretArg = clearL3ApiKey ? "" : l3ApiKeyInput.trim() ? l3ApiKeyInput.trim() : null;
      const next =
        l2SecretArg !== null || l3SecretArg !== null
          ? await backend.saveConfig(draft, secretArg, l2SecretArg, l3SecretArg)
          : await backend.saveConfig(draft, secretArg);
      setSnapshot(next);
      setDraftEdits(null);
      setApiKeyInput("");
      setClearApiKey(false);
      setL2ApiKeyInput("");
      setClearL2ApiKey(false);
      setL3ApiKeyInput("");
      setClearL3ApiKey(false);
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    } finally {
      setSaving(false);
    }
  }, [apiKeyInput, backend, clearApiKey, clearL2ApiKey, clearL3ApiKey, draft, l2ApiKeyInput, l3ApiKeyInput]);

  const handleToggleAuto = useCallback(
    async (nextEnabled: boolean) => {
      if (!snapshotConfig) return;
      setSaving(true);
      setError(null);
      try {
        const next = await backend.saveConfig({ ...snapshotConfig, enabled: nextEnabled }, null);
        setSnapshot(next);
      } catch (e) {
        setError(e instanceof Error ? e.message : String(e));
      } finally {
        setSaving(false);
      }
    },
    [backend, snapshotConfig],
  );

  const handleRun = useCallback(
    async (dryRun: boolean, tier?: ReverieTier) => {
      setStartingRun(true);
      setError(null);
      try {
        if (tier && tier !== "l1") {
          await backend.runNow(dryRun, tier);
        } else {
          await backend.runNow(dryRun);
        }
        await reload(false);
      } catch (e) {
        setError(e instanceof Error ? e.message : String(e));
      } finally {
        setStartingRun(false);
      }
    },
    [backend, reload],
  );

  const handleCancel = useCallback(async () => {
    try {
      await backend.cancel();
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    }
  }, [backend]);

  const handleTest = useCallback(
    async (tier: ReverieTier = "l1") => {
      if (!draft) return;
      setTesting(true);
      setTestResult(null);
      setError(null);
      try {
        const secretArg =
          tier === "l2"
            ? clearL2ApiKey
              ? ""
              : l2ApiKeyInput.trim() || null
            : tier === "l3"
              ? clearL3ApiKey
                ? ""
                : l3ApiKeyInput.trim() || null
              : clearApiKey
                ? ""
                : apiKeyInput.trim() || null;
        const res =
          tier === "l1"
            ? await backend.testConnection(draft, secretArg)
            : await backend.testConnection(draft, secretArg, tier);
        setTestResult(res);
      } catch (e) {
        setError(e instanceof Error ? e.message : String(e));
      } finally {
        setTesting(false);
      }
    },
    [apiKeyInput, backend, clearApiKey, clearL2ApiKey, clearL3ApiKey, draft, l2ApiKeyInput, l3ApiKeyInput],
  );

  const handleClearHistory = useCallback(async () => {
    try {
      const next = await backend.clearHistory();
      setSnapshot(next);
      setExpandedRunId(null);
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    }
  }, [backend]);

  const draftGatewayTarget = draft?.gatewayTarget ?? "";
  const gatewayTargetOptions = useMemo(() => {
    const opts: Array<{ value: string; label: string; detail?: string }> = [
      {
        value: "",
        label: tx("Auto (first enabled Gateway route or model)"),
      },
    ];
    if (gateway) {
      const gwConfig = normalizeGatewayConfig(gateway.config);
      for (const route of gwConfig.routes) {
        if (!route.enabled) continue;
        opts.push({
          value: `route:${route.id}`,
          label: `${tx("Route")}: ${route.name}`,
          detail: formatMessage(tx("{count} targets"), { count: route.targets.length }),
        });
      }
      for (const provider of gwConfig.providers) {
        if (!provider.enabled) continue;
        for (const model of provider.models) {
          opts.push({
            value: `${provider.id}/${model.id}`,
            label: `${provider.name} / ${model.name || model.id}`,
            detail: provider.protocol.toUpperCase(),
          });
        }
      }
    }
    if (draftGatewayTarget && !opts.some((o) => o.value === draftGatewayTarget)) {
      opts.push({
        value: draftGatewayTarget,
        label: draftGatewayTarget,
        detail: tx("Configured target"),
      });
    }
    return opts;
  }, [draftGatewayTarget, gateway, tx]);

  const draftProxyAgentId = draft?.proxyAgentId ?? "";
  const draftProxyAgentModel = draft?.proxyAgentModel ?? "";
  const proxyAgentOptions = useMemo(() => {
    const opts: Array<{ value: string; label: string; detail?: string }> = [
      {
        value: "",
        label: tx("Auto (first installed agent)"),
      },
    ];
    const sorted = [...providers]
      .filter((p) => p.id.toLowerCase() !== THOUGHT_REVERIE_ID)
      .sort((a, b) => Number(b.installed) - Number(a.installed) || a.name.localeCompare(b.name));
    for (const p of sorted) {
      const driverTag = (p.driver || "acp").toUpperCase();
      opts.push({
        value: p.id,
        label: p.name || p.id,
        detail: p.installed ? `${tx("Installed")} · ${driverTag}` : `${tx("Not installed")} · ${driverTag}`,
      });
    }
    if (draftProxyAgentId && !opts.some((o) => o.value === draftProxyAgentId)) {
      opts.push({
        value: draftProxyAgentId,
        label: draftProxyAgentId,
        detail: tx("Configured agent"),
      });
    }
    return opts;
  }, [draftProxyAgentId, providers, tx]);

  const selectedProxyProvider = useMemo(() => {
    if (!draftProxyAgentId) {
      return providers.find((p) => p.installed && p.id.toLowerCase() !== THOUGHT_REVERIE_ID) ?? null;
    }
    return providers.find((p) => p.id.toLowerCase() === draftProxyAgentId.toLowerCase()) ?? null;
  }, [draftProxyAgentId, providers]);

  const proxyAgentModelOptions = useMemo(() => {
    const modelOpt = selectedProxyProvider?.config.find((c) => c.category === "model");
    if (!modelOpt?.values.length) return null;
    const opts: Array<{ value: string; label: string; detail?: string }> = [
      { value: "", label: tx("Agent default model") },
    ];
    for (const val of modelOpt.values) {
      opts.push({
        value: val.value,
        label: val.name || val.value,
        detail: val.description ?? undefined,
      });
    }
    if (draftProxyAgentModel && !opts.some((o) => o.value === draftProxyAgentModel)) {
      opts.push({
        value: draftProxyAgentModel,
        label: draftProxyAgentModel,
        detail: tx("Configured model"),
      });
    }
    return opts;
  }, [draftProxyAgentModel, selectedProxyProvider, tx]);

  const isSettings = mode === "settings";
  const latestRun = snapshot?.history[0] ?? null;
  const isRunning = snapshot?.status.running ?? false;
  const totalTokens = (snapshot?.status.totalInputTokens ?? 0) + (snapshot?.status.totalOutputTokens ?? 0);

  return (
    <div className={isSettings ? styles.settingsRoot : styles.root}>
      <div className={isSettings ? styles.settingsHeader : styles.header}>
        <div className={styles.brand}>
          <span className={styles.brandIcon} aria-hidden="true">
            <Icon name="toolwindow-reverie" size={16} />
          </span>
          <div className={styles.brandText}>
            <div className={styles.titleRow}>
              {isSettings ? (
                <h2 className={styles.settingsTitle}>ThoughtReverie</h2>
              ) : (
                <h3 className={styles.title}>ThoughtReverie</h3>
              )}
              {snapshot && (
                <Badge tone={isRunning ? "success" : snapshot.config.enabled ? "success" : undefined}>
                  {isRunning ? tx("Meditating") : snapshot.config.enabled ? tx("Scheduled") : tx("Standby")}
                </Badge>
              )}
            </div>
            <p className={styles.subtitle}>
              <T>Background dreaming agent that distills recent agent chats into Q&amp;A Memory and LLM Wiki.</T>
            </p>
          </div>
        </div>
        <div className={styles.headerActions}>
          <Button
            variant="secondary"
            size="small"
            disabled={loading}
            onClick={() => void reload(!dirty)}
          >
            Refresh
          </Button>
        </div>
      </div>

      <div className={isSettings ? styles.settingsTabsBar : styles.tabsBar}>
        <Tabs
          variant="compact"
          activeId={tab}
          onSelect={(id) => setTab(id as PanelTab)}
          aria-label={tx("ThoughtReverie sections")}
          items={[
            { id: "monitor", label: tx("Monitor") },
            {
              id: "history",
              label: snapshot?.history.length
                ? `${tx("History")} (${snapshot.history.length})`
                : tx("History"),
            },
            { id: "configure", label: dirty ? `${tx("Configure")} *` : tx("Configure") },
          ]}
        />
      </div>

      <div className={isSettings ? styles.settingsBody : styles.scrollBody}>
        {error && (
          <div className={styles.errorBanner} role="alert">
            {error}
          </div>
        )}

        {loading && !snapshot ? (
          <div className={styles.phaseBanner}>
            <Spinner size={14} />
            <span>
              <T>Loading ThoughtReverie…</T>
            </span>
          </div>
        ) : snapshot && draft ? (
          <>
            {tab === "monitor" && (
              <>
                <section
                  className={clsx(styles.heroCard, isRunning && styles.heroCardRunning)}
                  aria-label={tx("Meditation status")}
                >
                  <div className={styles.heroTop}>
                    <div className={styles.heroState}>
                      <span
                        className={clsx(
                          styles.pulseDot,
                          isRunning
                            ? styles.pulseDotDreaming
                            : latestRun?.status === "failed"
                              ? styles.pulseDotError
                              : snapshot.config.enabled
                                ? styles.pulseDotActive
                                : undefined,
                        )}
                        aria-hidden="true"
                      />
                      <span className={styles.heroLabel}>
                        {isRunning
                          ? phaseLabel(snapshot.status.phase, tx)
                          : snapshot.config.enabled
                            ? tx("Auto-meditation active")
                            : tx("Manual meditation mode")}
                      </span>
                    </div>
                    <Checkbox
                      checked={snapshotConfig?.enabled ?? false}
                      disabled={saving}
                      onChange={(checked) => void handleToggleAuto(checked)}
                      label={tx("Auto-meditate")}
                    />
                  </div>

                  <div className={styles.heroMeta}>
                    <span className={styles.metaPill}>
                      <Icon name="toolwindow-agents" size={12} />
                      <code>{snapshotConfig ? activeModelSummary(snapshotConfig, gateway, providers, tx) : "—"}</code>
                    </span>
                    <span className={styles.metaPill}>
                      <Icon name="clock" size={12} />
                      <span>
                        {formatMessage(tx("Window: {hours}h"), { hours: snapshotConfig?.lookbackHours ?? 24 })}
                      </span>
                    </span>
                    {snapshot.status.lastRunMs != null && (
                      <span className={styles.metaPill}>
                        <span>
                          {formatMessage(tx("Last dream: {when}"), { when: age(snapshot.status.lastRunMs) })}
                        </span>
                      </span>
                    )}
                    {snapshot.config.enabled && snapshot.status.nextRunMs != null && !isRunning && (
                      <span className={styles.metaPill}>
                        <span>
                          {formatMessage(tx("Next: {when}"), {
                            when: formatCountdown(snapshot.status.nextRunMs),
                          })}
                        </span>
                      </span>
                    )}
                  </div>

                  {isRunning && (
                    <>
                      <div className={styles.phaseBanner} role="status">
                        <Spinner size={14} />
                        {snapshot.status.activeTier && (
                          <Badge tone="accent">{tierTagLabel(snapshot.status.activeTier)}</Badge>
                        )}
                        <span>{snapshot.status.phaseDetail || phaseLabel(snapshot.status.phase, tx)}</span>
                      </div>
                      <div className={styles.phaseSteps}>
                        {PHASE_ORDER.map((step) => (
                          <span
                            key={step}
                            className={clsx(
                              styles.phaseStep,
                              snapshot.status.phase === step && styles.phaseStepActive,
                            )}
                          >
                            {phaseLabel(step, tx)}
                          </span>
                        ))}
                      </div>
                    </>
                  )}

                  <div className={styles.heroActions}>
                    <div className={styles.actionGroup}>
                      {isRunning ? (
                        <>
                          <Button variant="secondary" size="small" onClick={() => void handleCancel()}>
                            Stop meditation
                          </Button>
                          {snapshot.status.activeRunId && (
                            <Button
                              variant="primary"
                              size="small"
                              onClick={() => setInspectRunId(snapshot.status.activeRunId ?? null)}
                            >
                              {tx("Inspect Live Trace")}
                            </Button>
                          )}
                        </>
                      ) : (
                        <>
                          <Button
                            variant="primary"
                            size="small"
                            disabled={startingRun}
                            onClick={() => void handleRun(false, "l1")}
                          >
                            Meditate Now
                          </Button>
                          <Button
                            variant="secondary"
                            size="small"
                            disabled={startingRun}
                            onClick={() => void handleRun(true, "l1")}
                          >
                            Preview (Dry Run)
                          </Button>
                        </>
                      )}
                    </div>
                    <div className={styles.quickLinks}>
                      <Button variant="secondary" size="small" onClick={() => setMemoryDialogOpen(true)}>
                        Shared Memory
                      </Button>
                      <Button
                        variant="secondary"
                        size="small"
                        onClick={() => void executeAction("knowledge.open")}
                      >
                        LLM Wiki
                      </Button>
                    </div>
                  </div>
                </section>

                {snapshotConfig && (
                  <section className={styles.tierGrid} aria-label={tx("Memory distillation tiers")}>
                    {(
                      [
                        {
                          tier: "l1" as ReverieTier,
                          tag: "L1",
                          title: tx("Surface Memory"),
                          desc: tx(
                            "Detects project tech stacks & distills reusable how-to Q&As (not one-off bug logs).",
                          ),
                          enabled: snapshotConfig.enabled,
                          model: activeModelSummary(snapshotConfig, gateway, providers, tx),
                          effort: reasoningEffortLabel(snapshotConfig.reasoningEffort, tx),
                          nextMs: snapshot.status.l1NextRunMs ?? snapshot.status.nextRunMs,
                        },
                        {
                          tier: "l2" as ReverieTier,
                          tag: "L2",
                          title: tx("Cross-Verified Patterns"),
                          desc: tx(
                            "Synthesizes L1 into reusable cross-project stack playbooks with source & web verification.",
                          ),
                          enabled: snapshotConfig.l2Layer.enabled,
                          model: summarizeLayerModel(
                            snapshotConfig.l2Layer.modelMode,
                            snapshotConfig.l2Layer.gatewayTarget,
                            snapshotConfig.l2Layer.proxyAgentId,
                            snapshotConfig.l2Layer.proxyAgentModel,
                            snapshotConfig.l2Layer.customProtocol,
                            snapshotConfig.l2Layer.customModel,
                            gateway,
                            providers,
                            tx,
                          ),
                          effort: reasoningEffortLabel(snapshotConfig.l2Layer.reasoningEffort, tx),
                          nextMs: snapshot.status.l2NextRunMs,
                        },
                        {
                          tier: "l3" as ReverieTier,
                          tag: "L3",
                          title: tx("Deep Principles"),
                          desc: tx("Abstracts L2 into durable L3 mental models with anti-overfitting checks."),
                          enabled: snapshotConfig.l3Layer.enabled,
                          model: summarizeLayerModel(
                            snapshotConfig.l3Layer.modelMode,
                            snapshotConfig.l3Layer.gatewayTarget,
                            snapshotConfig.l3Layer.proxyAgentId,
                            snapshotConfig.l3Layer.proxyAgentModel,
                            snapshotConfig.l3Layer.customProtocol,
                            snapshotConfig.l3Layer.customModel,
                            gateway,
                            providers,
                            tx,
                          ),
                          effort: reasoningEffortLabel(snapshotConfig.l3Layer.reasoningEffort, tx),
                          nextMs: snapshot.status.l3NextRunMs,
                        },
                      ] as const
                    ).map((item) => {
                      const activeNow = isRunning && snapshot.status.activeTier === item.tier;
                      return (
                        <div
                          key={item.tier}
                          className={clsx(styles.tierCard, activeNow && styles.tierCardActive)}
                        >
                          <div className={styles.tierCardHead}>
                            <span className={styles.tierCardTitle}>
                              <span
                                className={clsx(
                                  styles.tierTag,
                                  item.tier === "l2" && styles.tierTagL2,
                                  item.tier === "l3" && styles.tierTagL3,
                                )}
                              >
                                {item.tag}
                              </span>
                              <span>{item.title}</span>
                            </span>
                            <Badge tone={activeNow ? "accent" : item.enabled ? "success" : undefined}>
                              {activeNow ? tx("Running") : item.enabled ? tx("Scheduled") : tx("Manual")}
                            </Badge>
                          </div>
                          <p className={styles.tierCardDesc}>{item.desc}</p>
                          <div className={styles.tierCardMeta}>
                            <span className={styles.metaPill}>
                              <code>{item.model}</code>
                            </span>
                            <span className={styles.metaPill}>
                              <span>{item.effort}</span>
                            </span>
                            {item.enabled && item.nextMs != null && !activeNow && (
                              <span className={styles.metaPill}>
                                <span>
                                  {formatMessage(tx("Next: {when}"), {
                                    when: formatCountdown(item.nextMs),
                                  })}
                                </span>
                              </span>
                            )}
                          </div>
                          <div className={styles.tierCardActions}>
                            <Button
                              variant="secondary"
                              size="small"
                              disabled={isRunning || startingRun}
                              onClick={() => void handleRun(false, item.tier)}
                            >
                              {item.tier === "l1"
                                ? tx("Run L1")
                                : item.tier === "l2"
                                  ? tx("Run L2")
                                  : tx("Run L3")}
                            </Button>
                            <Button
                              variant="secondary"
                              size="small"
                              disabled={isRunning || startingRun}
                              onClick={() => void handleRun(true, item.tier)}
                            >
                              {tx("Preview")}
                            </Button>
                            <Button
                              variant="secondary"
                              size="small"
                              onClick={() => {
                                setConfigTier(item.tier);
                                setTab("configure");
                              }}
                            >
                              {tx("Configure")}
                            </Button>
                          </div>
                        </div>
                      );
                    })}
                  </section>
                )}

                <div className={styles.kpiGrid}>
                  <div className={styles.kpiCard}>
                    <span className={styles.kpiLabel}>
                      <T>Meditation Runs</T>
                    </span>
                    <span className={styles.kpiValue}>{snapshot.status.totalRuns}</span>
                    <span className={styles.kpiSub}>
                      {formatMessage(tx("{count} succeeded"), { count: snapshot.status.successfulRuns })}
                    </span>
                  </div>
                  <button
                    type="button"
                    className={styles.kpiButton}
                    onClick={() => setMemoryDialogOpen(true)}
                  >
                    <span className={styles.kpiLabel}>
                      <T>Q&amp;A Memories</T>
                    </span>
                    <span className={styles.kpiValue}>{snapshot.status.totalMemoriesDistilled}</span>
                    <span className={styles.kpiSub}>
                      <T>Inspect Shared Memory</T>
                    </span>
                  </button>
                  <button
                    type="button"
                    className={styles.kpiButton}
                    onClick={() => void executeAction("knowledge.open")}
                  >
                    <span className={styles.kpiLabel}>
                      <T>Wiki Pages</T>
                    </span>
                    <span className={styles.kpiValue}>{snapshot.status.totalWikiUpdates}</span>
                    <span className={styles.kpiSub}>
                      <T>Open LLM Wiki</T>
                    </span>
                  </button>
                  <div className={styles.kpiCard}>
                    <span className={styles.kpiLabel}>
                      <T>Tokens Used</T>
                    </span>
                    <span className={styles.kpiValue}>{formatTokens(totalTokens)}</span>
                    <span className={styles.kpiSub}>
                      {formatMessage(tx("{input} in / {output} out"), {
                        input: formatTokens(snapshot.status.totalInputTokens),
                        output: formatTokens(snapshot.status.totalOutputTokens),
                      })}
                    </span>
                  </div>
                </div>

                {latestRun ? (
                  <section className={styles.card} aria-label={tx("Latest dream reflection")}>
                    <div className={styles.cardHeader}>
                      <div className={styles.titleRow}>
                        <h4 className={styles.cardTitle}>
                          <T>Latest Meditation</T>
                        </h4>
                        <Badge tone={latestRun.tier === "l3" ? "success" : latestRun.tier === "l2" ? "accent" : undefined}>
                          {tierTagLabel(latestRun.tier)}
                        </Badge>
                        <Badge tone={statusTone(latestRun.status)}>
                          {statusLabel(latestRun.status, tx)}
                        </Badge>
                        <Badge>{triggerLabel(latestRun.trigger, tx)}</Badge>
                      </div>
                      <div className={styles.inlineRow}>
                        <span className={styles.hint}>
                          {formatDateTime(latestRun.startedMs)} · {formatDuration(latestRun.durationMs)}
                        </span>
                        <Button
                          variant="secondary"
                          size="small"
                          onClick={() => setInspectRunId(latestRun.id)}
                        >
                          {tx("Inspect Details")}
                        </Button>
                      </div>
                    </div>
                    <RunDetailBody run={latestRun} />
                  </section>
                ) : (
                  <EmptyState icon="toolwindow-reverie" title={tx("No meditations yet")}>
                    <T>
                      Configure a Model Gateway route or independent model, then run ThoughtReverie to distill recent
                      agent chats into Q&amp;A memories and LLM Wiki pages.
                    </T>
                    <div>
                      <Button variant="primary" size="small" onClick={() => setTab("configure")}>
                        Configure Model
                      </Button>
                    </div>
                  </EmptyState>
                )}
              </>
            )}

            {tab === "history" && (
              <>
                <div className={styles.cardHeader}>
                  <span className={styles.hint}>
                    {formatMessage(tx("Showing {count} recent meditation runs"), {
                      count: snapshot.history.length,
                    })}
                  </span>
                  {snapshot.history.length > 0 && (
                    <Button
                      variant="secondary"
                      size="small"
                      disabled={isRunning}
                      onClick={() => void handleClearHistory()}
                    >
                      Clear History
                    </Button>
                  )}
                </div>

                {snapshot.history.length === 0 ? (
                  <EmptyState icon="clock" title={tx("Meditation history is empty")}>
                    <T>
                      Completed, skipped, and dry-run ThoughtReverie cycles will be recorded here with full Q&amp;A and
                      Wiki diffs.
                    </T>
                  </EmptyState>
                ) : (
                  <div className={styles.historyList}>
                    {snapshot.history.map((run) => {
                      const expanded = expandedRunId === run.id;
                      return (
                        <div className={styles.historyRow} key={run.id}>
                          <button
                            type="button"
                            className={styles.historyToggle}
                            aria-expanded={expanded}
                            onClick={() => setExpandedRunId(expanded ? null : run.id)}
                          >
                            <div className={styles.historyLeft}>
                              <div className={styles.historyTopLine}>
                                <Badge tone={run.tier === "l3" ? "success" : run.tier === "l2" ? "accent" : undefined}>
                                  {tierTagLabel(run.tier)}
                                </Badge>
                                <Badge tone={statusTone(run.status)}>{statusLabel(run.status, tx)}</Badge>
                                <Badge>{triggerLabel(run.trigger, tx)}</Badge>
                                <span>{formatDateTime(run.startedMs)}</span>
                                <span className={styles.hint}>{formatDuration(run.durationMs)}</span>
                              </div>
                              <div className={styles.historyMetaLine}>
                                <span>
                                  {formatMessage(tx("{sessions} chats · {mem} Q&A · {wiki} wiki"), {
                                    sessions: run.sessionsScanned,
                                    mem: run.memoryUpserted,
                                    wiki: run.wikiCreated + run.wikiUpdated,
                                  })}
                                </span>
                                {run.originWindow && (
                                  <span>
                                    {formatMessage(tx("Window: {label}"), { label: run.originWindow })}
                                    {run.originProjectName ? ` · ${run.originProjectName}` : ""}
                                  </span>
                                )}
                                {(run.sourceAgents?.length ?? 0) > 0 && (
                                  <span>{(run.sourceAgents ?? []).join(", ")}</span>
                                )}
                                {run.modelUsed && <code>{run.modelUsed}</code>}
                              </div>
                            </div>
                            <Icon name={expanded ? "chevron-down" : "chevron-right"} size={14} />
                          </button>
                          {expanded && (
                            <div className={styles.historyDetails}>
                              <div className={styles.cardHeader}>
                                <span className={styles.hint}>
                                  {tx("Run ID")}: <code>{run.id}</code>
                                </span>
                                <Button
                                  variant="secondary"
                                  size="small"
                                  onClick={() => setInspectRunId(run.id)}
                                >
                                  {tx("Inspect Details")}
                                </Button>
                              </div>
                              <RunDetailBody run={run} />
                            </div>
                          )}
                        </div>
                      );
                    })}
                  </div>
                )}
              </>
            )}

            {tab === "configure" && (
              <>
                <div className={styles.tierConfigBar}>
                  <Tabs
                    variant="compact"
                    activeId={configTier}
                    onSelect={(id) => {
                      setConfigTier(id as ReverieTier);
                      setTestResult(null);
                    }}
                    aria-label={tx("Memory tier configuration")}
                    items={[
                      { id: "l1", label: tx("L1 · Surface") },
                      { id: "l2", label: tx("L2 · Patterns") },
                      { id: "l3", label: tx("L3 · Principles") },
                    ]}
                  />
                  <span className={styles.hint}>
                    {configTier === "l1" ? (
                      <T>Conversations &amp; Wiki → L1 surface memory (keeps source links)</T>
                    ) : configTier === "l2" ? (
                      <T>L1 → L2 synthesized patterns with source &amp; web verification</T>
                    ) : (
                      <T>L2 → L3 deep principles with strict anti-overfitting guardrails</T>
                    )}
                  </span>
                </div>

                {configTier === "l1" ? (
                  <>
                <section className={styles.card} aria-label={tx("Model and Gateway")}>
                  <div className={styles.cardHeader}>
                    <h4 className={styles.cardTitle}>
                      <T>Model &amp; Gateway</T>
                    </h4>
                    <div className={styles.actionGroup}>
                      {draft.modelMode === "agentProxy" ? (
                        <Button
                          variant="secondary"
                          size="small"
                          onClick={() => void executeAction("file.settings", REGISTRY_PAGE)}
                        >
                          Open Agent Setup
                        </Button>
                      ) : (
                        <Button
                          variant="secondary"
                          size="small"
                          onClick={() => void executeAction("file.settings", GATEWAY_PAGE)}
                        >
                          Open Model Gateway
                        </Button>
                      )}
                      <Button
                        variant="secondary"
                        size="small"
                        disabled={testing}
                        onClick={() => void handleTest("l1")}
                      >
                        {testing ? tx("Testing…") : tx("Test Connection")}
                      </Button>
                    </div>
                  </div>
                  <p className={styles.hint}>
                    <T>
                      Bind ThoughtReverie to your Model Gateway (supports OpenAI, Anthropic, and Gemini routes),
                      configure an independent model endpoint, or proxy meditation to an existing installed coding agent.
                    </T>
                  </p>

                  <div className={styles.formGrid}>
                    <div className={styles.fieldFull}>
                      <span className={styles.fieldLabel}>
                        <T>Inference Mode</T>
                      </span>
                      <Select
                        aria-label={tx("Inference Mode")}
                        value={draft.modelMode}
                        onChange={(v) => updateDraft({ modelMode: v as ReverieModelMode })}
                        options={[
                          {
                            value: "gateway",
                            label: tx("Bind Model Gateway"),
                            detail: tx("Reuse configured routes, providers, secrets, and usage tracking"),
                          },
                          {
                            value: "agentProxy",
                            label: tx("Proxy to Existing Agent"),
                            detail: tx(
                              "Delegate meditation to an installed agent (Claude Code, Codex, Gemini, ThoughtAgent, etc.)",
                            ),
                          },
                          {
                            value: "custom",
                            label: tx("Independent Model Endpoint"),
                            detail: tx("Dedicated OpenAI-compatible, Anthropic, or Gemini endpoint"),
                          },
                        ]}
                      />
                    </div>

                    {draft.modelMode === "gateway" ? (
                      <div className={styles.fieldFull}>
                        <span className={styles.fieldLabel}>
                          <T>Gateway Route or Provider Model</T>
                        </span>
                        <Select
                          aria-label={tx("Gateway Route or Provider Model")}
                          value={draft.gatewayTarget}
                          onChange={(v) => updateDraft({ gatewayTarget: v })}
                          options={gatewayTargetOptions}
                        />
                      </div>
                    ) : draft.modelMode === "agentProxy" ? (
                      <>
                        <div className={styles.fieldFull}>
                          <span className={styles.fieldLabel}>
                            <T>Proxy Agent</T>
                          </span>
                          <Select
                            aria-label={tx("Proxy Agent")}
                            value={draft.proxyAgentId}
                            onChange={(v) => updateDraft({ proxyAgentId: v, proxyAgentModel: "" })}
                            options={proxyAgentOptions}
                          />
                        </div>
                        <div className={styles.fieldFull}>
                          <span className={styles.fieldLabel}>
                            <T>Agent Model (Optional)</T>
                          </span>
                          {proxyAgentModelOptions ? (
                            <Select
                              aria-label={tx("Agent Model (Optional)")}
                              value={draft.proxyAgentModel}
                              onChange={(v) => updateDraft({ proxyAgentModel: v })}
                              options={proxyAgentModelOptions}
                            />
                          ) : (
                            <Input
                              aria-label={tx("Agent Model (Optional)")}
                              value={draft.proxyAgentModel}
                              placeholder={tx("Leave blank for agent default model")}
                              onChange={(e) => updateDraft({ proxyAgentModel: e.target.value })}
                            />
                          )}
                        </div>
                        <div className={styles.fieldFull}>
                          <p className={styles.hint}>
                            <T>
                              Meditation runs as a clean ephemeral turn inside an open trusted window without saving
                              extra session history or editing workspace files.
                            </T>
                          </p>
                        </div>
                      </>
                    ) : (
                      <>
                        <div className={styles.field}>
                          <span className={styles.fieldLabel}>
                            <T>Protocol</T>
                          </span>
                          <Select
                            aria-label={tx("Protocol")}
                            value={draft.customProtocol}
                            onChange={(v) => updateDraft({ customProtocol: v as ModelProtocol })}
                            options={[
                              { value: "openAi", label: "OpenAI-compatible" },
                              { value: "anthropic", label: "Anthropic" },
                              { value: "gemini", label: "Gemini" },
                            ]}
                          />
                        </div>
                        <div className={styles.field}>
                          <span className={styles.fieldLabel}>
                            <T>Model ID</T>
                          </span>
                          <Input
                            aria-label={tx("Model ID")}
                            value={draft.customModel}
                            placeholder="gpt-4o-mini"
                            onChange={(e) => updateDraft({ customModel: e.target.value })}
                          />
                        </div>
                        <div className={styles.fieldFull}>
                          <span className={styles.fieldLabel}>
                            <T>Base URL</T>
                          </span>
                          <Input
                            aria-label={tx("Base URL")}
                            value={draft.customBaseUrl}
                            placeholder="https://api.openai.com/v1"
                            onChange={(e) => updateDraft({ customBaseUrl: e.target.value })}
                          />
                        </div>
                        <div className={styles.fieldFull}>
                          <div className={styles.titleRow}>
                            <span className={styles.fieldLabel}>
                              <T>API Key</T>
                            </span>
                            {draft.hasCustomApiKey && !clearApiKey && (
                              <Badge tone="success">
                                <T>Saved in ~/.thoughtworks</T>
                              </Badge>
                            )}
                            {clearApiKey && (
                              <Badge tone="warning">
                                <T>Will be cleared on save</T>
                              </Badge>
                            )}
                          </div>
                          <div className={styles.keyInputRow}>
                            <Input
                              aria-label={tx("API Key")}
                              type="password"
                              value={apiKeyInput}
                              placeholder={
                                draft.hasCustomApiKey && !clearApiKey
                                  ? tx("Leave blank to keep saved key")
                                  : tx("Enter API key (optional for local Ollama)")
                              }
                              onChange={(e) => {
                                setApiKeyInput(e.target.value);
                                setClearApiKey(false);
                              }}
                            />
                            {draft.hasCustomApiKey && !clearApiKey && (
                              <Button
                                variant="secondary"
                                size="small"
                                onClick={() => {
                                  setApiKeyInput("");
                                  setClearApiKey(true);
                                }}
                              >
                                Clear key
                              </Button>
                            )}
                          </div>
                        </div>
                      </>
                    )}

                    {draft.modelMode !== "agentProxy" && (
                      <>
                        <div className={styles.field}>
                          <span className={styles.fieldLabel}>
                            <T>Reasoning Effort</T>
                          </span>
                          <Select
                            aria-label={tx("Reasoning Effort")}
                            value={draft.reasoningEffort}
                            onChange={(v) => updateDraft({ reasoningEffort: v as ReverieReasoningEffort })}
                            options={[
                              { value: "auto", label: tx("Auto (Provider default)") },
                              { value: "low", label: tx("Low (Fast)") },
                              { value: "medium", label: tx("Medium (Balanced)") },
                              { value: "high", label: tx("High (Deep)") },
                              { value: "xhigh", label: tx("Extra High (Maximum)") },
                            ]}
                          />
                        </div>
                        <div className={styles.field}>
                          <span className={styles.fieldLabel}>
                            <T>Thinking Budget (Tokens)</T>
                          </span>
                          <Input
                            aria-label={tx("Thinking Budget (Tokens)")}
                            type="number"
                            step="1024"
                            min="0"
                            max="65536"
                            value={String(draft.thinkingBudgetTokens)}
                            onChange={(e) => {
                              const parsed = Number.parseInt(e.target.value, 10);
                              if (Number.isFinite(parsed)) updateDraft({ thinkingBudgetTokens: parsed });
                            }}
                          />
                        </div>
                        <div className={styles.field}>
                          <span className={styles.fieldLabel}>
                            <T>Temperature</T>
                          </span>
                          <Input
                            aria-label={tx("Temperature")}
                            type="number"
                            step="0.1"
                            min="0"
                            max="1.5"
                            value={String(draft.temperature)}
                            onChange={(e) => {
                              const parsed = Number.parseFloat(e.target.value);
                              if (Number.isFinite(parsed)) updateDraft({ temperature: parsed });
                            }}
                          />
                        </div>
                        <div className={styles.field}>
                          <span className={styles.fieldLabel}>
                            <T>Max Output Tokens</T>
                          </span>
                          <Input
                            aria-label={tx("Max Output Tokens")}
                            type="number"
                            step="256"
                            min="512"
                            max="32768"
                            value={String(draft.maxOutputTokens)}
                            onChange={(e) => {
                              const parsed = Number.parseInt(e.target.value, 10);
                              if (Number.isFinite(parsed)) updateDraft({ maxOutputTokens: parsed });
                            }}
                          />
                        </div>
                      </>
                    )}
                  </div>

                  {testResult && (
                    <div className={styles.successBanner} role="status">
                      {formatMessage(tx("Connected to {model} in {ms}ms: {reply}"), {
                        model: testResult.modelUsed,
                        ms: testResult.latencyMs,
                        reply: testResult.reply,
                      })}
                    </div>
                  )}
                </section>

                <section className={styles.card} aria-label={tx("Network proxy")}>
                  <h4 className={styles.cardTitle}>
                    <T>Network Proxy</T>
                  </h4>
                  <p className={styles.muted}>
                    <T>
                      Configure an independent HTTP/SOCKS5 proxy for ThoughtReverie&apos;s L1/L2/L3 model calls and web
                      verification. Inherit uses Model Gateway or IDE global proxy settings.
                    </T>
                  </p>
                  <div className={styles.formGrid}>
                    <div className={styles.field}>
                      <span className={styles.fieldLabel}>
                        <T>Proxy</T>
                      </span>
                      <Select<GatewayProxyMode>
                        aria-label={tx("Proxy")}
                        value={draft.proxy.mode}
                        onChange={(v) =>
                          updateDraft({
                            proxy: {
                              ...draft.proxy,
                              mode: v === "direct" || v === "custom" ? v : "inherit",
                            },
                          })
                        }
                        options={[
                          { value: "inherit", label: tx("Inherit global proxy") },
                          { value: "direct", label: tx("Direct (no proxy)") },
                          { value: "custom", label: tx("Custom proxy") },
                        ]}
                      />
                    </div>
                    {draft.proxy.mode === "custom" && (
                      <>
                        <div className={styles.field}>
                          <span className={styles.fieldLabel}>
                            <T>Proxy URL</T>
                          </span>
                          <Input
                            mono
                            aria-label={tx("Proxy URL")}
                            value={draft.proxy.url}
                            placeholder="http://127.0.0.1:7890"
                            onChange={(e) =>
                              updateDraft({ proxy: { ...draft.proxy, url: e.target.value } })
                            }
                          />
                        </div>
                        <div className={styles.field}>
                          <span className={styles.fieldLabel}>
                            <T>No proxy</T>
                          </span>
                          <Input
                            mono
                            aria-label={tx("No proxy")}
                            value={draft.proxy.noProxy}
                            placeholder="localhost,127.0.0.1,.internal"
                            onChange={(e) =>
                              updateDraft({ proxy: { ...draft.proxy, noProxy: e.target.value } })
                            }
                          />
                        </div>
                      </>
                    )}
                  </div>
                </section>

                <section className={styles.card} aria-label={tx("Scanning and schedule strategy")}>
                  <h4 className={styles.cardTitle}>
                    <T>Scanning &amp; Schedule Strategy</T>
                  </h4>
                  <div className={styles.checkboxRow}>
                    <Checkbox
                      checked={draft.enabled}
                      onChange={(checked) => updateDraft({ enabled: checked })}
                      label={tx("Enable scheduled automatic meditation")}
                    />
                    <Checkbox
                      checked={draft.onlyWhenIdle}
                      onChange={(checked) => updateDraft({ onlyWhenIdle: checked })}
                      label={tx("Run scheduled meditation only when all agents are idle")}
                    />
                  </div>

                  <div className={styles.formGrid}>
                    <div className={styles.field}>
                      <span className={styles.fieldLabel}>
                        <T>Meditation Interval</T>
                      </span>
                      <Select
                        aria-label={tx("Meditation Interval")}
                        value={String(draft.intervalMinutes)}
                        onChange={(v) => updateDraft({ intervalMinutes: Number.parseInt(v, 10) || 60 })}
                        options={[
                          { value: "15", label: tx("Every 15 minutes") },
                          { value: "30", label: tx("Every 30 minutes") },
                          { value: "60", label: tx("Every 1 hour") },
                          { value: "180", label: tx("Every 3 hours") },
                          { value: "360", label: tx("Every 6 hours") },
                          { value: "720", label: tx("Every 12 hours") },
                          { value: "1440", label: tx("Daily (24 hours)") },
                        ]}
                      />
                    </div>
                    <div className={styles.field}>
                      <span className={styles.fieldLabel}>
                        <T>Conversation Lookback Window</T>
                      </span>
                      <Select
                        aria-label={tx("Conversation Lookback Window")}
                        value={String(draft.lookbackHours)}
                        onChange={(v) => updateDraft({ lookbackHours: Number.parseInt(v, 10) || 24 })}
                        options={[
                          { value: "6", label: tx("Last 6 hours") },
                          { value: "12", label: tx("Last 12 hours") },
                          { value: "24", label: tx("Last 24 hours") },
                          { value: "72", label: tx("Last 3 days") },
                          { value: "168", label: tx("Last 7 days") },
                          { value: "720", label: tx("Last 30 days") },
                        ]}
                      />
                    </div>
                    <div className={styles.field}>
                      <span className={styles.fieldLabel}>
                        <T>Scan Scope</T>
                      </span>
                      <Select
                        aria-label={tx("Scan Scope")}
                        value={draft.scope}
                        onChange={(v) => updateDraft({ scope: v as ReverieScope })}
                        options={[
                          {
                            value: "allProjects",
                            label: tx("All trusted projects"),
                            detail: tx("Scan unarchived agent chats across all projects"),
                          },
                          {
                            value: "currentProject",
                            label: tx("Current project only"),
                            detail: tx("Limit scanning to the active window project"),
                          },
                        ]}
                      />
                    </div>
                    <div className={styles.field}>
                      <span className={styles.fieldLabel}>
                        <T>Min New Messages (Scheduled)</T>
                      </span>
                      <Input
                        aria-label={tx("Min New Messages (Scheduled)")}
                        type="number"
                        min="0"
                        max="500"
                        value={String(draft.minNewMessages)}
                        onChange={(e) => {
                          const parsed = Number.parseInt(e.target.value, 10);
                          if (Number.isFinite(parsed)) updateDraft({ minNewMessages: parsed });
                        }}
                      />
                    </div>
                    <div className={styles.field}>
                      <span className={styles.fieldLabel}>
                        <T>Max Sessions per Run</T>
                      </span>
                      <Input
                        aria-label={tx("Max Sessions per Run")}
                        type="number"
                        min="1"
                        max="50"
                        value={String(draft.maxSessionsPerRun)}
                        onChange={(e) => {
                          const parsed = Number.parseInt(e.target.value, 10);
                          if (Number.isFinite(parsed)) updateDraft({ maxSessionsPerRun: parsed });
                        }}
                      />
                    </div>
                    <div className={styles.field}>
                      <span className={styles.fieldLabel}>
                        <T>Max Characters per Session</T>
                      </span>
                      <Input
                        aria-label={tx("Max Characters per Session")}
                        type="number"
                        step="500"
                        min="1000"
                        max="32000"
                        value={String(draft.maxCharsPerSession)}
                        onChange={(e) => {
                          const parsed = Number.parseInt(e.target.value, 10);
                          if (Number.isFinite(parsed)) updateDraft({ maxCharsPerSession: parsed });
                        }}
                      />
                    </div>
                  </div>
                </section>

                <section className={styles.card} aria-label={tx("Consolidation targets")}>
                  <h4 className={styles.cardTitle}>
                    <T>Memory &amp; LLM Wiki Consolidation</T>
                  </h4>
                  <div className={styles.checkboxRow}>
                    <Checkbox
                      checked={draft.updateMemory}
                      onChange={(checked) => updateDraft({ updateMemory: checked })}
                      label={tx("Distill hot facts into Shared Memory (Q&A format)")}
                    />
                    <Checkbox
                      checked={draft.updateWiki}
                      onChange={(checked) => updateDraft({ updateWiki: checked })}
                      label={tx("Synthesize long-form knowledge into LLM Wiki")}
                    />
                    <Checkbox
                      checked={draft.includeMemoryComparison}
                      onChange={(checked) => updateDraft({ includeMemoryComparison: checked })}
                      label={tx("Compare against existing Shared Memory before updating")}
                    />
                    <Checkbox
                      checked={draft.includeWikiComparison}
                      onChange={(checked) => updateDraft({ includeWikiComparison: checked })}
                      label={tx("Compare against existing LLM Wiki pages before writing")}
                    />
                  </div>

                  <div className={styles.formGrid}>
                    <div className={styles.field}>
                      <span className={styles.fieldLabel}>
                        <T>Max Q&amp;A Memory Updates / Run</T>
                      </span>
                      <Input
                        aria-label={tx("Max Q&A Memory Updates / Run")}
                        type="number"
                        min="1"
                        max="30"
                        value={String(draft.maxMemoryUpdatesPerRun)}
                        onChange={(e) => {
                          const parsed = Number.parseInt(e.target.value, 10);
                          if (Number.isFinite(parsed)) updateDraft({ maxMemoryUpdatesPerRun: parsed });
                        }}
                      />
                    </div>
                    <div className={styles.field}>
                      <span className={styles.fieldLabel}>
                        <T>Max LLM Wiki Updates / Run</T>
                      </span>
                      <Input
                        aria-label={tx("Max LLM Wiki Updates / Run")}
                        type="number"
                        min="1"
                        max="15"
                        value={String(draft.maxWikiUpdatesPerRun)}
                        onChange={(e) => {
                          const parsed = Number.parseInt(e.target.value, 10);
                          if (Number.isFinite(parsed)) updateDraft({ maxWikiUpdatesPerRun: parsed });
                        }}
                      />
                    </div>
                    <div className={styles.fieldFull}>
                      <span className={styles.fieldLabel}>
                        <T>LLM Wiki Target Space</T>
                      </span>
                      <Select
                        aria-label={tx("LLM Wiki Target Space")}
                        value={draft.wikiTargetSpace}
                        onChange={(v) => updateDraft({ wikiTargetSpace: v as ReverieWikiTarget })}
                        options={[
                          {
                            value: "auto",
                            label: tx("Auto (Project space for repo topics, Global for shared topics)"),
                          },
                          { value: "project", label: tx("Always Project Wiki Space") },
                          { value: "global", label: tx("Always Global Wiki Space") },
                        ]}
                      />
                    </div>
                    <div className={styles.fieldFull}>
                      <span className={styles.fieldLabel}>
                        <T>Meditation Guidance (Optional)</T>
                      </span>
                      <textarea
                        className={styles.textarea}
                        aria-label={tx("Meditation Guidance (Optional)")}
                        value={draft.customInstructions}
                        placeholder={tx(
                          "e.g. Prioritize architecture decisions, build/test gotchas, and API contracts; skip routine formatting edits.",
                        )}
                        onChange={(e) => updateDraft({ customInstructions: e.target.value })}
                      />
                    </div>
                  </div>
                </section>
                  </>
                ) : (
                  <TierLayerConfigSection
                    tier={configTier}
                    layer={configTier === "l2" ? draft.l2Layer : draft.l3Layer}
                    gateway={gateway}
                    providers={providers}
                    apiKeyInput={configTier === "l2" ? l2ApiKeyInput : l3ApiKeyInput}
                    clearApiKey={configTier === "l2" ? clearL2ApiKey : clearL3ApiKey}
                    testing={testing}
                    testResult={testResult}
                    onUpdate={(patch) => updateLayerDraft(configTier, patch)}
                    onApiKeyChange={(val) => {
                      if (configTier === "l2") {
                        setL2ApiKeyInput(val);
                        setClearL2ApiKey(false);
                      } else {
                        setL3ApiKeyInput(val);
                        setClearL3ApiKey(false);
                      }
                    }}
                    onClearApiKey={() => {
                      if (configTier === "l2") {
                        setL2ApiKeyInput("");
                        setClearL2ApiKey(true);
                      } else {
                        setL3ApiKeyInput("");
                        setClearL3ApiKey(true);
                      }
                    }}
                    onTest={() => void handleTest(configTier)}
                  />
                )}

                <div className={styles.saveBar}>
                  <span className={styles.hint}>
                    {dirty ? <T>You have unsaved configuration changes.</T> : <T>Configuration is up to date.</T>}
                  </span>
                  <div className={styles.actionGroup}>
                    <Button
                      variant="secondary"
                      size="small"
                      disabled={!dirty || saving}
                      onClick={() => {
                        setDraftEdits(null);
                        setApiKeyInput("");
                        setClearApiKey(false);
                        setL2ApiKeyInput("");
                        setClearL2ApiKey(false);
                        setL3ApiKeyInput("");
                        setClearL3ApiKey(false);
                      }}
                    >
                      Reset
                    </Button>
                    <Button
                      variant="primary"
                      size="small"
                      disabled={!dirty || saving}
                      onClick={() => void handleSave()}
                    >
                      {saving ? tx("Saving…") : tx("Save Configuration")}
                    </Button>
                  </div>
                </div>
              </>
            )}
          </>
        ) : null}
      </div>

      <ThoughtMemoryExplorerDialog open={memoryDialogOpen} onClose={() => setMemoryDialogOpen(false)} />
      <ReverieRunDetailDialog
        runId={inspectRunId}
        backend={backend}
        onClose={() => setInspectRunId(null)}
      />
    </div>
  );
}

function RunDetailBody({ run }: { run: ReverieRunRecord }) {
  const tx = useTx();
  const hotTopics = run.hotTopics ?? [];
  const appliedMemories = run.appliedMemories ?? [];
  const appliedWiki = run.appliedWiki ?? [];
  const sourceProjects = run.sourceProjects ?? [];
  const sourceAgents = run.sourceAgents ?? [];
  return (
    <>
      <div className={styles.heroMeta}>
        {(run.originWindow || run.originProjectName) && (
          <span className={styles.metaPill}>
            <Icon name="folder" size={12} />
            <span>
              {run.originWindow
                ? formatMessage(tx("Window: {label}"), { label: run.originWindow })
                : tx("Background Scheduler")}
              {run.originProjectName ? ` · ${run.originProjectName}` : ""}
            </span>
          </span>
        )}
        {sourceProjects.length > 0 && (
          <span className={styles.metaPill}>
            <Icon name="folder" size={12} />
            <span>{sourceProjects.join(", ")}</span>
          </span>
        )}
        {sourceAgents.length > 0 && (
          <span className={styles.metaPill}>
            <Icon name="toolwindow-agents" size={12} />
            <span>{sourceAgents.join(", ")}</span>
          </span>
        )}
        <span className={styles.metaPill}>
          {formatMessage(tx("Scanned: {sessions} chats ({messages} msgs, {fresh} new)"), {
            sessions: run.sessionsScanned,
            messages: run.messagesScanned,
            fresh: run.newMessagesCount,
          })}
        </span>
        <span className={styles.metaPill}>
          {formatMessage(tx("Compared: {mem} memories · {wiki} wiki pages"), {
            mem: run.memoriesCompared,
            wiki: run.wikiPagesCompared,
          })}
        </span>
        {run.modelUsed && (
          <span className={styles.metaPill}>
            <code>{run.modelUsed}</code>
          </span>
        )}
      </div>

      {run.error && <div className={styles.errorBanner}>{run.error}</div>}

      {run.reflection && <p className={styles.reflection}>{run.reflection}</p>}

      {hotTopics.length > 0 && (
        <div className={styles.topicList}>
          {hotTopics.map((topic) => (
            <span className={styles.topicChip} key={topic}>
              {topic}
            </span>
          ))}
        </div>
      )}

      {appliedMemories.length > 0 && (
        <div className={styles.changeList}>
          <span className={styles.fieldLabel}>
            {formatMessage(tx("Q&A Memory Updates ({count})"), { count: appliedMemories.length })}
          </span>
          {appliedMemories.map((item, idx) => (
            // oxlint-disable-next-line react/no-array-index-key -- items may repeat or are positional; index is the stable identity
            <MemoryChangeCard item={item} key={`${item.projectKey}-${item.key}-${idx}`} />
          ))}
        </div>
      )}

      {appliedWiki.length > 0 && (
        <div className={styles.changeList}>
          <span className={styles.fieldLabel}>
            {formatMessage(tx("LLM Wiki Updates ({count})"), { count: appliedWiki.length })}
          </span>
          {appliedWiki.map((item, idx) => (
            // oxlint-disable-next-line react/no-array-index-key -- items may repeat or are positional; index is the stable identity
            <WikiChangeCard item={item} key={`${item.space}-${item.title}-${idx}`} />
          ))}
        </div>
      )}
    </>
  );
}

function MemoryChangeCard({ item }: { item: ReverieMemoryChange }) {
  const tx = useTx();
  const confidencePct =
    typeof item.confidence === "number" && Number.isFinite(item.confidence)
      ? Math.round(item.confidence * 100)
      : null;
  const parentKeys = item.parentKeys ?? [];
  return (
    <div className={styles.changeItem}>
      <div className={styles.changeHead}>
        <span className={styles.changeKey}>{item.key}</span>
        <div className={styles.inlineRow}>
          <Badge tone={item.tier === "l3" ? "success" : item.tier === "l2" ? "accent" : undefined}>
            {tierTagLabel(item.tier)}
          </Badge>
          <Badge tone={item.action === "delete" ? "warning" : "success"}>
            {item.action === "delete" ? tx("Removed") : tx("Q&A Saved")}
          </Badge>
          {confidencePct != null && <Badge>{`${confidencePct}%`}</Badge>}
          <Badge>{item.projectName}</Badge>
        </div>
      </div>
      {item.action !== "delete" && (
        <div className={styles.qaBlock}>
          <div className={styles.qaQuestion}>Q: {item.question}</div>
          <div className={styles.qaAnswer}>A: {item.answer}</div>
        </div>
      )}
      {item.generalizability && (
        <span className={styles.changeReason}>
          {tx("Boundary")}: {item.generalizability}
        </span>
      )}
      {parentKeys.length > 0 && (
        <span className={styles.changeReason}>
          {tx("Derived from")}: {parentKeys.join(", ")}
        </span>
      )}
      {item.reason && <span className={styles.changeReason}>{item.reason}</span>}
    </div>
  );
}

function WikiChangeCard({ item }: { item: ReverieWikiChange }) {
  const tx = useTx();
  return (
    <div className={styles.changeItem}>
      <div className={styles.changeHead}>
        <span className={styles.changeKey}>{item.title}</span>
        <div className={styles.inlineRow}>
          <Badge tone="success">{item.action === "update" ? tx("Updated") : tx("Created")}</Badge>
          <Badge>{item.kind}</Badge>
          <Badge>{item.space === "global" ? tx("Global") : tx("Project")}</Badge>
        </div>
      </div>
      {item.summary && <span className={styles.qaAnswer}>{item.summary}</span>}
      {item.reason && <span className={styles.changeReason}>{item.reason}</span>}
    </div>
  );
}

type DetailTab = "trace" | "conversation" | "contexts" | "outputs";

interface ParsedTurn {
  role: "user" | "agent" | "note";
  label: string;
  text: string;
}

function parseContextTurns(excerpt: string): ParsedTurn[] {
  const lines = excerpt.split("\n");
  const turns: ParsedTurn[] = [];
  for (const line of lines) {
    if (line.startsWith("[User]:")) {
      turns.push({ role: "user", label: "User", text: line.slice("[User]:".length).trim() });
    } else if (line.startsWith("[Agent]:")) {
      turns.push({ role: "agent", label: "Agent", text: line.slice("[Agent]:".length).trim() });
    } else if (turns.length > 0 && !line.startsWith("… (")) {
      turns[turns.length - 1]!.text += `\n${line}`;
    } else if (line.trim()) {
      turns.push({ role: "note", label: "Context", text: line.trim() });
    }
  }
  return turns;
}

function stepIcon(kind: string): string {
  switch (kind) {
    case "scan":
      return "search";
    case "compare_memory":
    case "compare_wiki":
      return "book";
    case "llm_presummarize":
    case "llm_meditate":
      return "toolwindow-reverie";
    case "apply_memory":
    case "apply_wiki":
      return "check";
    default:
      return "info";
  }
}

function stepDotClass(status: string): string | undefined {
  switch (status) {
    case "completed":
      return styles.traceDotCompleted;
    case "running":
      return styles.traceDotRunning;
    case "skipped":
      return styles.traceDotSkipped;
    case "failed":
      return styles.traceDotFailed;
    default:
      return undefined;
  }
}

function ReverieRunDetailDialog({
  runId,
  backend,
  onClose,
}: {
  runId: string | null;
  backend: ReverieBackend;
  onClose: () => void;
}) {
  if (!runId) return null;
  return <ReverieRunDetailDialogInner key={runId} runId={runId} backend={backend} onClose={onClose} />;
}

function ReverieRunDetailDialogInner({
  runId,
  backend,
  onClose,
}: {
  runId: string;
  backend: ReverieBackend;
  onClose: () => void;
}) {
  const tx = useTx();
  const [detail, setDetail] = useState<ReverieRunDetail | null>(null);
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState<string | null>(null);
  const [activeTab, setActiveTab] = useState<DetailTab>("trace");
  const [expandedSteps, setExpandedSteps] = useState<Record<string, boolean>>({});
  const [expandedSources, setExpandedSources] = useState<Record<string, boolean>>({});

  const applyFetched = useCallback((res: ReverieRunDetail) => {
    setDetail(res);
    setError(null);
    const fetchedSources = res.sources ?? [];
    if (fetchedSources.length > 0) {
      const firstKey = `${fetchedSources[0]!.projectKey}::${fetchedSources[0]!.taskId}`;
      setExpandedSources((prev) => (Object.keys(prev).length === 0 ? { [firstKey]: true } : prev));
    }
  }, []);

  const refreshDetail = useCallback(() => {
    setLoading(true);
    setError(null);
    void backend
      .runDetail(runId)
      .then(applyFetched)
      .catch((e: unknown) => {
        setError(e instanceof Error ? e.message : String(e));
      })
      .finally(() => {
        setLoading(false);
      });
  }, [applyFetched, backend, runId]);

  useEffect(() => {
    let alive = true;
    const load = (silent: boolean) => {
      void backend
        .runDetail(runId)
        .then((res) => {
          if (alive) applyFetched(res);
        })
        .catch((e: unknown) => {
          if (alive) setError(e instanceof Error ? e.message : String(e));
        })
        .finally(() => {
          if (alive && !silent) setLoading(false);
        });
    };
    load(false);
    const unlisten = onIdeEvent("reverieChanged", () => load(true));
    return () => {
      alive = false;
      unlisten();
    };
  }, [applyFetched, backend, runId]);

  const projectSummaries = useMemo(() => {
    const map = new Map<
      string,
      { name: string; root: string | null; windows: string[]; sessions: number }
    >();
    for (const src of detail?.sources ?? []) {
      const existing = map.get(src.projectKey);
      if (existing) {
        existing.sessions += 1;
        for (const w of src.windowLabels ?? []) {
          if (!existing.windows.includes(w)) existing.windows.push(w);
        }
      } else {
        map.set(src.projectKey, {
          name: src.projectName,
          root: src.projectRoot ?? null,
          windows: [...(src.windowLabels ?? [])],
          sessions: 1,
        });
      }
    }
    return [...map.values()];
  }, [detail]);

  const agentSummaries = useMemo(() => {
    const map = new Map<string, number>();
    for (const src of detail?.sources ?? []) {
      map.set(src.provider, (map.get(src.provider) ?? 0) + 1);
    }
    return [...map.entries()];
  }, [detail]);

  const run = detail?.run ?? null;
  const sources = detail?.sources ?? [];
  const steps = detail?.steps ?? [];
  const comparedMemories = detail?.comparedMemories ?? [];
  const comparedWiki = detail?.comparedWiki ?? [];
  const appliedMemories = run?.appliedMemories ?? [];
  const appliedWiki = run?.appliedWiki ?? [];

  return (
    <Dialog
      open
      onClose={onClose}
      title={tx("Meditation Execution Details")}
      width={880}
      resizable="both"
      minWidth={560}
      minHeight={420}
      className={styles.detailDialog}
      buttons={[
        {
          label: tx("Refresh"),
          onClick: refreshDetail,
        },
        { label: tx("Close"), role: "cancel", onClick: onClose },
      ]}
    >
      <div className={styles.detailDialogBody}>
        {loading && !detail ? (
          <div className={styles.phaseBanner} role="status">
            <Spinner size={14} />
            <span>{tx("Loading execution details…")}</span>
          </div>
        ) : error ? (
          <div className={styles.errorBanner} role="alert">
            {error}
          </div>
        ) : detail && run ? (
          <>
            <section className={styles.provenanceCard} aria-label={tx("Triggered From")}>
              <div className={styles.provenanceHeader}>
                <div className={styles.titleRow}>
                  <Badge tone={run.tier === "l3" ? "success" : run.tier === "l2" ? "accent" : undefined}>
                    {tierTagLabel(run.tier)}
                  </Badge>
                  <Badge tone={statusTone(run.status)}>{statusLabel(run.status, tx)}</Badge>
                  <Badge>{triggerLabel(run.trigger, tx)}</Badge>
                  <Badge>
                    {detail.scope === "currentProject"
                      ? tx("Scope: Current project only")
                      : tx("Scope: All trusted projects")}
                  </Badge>
                  {run.modelUsed && (
                    <span className={styles.metaPill}>
                      <code>{run.modelUsed}</code>
                    </span>
                  )}
                </div>
                <span className={styles.hint}>
                  {formatDateTime(run.startedMs)} · {formatDuration(run.durationMs)}
                  {run.inputTokens != null && run.outputTokens != null
                    ? ` · ${formatMessage(tx("{input} in / {output} out"), {
                        input: formatTokens(run.inputTokens),
                        output: formatTokens(run.outputTokens),
                      })}`
                    : ""}
                </span>
              </div>

              <div className={styles.provenanceGrid}>
                <div className={styles.provenanceItem}>
                  <span className={styles.provenanceLabel}>{tx("Triggered From")}</span>
                  <div className={styles.provenanceValue}>
                    {detail.originWindow ? (
                      <Badge tone="accent">
                        {formatMessage(tx("Window: {label}"), { label: detail.originWindow })}
                      </Badge>
                    ) : (
                      <Badge>{tx("Background Scheduler")}</Badge>
                    )}
                    {detail.originProjectName && <span>{detail.originProjectName}</span>}
                  </div>
                  {detail.originProjectRoot && (
                    <span className={styles.provenancePath} title={detail.originProjectRoot}>
                      {detail.originProjectRoot}
                    </span>
                  )}
                </div>

                <div className={styles.provenanceItem}>
                  <span className={styles.provenanceLabel}>{tx("Source Projects & Windows")}</span>
                  <div className={styles.provenanceValue}>
                    {projectSummaries.length > 0 ? (
                      projectSummaries.map((p) => (
                        <span className={styles.metaPill} key={`${p.name}-${p.root ?? ""}`} title={p.root ?? p.name}>
                          <Icon name="folder" size={12} />
                          <span>{p.name}</span>
                          {p.windows.length > 0 ? (
                            <Badge tone="accent">
                              {formatMessage(tx("Window: {label}"), { label: p.windows.join(", ") })}
                            </Badge>
                          ) : (
                            <Badge>{tx("Historical (Window Closed)")}</Badge>
                          )}
                        </span>
                      ))
                    ) : (
                      <span className={styles.hint}>—</span>
                    )}
                  </div>
                </div>

                <div className={styles.provenanceItem}>
                  <span className={styles.provenanceLabel}>{tx("Source Agents")}</span>
                  <div className={styles.provenanceValue}>
                    {agentSummaries.length > 0 ? (
                      agentSummaries.map(([provider, count]) => (
                        <span className={styles.agentChip} key={provider}>
                          <Icon name={providerIcon(provider)} size={12} />
                          <span>{provider}</span>
                          <span className={styles.hint}>×{count}</span>
                        </span>
                      ))
                    ) : (
                      <span className={styles.hint}>—</span>
                    )}
                  </div>
                </div>
              </div>
            </section>

            <div className={styles.detailTabsBar}>
              <Tabs
                variant="compact"
                activeId={activeTab}
                onSelect={(id) => setActiveTab(id as DetailTab)}
                aria-label={tx("Meditation Execution Details")}
                items={[
                  { id: "trace", label: `${tx("Execution Trace")} (${steps.length})` },
                  { id: "conversation", label: tx("Meditation Conversation") },
                  { id: "contexts", label: `${tx("Source Contexts")} (${sources.length})` },
                  {
                    id: "outputs",
                    label: `${tx("Outputs & Raw I/O")} (${appliedMemories.length + appliedWiki.length})`,
                  },
                ]}
              />
            </div>

            <div className={styles.detailScroll}>
              {activeTab === "trace" && (
                <>
                  {run.error && <div className={styles.errorBanner}>{run.error}</div>}
                  {steps.length === 0 ? (
                    <EmptyState icon="toolwindow-reverie" title={tx("No execution steps recorded for this run.")} />
                  ) : (
                    <div className={styles.traceTimeline}>
                      {steps.map((step, idx) => (
                        <ExecutionStepRow
                          key={step.id}
                          step={step}
                          isLast={idx === steps.length - 1}
                          expanded={!!expandedSteps[step.id]}
                          onToggle={() =>
                            setExpandedSteps((prev) => ({ ...prev, [step.id]: !prev[step.id] }))
                          }
                        />
                      ))}
                    </div>
                  )}

                  {run.reflection && (
                    <div className={styles.reflectionBubble}>
                      <span className={styles.reflectionAvatar} aria-hidden="true">
                        <Icon name="toolwindow-reverie" size={14} />
                      </span>
                      <div className={styles.reflectionContent}>
                        <span className={styles.fieldLabel}>{tx("Distilled Reflection")}</span>
                        <p className={styles.reflection}>{run.reflection}</p>
                        {(run.hotTopics?.length ?? 0) > 0 && (
                          <div className={styles.topicList}>
                            {(run.hotTopics ?? []).map((topic) => (
                              <span className={styles.topicChip} key={topic}>
                                {topic}
                              </span>
                            ))}
                          </div>
                        )}
                      </div>
                    </div>
                  )}
                </>
              )}

              {activeTab === "conversation" && (
                <>
                  {!detail.promptPreview && !detail.rawModelOutput && !run.reflection ? (
                    <EmptyState
                      icon="toolwindow-reverie"
                      title={tx("No meditation conversation content was recorded for this run.")}
                    />
                  ) : (
                    <>
                      {run.reflection && (
                        <div className={styles.reflectionBubble}>
                          <span className={styles.reflectionAvatar} aria-hidden="true">
                            <Icon name="toolwindow-reverie" size={14} />
                          </span>
                          <div className={styles.reflectionContent}>
                            <span className={styles.fieldLabel}>{tx("Distilled Reflection")}</span>
                            <p className={styles.reflection}>{run.reflection}</p>
                          </div>
                        </div>
                      )}
                      {detail.promptPreview && (
                        <div className={styles.card}>
                          <span className={styles.fieldLabel}>{tx("Meditation Prompt Context")}</span>
                          <pre className={styles.tracePre}>{detail.promptPreview}</pre>
                        </div>
                      )}
                      {detail.rawModelOutput && (
                        <div className={styles.card}>
                          <span className={styles.fieldLabel}>{tx("Raw Model Output")}</span>
                          <pre className={styles.tracePre}>{detail.rawModelOutput}</pre>
                        </div>
                      )}
                    </>
                  )}
                </>
              )}

              {activeTab === "contexts" && (
                <>
                  {sources.length === 0 ? (
                    <EmptyState
                      icon="toolwindow-agents"
                      title={tx("No agent conversation contexts were attached to this run.")}
                    />
                  ) : (
                    <div className={styles.sourceList}>
                      {sources.map((src) => {
                        const key = `${src.projectKey}::${src.taskId}`;
                        return (
                          <ContextSourceCard
                            key={key}
                            source={src}
                            expanded={!!expandedSources[key]}
                            onToggle={() =>
                              setExpandedSources((prev) => ({ ...prev, [key]: !prev[key] }))
                            }
                          />
                        );
                      })}
                    </div>
                  )}

                  {comparedMemories.length > 0 && (
                    <div className={styles.card}>
                      <span className={styles.fieldLabel}>
                        {formatMessage(tx("Compared Shared Memories ({count})"), {
                          count: comparedMemories.length,
                        })}
                      </span>
                      <div className={styles.comparedChipList}>
                        {comparedMemories.map((m, i) => (
                          // oxlint-disable-next-line react/no-array-index-key -- items may repeat or are positional; index is the stable identity
                          <span className={styles.comparedChip} key={`${m.projectName}-${m.key}-${i}`}>
                            <code>{m.key}</code>
                            <span>{m.projectName}</span>
                            <span className={styles.hint}>{m.author}</span>
                          </span>
                        ))}
                      </div>
                    </div>
                  )}

                  {comparedWiki.length > 0 && (
                    <div className={styles.card}>
                      <span className={styles.fieldLabel}>
                        {formatMessage(tx("Compared LLM Wiki Pages ({count})"), {
                          count: comparedWiki.length,
                        })}
                      </span>
                      <div className={styles.comparedChipList}>
                        {comparedWiki.map((w) => (
                          <span className={styles.comparedChip} key={`${w.space}-${w.pageId}`}>
                            <code>{w.title}</code>
                            <Badge>{w.kind}</Badge>
                          </span>
                        ))}
                      </div>
                    </div>
                  )}
                </>
              )}

              {activeTab === "outputs" && (
                <>
                  {appliedMemories.length === 0 && appliedWiki.length === 0 ? (
                    <EmptyState
                      icon="book"
                      title={tx("No knowledge changes were generated in this run.")}
                    />
                  ) : (
                    <>
                      {appliedMemories.length > 0 && (
                        <div className={styles.changeList}>
                          <span className={styles.fieldLabel}>
                            {formatMessage(tx("Q&A Memory Updates ({count})"), {
                              count: appliedMemories.length,
                            })}
                          </span>
                          {appliedMemories.map((item, idx) => (
                            // oxlint-disable-next-line react/no-array-index-key -- items may repeat or are positional; index is the stable identity
                            <MemoryChangeCard item={item} key={`${item.projectKey}-${item.key}-${idx}`} />
                          ))}
                        </div>
                      )}
                      {appliedWiki.length > 0 && (
                        <div className={styles.changeList}>
                          <span className={styles.fieldLabel}>
                            {formatMessage(tx("LLM Wiki Updates ({count})"), {
                              count: appliedWiki.length,
                            })}
                          </span>
                          {appliedWiki.map((item, idx) => (
                            // oxlint-disable-next-line react/no-array-index-key -- items may repeat or are positional; index is the stable identity
                            <WikiChangeCard item={item} key={`${item.space}-${item.title}-${idx}`} />
                          ))}
                        </div>
                      )}
                    </>
                  )}

                  {detail.promptPreview && (
                    <details className={styles.rawDetails}>
                      <summary className={styles.rawSummary}>{tx("Meditation Prompt Context")}</summary>
                      <div className={styles.rawBody}>
                        <pre className={styles.tracePre}>{detail.promptPreview}</pre>
                      </div>
                    </details>
                  )}

                  {detail.rawModelOutput && (
                    <details className={styles.rawDetails}>
                      <summary className={styles.rawSummary}>{tx("Raw Model Output")}</summary>
                      <div className={styles.rawBody}>
                        <pre className={styles.tracePre}>{detail.rawModelOutput}</pre>
                      </div>
                    </details>
                  )}
                </>
              )}
            </div>
          </>
        ) : null}
      </div>
    </Dialog>
  );
}

function ExecutionStepRow({
  step,
  isLast,
  expanded,
  onToggle,
}: {
  step: ReverieExecutionStep;
  isLast: boolean;
  expanded: boolean;
  onToggle: () => void;
}) {
  const tx = useTx();
  const hasDetail = !!step.detail;
  const content = (
    <>
      <div className={styles.traceHeadMain}>
        <div className={styles.traceTitleRow}>
          {step.status === "running" ? (
            <Spinner size={12} />
          ) : (
            <Icon name={stepIcon(step.kind)} size={13} />
          )}
          <span className={styles.traceTitle}>{step.title}</span>
          <Badge>{phaseLabel(step.phase, tx)}</Badge>
        </div>
        {step.summary && <span className={styles.traceSummary}>{step.summary}</span>}
      </div>
      <div className={styles.traceRight}>
        <span>{formatDuration(step.durationMs)}</span>
        {hasDetail && (
          <Icon name={expanded ? "chevron-down" : "chevron-right"} size={13} />
        )}
      </div>
    </>
  );

  return (
    <div className={styles.traceStep}>
      <div className={styles.traceRail} aria-hidden="true">
        <span className={clsx(styles.traceDot, stepDotClass(step.status))} />
        {!isLast && <span className={styles.traceLine} />}
      </div>
      <div className={styles.traceCard}>
        {hasDetail ? (
          <button
            type="button"
            className={styles.traceHead}
            aria-expanded={expanded}
            aria-label={expanded ? tx("Hide step output") : tx("View step output")}
            onClick={onToggle}
          >
            {content}
          </button>
        ) : (
          <div className={styles.traceHeadStatic}>{content}</div>
        )}
        {hasDetail && expanded && (
          <div className={styles.traceDetailBody}>
            <pre className={styles.tracePre}>{step.detail}</pre>
          </div>
        )}
      </div>
    </div>
  );
}

function ContextSourceCard({
  source,
  expanded,
  onToggle,
}: {
  source: ReverieContextSource;
  expanded: boolean;
  onToggle: () => void;
}) {
  const tx = useTx();
  const turns = useMemo(() => parseContextTurns(source.contextExcerpt ?? ""), [source.contextExcerpt]);
  const windows = source.windowLabels ?? [];
  return (
    <div className={styles.sourceCard}>
      <button
        type="button"
        className={styles.sourceHead}
        aria-expanded={expanded}
        onClick={onToggle}
      >
        <div className={styles.sourceHeadLeft}>
          <div className={styles.sourceProvenanceRow}>
            {windows.length > 0 ? (
              windows.map((win) => (
                <Badge tone="accent" key={win}>
                  {formatMessage(tx("Window: {label}"), { label: win })}
                </Badge>
              ))
            ) : (
              <Badge>{tx("Historical (Window Closed)")}</Badge>
            )}
            <span className={styles.metaPill} title={source.projectRoot ?? source.projectKey}>
              <Icon name="folder" size={12} />
              <span>{source.projectName}</span>
            </span>
            <span className={styles.agentChip}>
              <Icon name={providerIcon(source.provider)} size={12} />
              <span>{source.provider}</span>
            </span>
          </div>
          <div className={styles.sourceTitleLine}>
            <span className={styles.sourceSessionTitle}>{source.taskTitle}</span>
            <span className={styles.hint}>
              {formatMessage(tx("{count} msgs ({fresh} new)"), {
                count: source.messageCount,
                fresh: source.newMessageCount,
              })}
            </span>
            <span className={styles.hint}>{formatDateTime(source.updatedMs)}</span>
          </div>
          {source.projectRoot && (
            <span className={styles.provenancePath} title={source.projectRoot}>
              {source.projectRoot}
            </span>
          )}
        </div>
        <div className={styles.traceRight}>
          <span>{expanded ? tx("Hide context") : tx("View context")}</span>
          <Icon name={expanded ? "chevron-down" : "chevron-right"} size={13} />
        </div>
      </button>

      {expanded && (
        <div className={styles.sourceExcerptWrap}>
          {turns.length > 0 ? (
            <div className={styles.sourceTurns}>
              {turns.map((turn, i) => (
                <div
                  // oxlint-disable-next-line react/no-array-index-key -- items may repeat or are positional; index is the stable identity
                  key={`${turn.role}-${i}`}
                  className={clsx(
                    styles.sourceTurn,
                    turn.role === "user" && styles.sourceTurnUser,
                    turn.role === "agent" && styles.sourceTurnAgent,
                  )}
                >
                  <span className={styles.sourceRole}>
                    {turn.role === "agent" ? source.provider : turn.label}
                  </span>
                  <span className={styles.sourceContent}>{turn.text}</span>
                </div>
              ))}
            </div>
          ) : (
            <pre className={styles.tracePre}>{source.contextExcerpt}</pre>
          )}
        </div>
      )}
    </div>
  );
}

function TierLayerConfigSection({
  tier,
  layer,
  gateway,
  providers,
  apiKeyInput,
  clearApiKey,
  testing,
  testResult,
  onUpdate,
  onApiKeyChange,
  onClearApiKey,
  onTest,
}: {
  tier: "l2" | "l3";
  layer: NormalizedLayerConfig;
  gateway: GatewaySnapshot | null;
  providers: readonly AgentProvider[];
  apiKeyInput: string;
  clearApiKey: boolean;
  testing: boolean;
  testResult: ReverieConnectionTest | null;
  onUpdate: (patch: Partial<NormalizedLayerConfig>) => void;
  onApiKeyChange: (value: string) => void;
  onClearApiKey: () => void;
  onTest: () => void;
}) {
  const tx = useTx();

  const gatewayTargetOptions = useMemo(() => {
    const opts: Array<{ value: string; label: string; detail?: string }> = [
      { value: "", label: tx("Auto (first enabled Gateway route or model)") },
    ];
    if (gateway) {
      const gwConfig = normalizeGatewayConfig(gateway.config);
      for (const route of gwConfig.routes) {
        if (!route.enabled) continue;
        opts.push({
          value: `route:${route.id}`,
          label: `${tx("Route")}: ${route.name}`,
          detail: formatMessage(tx("{count} targets"), { count: route.targets.length }),
        });
      }
      for (const provider of gwConfig.providers) {
        if (!provider.enabled) continue;
        for (const model of provider.models) {
          opts.push({
            value: `${provider.id}/${model.id}`,
            label: `${provider.name} / ${model.name || model.id}`,
            detail: provider.protocol.toUpperCase(),
          });
        }
      }
    }
    if (layer.gatewayTarget && !opts.some((o) => o.value === layer.gatewayTarget)) {
      opts.push({ value: layer.gatewayTarget, label: layer.gatewayTarget, detail: tx("Configured target") });
    }
    return opts;
  }, [gateway, layer.gatewayTarget, tx]);

  const proxyAgentOptions = useMemo(() => {
    const opts: Array<{ value: string; label: string; detail?: string }> = [
      { value: "", label: tx("Auto (first installed agent)") },
    ];
    const sorted = [...providers]
      .filter((p) => p.id.toLowerCase() !== THOUGHT_REVERIE_ID)
      .sort((a, b) => Number(b.installed) - Number(a.installed) || a.name.localeCompare(b.name));
    for (const p of sorted) {
      const driverTag = (p.driver || "acp").toUpperCase();
      opts.push({
        value: p.id,
        label: p.name || p.id,
        detail: p.installed ? `${tx("Installed")} · ${driverTag}` : `${tx("Not installed")} · ${driverTag}`,
      });
    }
    if (layer.proxyAgentId && !opts.some((o) => o.value === layer.proxyAgentId)) {
      opts.push({ value: layer.proxyAgentId, label: layer.proxyAgentId, detail: tx("Configured agent") });
    }
    return opts;
  }, [layer.proxyAgentId, providers, tx]);

  const selectedProxyProvider = useMemo(() => {
    if (!layer.proxyAgentId) {
      return providers.find((p) => p.installed && p.id.toLowerCase() !== THOUGHT_REVERIE_ID) ?? null;
    }
    return providers.find((p) => p.id.toLowerCase() === layer.proxyAgentId.toLowerCase()) ?? null;
  }, [layer.proxyAgentId, providers]);

  const proxyAgentModelOptions = useMemo(() => {
    const modelOpt = selectedProxyProvider?.config.find((c) => c.category === "model");
    if (!modelOpt?.values.length) return null;
    const opts: Array<{ value: string; label: string; detail?: string }> = [
      { value: "", label: tx("Agent default model") },
    ];
    for (const val of modelOpt.values) {
      opts.push({
        value: val.value,
        label: val.name || val.value,
        detail: val.description ?? undefined,
      });
    }
    if (layer.proxyAgentModel && !opts.some((o) => o.value === layer.proxyAgentModel)) {
      opts.push({ value: layer.proxyAgentModel, label: layer.proxyAgentModel, detail: tx("Configured model") });
    }
    return opts;
  }, [layer.proxyAgentModel, selectedProxyProvider, tx]);

  return (
    <>
      <section
        className={styles.card}
        aria-label={tier === "l2" ? tx("L2 Model and Compute") : tx("L3 Model and Compute")}
      >
        <div className={styles.cardHeader}>
          <h4 className={styles.cardTitle}>
            {tier === "l2" ? (
              <T>L2 Model, Gateway &amp; Reasoning Compute</T>
            ) : (
              <T>L3 Model, Gateway &amp; Reasoning Compute</T>
            )}
          </h4>
          <div className={styles.actionGroup}>
            {layer.modelMode === "agentProxy" ? (
              <Button
                variant="secondary"
                size="small"
                onClick={() => void executeAction("file.settings", REGISTRY_PAGE)}
              >
                Open Agent Setup
              </Button>
            ) : (
              <Button
                variant="secondary"
                size="small"
                onClick={() => void executeAction("file.settings", GATEWAY_PAGE)}
              >
                Open Model Gateway
              </Button>
            )}
            <Button variant="secondary" size="small" disabled={testing} onClick={onTest}>
              {testing ? tx("Testing…") : tx("Test Connection")}
            </Button>
          </div>
        </div>
        <p className={styles.hint}>
          {tier === "l2" ? (
            <T>
              Configure an independent model or proxy agent and reasoning budget for L1 → L2 cross-verified pattern
              synthesis.
            </T>
          ) : (
            <T>
              Configure a deeper reasoning model or proxy agent for L2 → L3 principle abstraction with stricter
              anti-overfitting discipline.
            </T>
          )}
        </p>

        <div className={styles.formGrid}>
          <div className={styles.fieldFull}>
            <span className={styles.fieldLabel}>
              <T>Inference Mode</T>
            </span>
            <Select
              aria-label={tx("Inference Mode")}
              value={layer.modelMode}
              onChange={(v) => onUpdate({ modelMode: v as ReverieModelMode })}
              options={[
                {
                  value: "gateway",
                  label: tx("Bind Model Gateway"),
                  detail: tx("Reuse configured routes, providers, secrets, and usage tracking"),
                },
                {
                  value: "agentProxy",
                  label: tx("Proxy to Existing Agent"),
                  detail: tx(
                    "Delegate meditation to an installed agent (Claude Code, Codex, Gemini, ThoughtAgent, etc.)",
                  ),
                },
                {
                  value: "custom",
                  label: tx("Independent Model Endpoint"),
                  detail: tx("Dedicated OpenAI-compatible, Anthropic, or Gemini endpoint"),
                },
              ]}
            />
          </div>

          {layer.modelMode === "gateway" ? (
            <div className={styles.fieldFull}>
              <span className={styles.fieldLabel}>
                <T>Gateway Route or Provider Model</T>
              </span>
              <Select
                aria-label={tx("Gateway Route or Provider Model")}
                value={layer.gatewayTarget}
                onChange={(v) => onUpdate({ gatewayTarget: v })}
                options={gatewayTargetOptions}
              />
            </div>
          ) : layer.modelMode === "agentProxy" ? (
            <>
              <div className={styles.fieldFull}>
                <span className={styles.fieldLabel}>
                  <T>Proxy Agent</T>
                </span>
                <Select
                  aria-label={tx("Proxy Agent")}
                  value={layer.proxyAgentId}
                  onChange={(v) => onUpdate({ proxyAgentId: v, proxyAgentModel: "" })}
                  options={proxyAgentOptions}
                />
              </div>
              <div className={styles.fieldFull}>
                <span className={styles.fieldLabel}>
                  <T>Agent Model (Optional)</T>
                </span>
                {proxyAgentModelOptions ? (
                  <Select
                    aria-label={tx("Agent Model (Optional)")}
                    value={layer.proxyAgentModel}
                    onChange={(v) => onUpdate({ proxyAgentModel: v })}
                    options={proxyAgentModelOptions}
                  />
                ) : (
                  <Input
                    aria-label={tx("Agent Model (Optional)")}
                    value={layer.proxyAgentModel}
                    placeholder={tx("Leave blank for agent default model")}
                    onChange={(e) => onUpdate({ proxyAgentModel: e.target.value })}
                  />
                )}
              </div>
            </>
          ) : (
            <>
              <div className={styles.field}>
                <span className={styles.fieldLabel}>
                  <T>Protocol</T>
                </span>
                <Select
                  aria-label={tx("Protocol")}
                  value={layer.customProtocol}
                  onChange={(v) => onUpdate({ customProtocol: v as ModelProtocol })}
                  options={[
                    { value: "openAi", label: "OpenAI-compatible" },
                    { value: "anthropic", label: "Anthropic" },
                    { value: "gemini", label: "Gemini" },
                  ]}
                />
              </div>
              <div className={styles.field}>
                <span className={styles.fieldLabel}>
                  <T>Model ID</T>
                </span>
                <Input
                  aria-label={tx("Model ID")}
                  value={layer.customModel}
                  placeholder={tier === "l3" ? "o3" : "gpt-4o"}
                  onChange={(e) => onUpdate({ customModel: e.target.value })}
                />
              </div>
              <div className={styles.fieldFull}>
                <span className={styles.fieldLabel}>
                  <T>Base URL</T>
                </span>
                <Input
                  aria-label={tx("Base URL")}
                  value={layer.customBaseUrl}
                  placeholder="https://api.openai.com/v1"
                  onChange={(e) => onUpdate({ customBaseUrl: e.target.value })}
                />
              </div>
              <div className={styles.fieldFull}>
                <div className={styles.titleRow}>
                  <span className={styles.fieldLabel}>
                    <T>API Key</T>
                  </span>
                  {layer.hasCustomApiKey && !clearApiKey && (
                    <Badge tone="success">
                      <T>Saved in ~/.thoughtworks</T>
                    </Badge>
                  )}
                  {clearApiKey && (
                    <Badge tone="warning">
                      <T>Will be cleared on save</T>
                    </Badge>
                  )}
                </div>
                <div className={styles.keyInputRow}>
                  <Input
                    aria-label={tx("API Key")}
                    type="password"
                    value={apiKeyInput}
                    placeholder={
                      layer.hasCustomApiKey && !clearApiKey
                        ? tx("Leave blank to keep saved key")
                        : tx("Enter API key (optional for local Ollama)")
                    }
                    onChange={(e) => onApiKeyChange(e.target.value)}
                  />
                  {layer.hasCustomApiKey && !clearApiKey && (
                    <Button variant="secondary" size="small" onClick={onClearApiKey}>
                      Clear key
                    </Button>
                  )}
                </div>
              </div>
            </>
          )}

          {layer.modelMode !== "agentProxy" && (
            <>
              <div className={styles.field}>
                <span className={styles.fieldLabel}>
                  <T>Reasoning Effort</T>
                </span>
                <Select
                  aria-label={tx("Reasoning Effort")}
                  value={layer.reasoningEffort}
                  onChange={(v) => onUpdate({ reasoningEffort: v as ReverieReasoningEffort })}
                  options={[
                    { value: "auto", label: tx("Auto (Provider default)") },
                    { value: "low", label: tx("Low (Fast)") },
                    { value: "medium", label: tx("Medium (Balanced)") },
                    { value: "high", label: tx("High (Deep)") },
                    { value: "xhigh", label: tx("Extra High (Maximum)") },
                  ]}
                />
              </div>
              <div className={styles.field}>
                <span className={styles.fieldLabel}>
                  <T>Thinking Budget (Tokens)</T>
                </span>
                <Input
                  aria-label={tx("Thinking Budget (Tokens)")}
                  type="number"
                  step="1024"
                  min="0"
                  max="65536"
                  value={String(layer.thinkingBudgetTokens)}
                  onChange={(e) => {
                    const parsed = Number.parseInt(e.target.value, 10);
                    if (Number.isFinite(parsed)) onUpdate({ thinkingBudgetTokens: parsed });
                  }}
                />
              </div>
              <div className={styles.field}>
                <span className={styles.fieldLabel}>
                  <T>Temperature</T>
                </span>
                <Input
                  aria-label={tx("Temperature")}
                  type="number"
                  step="0.05"
                  min="0"
                  max="1.5"
                  value={String(layer.temperature)}
                  onChange={(e) => {
                    const parsed = Number.parseFloat(e.target.value);
                    if (Number.isFinite(parsed)) onUpdate({ temperature: parsed });
                  }}
                />
              </div>
              <div className={styles.field}>
                <span className={styles.fieldLabel}>
                  <T>Max Output Tokens</T>
                </span>
                <Input
                  aria-label={tx("Max Output Tokens")}
                  type="number"
                  step="512"
                  min="512"
                  max="32768"
                  value={String(layer.maxOutputTokens)}
                  onChange={(e) => {
                    const parsed = Number.parseInt(e.target.value, 10);
                    if (Number.isFinite(parsed)) onUpdate({ maxOutputTokens: parsed });
                  }}
                />
              </div>
            </>
          )}
        </div>

        {testResult && (
          <div className={styles.successBanner} role="status">
            {formatMessage(tx("Connected to {model} in {ms}ms: {reply}"), {
              model: testResult.modelUsed,
              ms: testResult.latencyMs,
              reply: testResult.reply,
            })}
          </div>
        )}
      </section>

      <section className={styles.card} aria-label={tx("Tier schedule and batching")}>
        <h4 className={styles.cardTitle}>
          <T>Schedule &amp; Batching</T>
        </h4>
        <div className={styles.checkboxRow}>
          <Checkbox
            checked={layer.enabled}
            onChange={(checked) => onUpdate({ enabled: checked })}
            label={
              tier === "l2"
                ? tx("Enable scheduled L1 → L2 pattern distillation")
                : tx("Enable scheduled L2 → L3 principle distillation")
            }
          />
          <Checkbox
            checked={layer.onlyWhenIdle}
            onChange={(checked) => onUpdate({ onlyWhenIdle: checked })}
            label={tx("Run scheduled meditation only when all agents are idle")}
          />
        </div>

        <div className={styles.formGrid}>
          <div className={styles.field}>
            <span className={styles.fieldLabel}>
              <T>Meditation Interval</T>
            </span>
            <Select
              aria-label={tx("Meditation Interval")}
              value={String(layer.intervalMinutes)}
              onChange={(v) => onUpdate({ intervalMinutes: Number.parseInt(v, 10) || 360 })}
              options={[
                { value: "60", label: tx("Every 1 hour") },
                { value: "180", label: tx("Every 3 hours") },
                { value: "360", label: tx("Every 6 hours") },
                { value: "720", label: tx("Every 12 hours") },
                { value: "1440", label: tx("Daily (24 hours)") },
                { value: "4320", label: tx("Every 3 days") },
                { value: "10080", label: tx("Weekly (7 days)") },
              ]}
            />
          </div>
          <div className={styles.field}>
            <span className={styles.fieldLabel}>
              <T>Min Upstream Memories (Scheduled)</T>
            </span>
            <Input
              aria-label={tx("Min Upstream Memories (Scheduled)")}
              type="number"
              min="1"
              max="50"
              value={String(layer.minInputItems)}
              onChange={(e) => {
                const parsed = Number.parseInt(e.target.value, 10);
                if (Number.isFinite(parsed)) onUpdate({ minInputItems: parsed });
              }}
            />
          </div>
          <div className={styles.field}>
            <span className={styles.fieldLabel}>
              <T>Max Upstream Inputs / Run</T>
            </span>
            <Input
              aria-label={tx("Max Upstream Inputs / Run")}
              type="number"
              min="1"
              max="64"
              value={String(layer.maxInputsPerRun)}
              onChange={(e) => {
                const parsed = Number.parseInt(e.target.value, 10);
                if (Number.isFinite(parsed)) onUpdate({ maxInputsPerRun: parsed });
              }}
            />
          </div>
          <div className={styles.field}>
            <span className={styles.fieldLabel}>
              <T>Max Distilled Outputs / Run</T>
            </span>
            <Input
              aria-label={tx("Max Distilled Outputs / Run")}
              type="number"
              min="1"
              max="24"
              value={String(layer.maxOutputsPerRun)}
              onChange={(e) => {
                const parsed = Number.parseInt(e.target.value, 10);
                if (Number.isFinite(parsed)) onUpdate({ maxOutputsPerRun: parsed });
              }}
            />
          </div>
        </div>
      </section>

      <section className={styles.card} aria-label={tx("Verification and anti-overfitting")}>
        <h4 className={styles.cardTitle}>
          <T>Verification &amp; Anti-Overfitting</T>
        </h4>
        <div className={styles.checkboxRow}>
          <Checkbox
            checked={layer.allowSourceLookup}
            onChange={(checked) => onUpdate({ allowSourceLookup: checked })}
            label={tx("Retrieve linked primary literature (sessions & Wiki) when uncertain")}
          />
          <Checkbox
            checked={layer.allowWebSearch}
            onChange={(checked) => onUpdate({ allowWebSearch: checked })}
            label={tx("Cross-check uncertain claims via read-only web search")}
          />
        </div>

        <div className={styles.formGrid}>
          <div className={styles.field}>
            <span className={styles.fieldLabel}>
              <T>Min Corroborating Evidence to Promote</T>
            </span>
            <Input
              aria-label={tx("Min Corroborating Evidence to Promote")}
              type="number"
              min="1"
              max="10"
              value={String(layer.minEvidenceForPromotion)}
              onChange={(e) => {
                const parsed = Number.parseInt(e.target.value, 10);
                if (Number.isFinite(parsed)) onUpdate({ minEvidenceForPromotion: parsed });
              }}
            />
          </div>
          <div className={styles.fieldFull}>
            <span className={styles.fieldLabel}>
              <T>Tier Distillation Guidance (Optional)</T>
            </span>
            <textarea
              className={styles.textarea}
              aria-label={tx("Tier Distillation Guidance (Optional)")}
              value={layer.customInstructions}
              placeholder={
                tier === "l2"
                  ? tx(
                      "e.g. Synthesize reusable framework integration playbooks (such as FastAPI + SQLAlchemy session lifecycle) with clear boundaries.",
                    )
                  : tx(
                      "e.g. Distill only durable cross-project architectural principles backed by multiple L2 patterns; reject one-off bug recaps.",
                    )
              }
              onChange={(e) => onUpdate({ customInstructions: e.target.value })}
            />
          </div>
        </div>
      </section>
    </>
  );
}

export function ThoughtReverieToolWindow() {
  return <ThoughtReverieView mode="toolWindow" />;
}

export function ThoughtReverieSettingsPage() {
  return <ThoughtReverieView mode="settings" />;
}
