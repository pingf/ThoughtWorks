import type {
  AgentProvider,
  CursorLoginPoll,
  CursorLoginStart,
  GatewayConfig,
  GatewayModel,
  GatewaySnapshot,
  GatewayStatus,
  GatewayUsageReport,
  KiroProviderStatus,
  ModelProtocol,
  ModelProvider,
  ModelRoute,
  ProviderProbe,
  ProviderSecretUpdate,
  UsageQuery,
} from "@/bindings";
import { call, commands } from "@/platform/ipc";

export const GATEWAY_PAGE = "agents.modelGateway";
export const CURSOR_PROVIDER_PLUGIN_ID = "thoughtworks.cursor-provider";
export const CURSOR_BASE_URL = "https://api2.cursor.sh";
export const DEFAULT_CURSOR_MODELS = ["auto", "claude-4-sonnet", "claude-4-opus", "gpt-5", "composer-1"] as const;

export const KIRO_PROVIDER_PLUGIN_ID = "thoughtworks.kiro-provider";
export const KIRO_BASE_URL = "https://kiro.dev";
export const DEFAULT_KIRO_MODELS = ["auto", "claude-sonnet-4.6", "claude-opus-4.6", "claude-haiku-4.5"] as const;

export function isCursorProvider(provider: Pick<ModelProvider, "baseUrl">): boolean {
  try {
    const host = new URL(provider.baseUrl).hostname.toLowerCase();
    return host === "api2.cursor.sh" || host === "cursor.sh" || host.endsWith(".cursor.sh");
  } catch {
    return false;
  }
}

export function isKiroProvider(provider: Pick<ModelProvider, "baseUrl">): boolean {
  try {
    const host = new URL(provider.baseUrl).hostname.toLowerCase();
    return host === "kiro.dev" || host.endsWith(".kiro.dev");
  } catch {
    return false;
  }
}

export interface GatewayBackend {
  snapshot(): Promise<GatewaySnapshot>;
  save(config: GatewayConfig, secrets: ProviderSecretUpdate[]): Promise<GatewaySnapshot>;
  start(): Promise<GatewayStatus>;
  stop(): Promise<GatewayStatus>;
  token(): Promise<string>;
  usage(query: UsageQuery): Promise<GatewayUsageReport>;
  probe(id: string): Promise<ProviderProbe>;
  agents(): Promise<Pick<AgentProvider, "id" | "name">[]>;
  cursorLoginStart?(openBrowser: boolean): Promise<CursorLoginStart>;
  cursorLoginPoll?(sessionId: string): Promise<CursorLoginPoll>;
  cursorLoginCancel?(sessionId: string): Promise<void>;
  kiroStatus?(): Promise<KiroProviderStatus>;
  kiroLogin?(method: string, identityProvider?: string | null, region?: string | null): Promise<KiroProviderStatus>;
  kiroLogout?(): Promise<void>;
}

export const gatewayBackend: GatewayBackend = {
  snapshot: () => call(commands.gatewaySnapshot()),
  save: (config, secrets) => call(commands.gatewaySave(config, secrets)),
  start: () => call(commands.gatewayStart()),
  stop: () => call(commands.gatewayStop()),
  token: () => call(commands.gatewayToken()),
  usage: (query) => call(commands.gatewayUsage(query)),
  probe: (id) => call(commands.gatewayProbe(id)),
  agents: () => call(commands.agentProviders()),
  cursorLoginStart: (openBrowser) => call(commands.gatewayCursorLoginStart(openBrowser)),
  cursorLoginPoll: (sessionId) => call(commands.gatewayCursorLoginPoll(sessionId)),
  cursorLoginCancel: async (sessionId) => {
    await call(commands.gatewayCursorLoginCancel(sessionId));
  },
  kiroStatus: () => call(commands.gatewayKiroStatus()),
  kiroLogin: (method, identityProvider = null, region = null) =>
    call(commands.gatewayKiroLogin(method, identityProvider, region)),
  kiroLogout: async () => {
    await call(commands.gatewayKiroLogout());
  },
};

/** UI defaults mirror serde defaults without modifying the backend response. */
export function normalizeGatewayConfig(config: GatewayConfig): Required<GatewayConfig> {
  return {
    revision: config.revision ?? 0,
    providers: config.providers ?? [],
    routes: config.routes ?? [],
    agentBindings: config.agentBindings ?? [],
    settings: config.settings ?? { port: 47821, timeoutSeconds: 120 },
    embedding: config.embedding ?? null,
  };
}

export const protocolLabels = { openAi: "OpenAI", anthropic: "Anthropic", gemini: "Gemini" } as const;
export const DYNAMIC_GATEWAY_BINDING = "*";
export const gatewayBindingSessionHint =
  "Close or archive this agent’s connected sessions, including idle sessions, before changing or removing its binding. Then retry saving.";

export function agentGatewayProtocol(agentId: string): ModelProtocol | null {
  return agentId === "claude"
    ? "anthropic"
    : agentId === "codex" || agentId === "thought-agent"
      ? "openAi"
      : null;
}

export function compatibleGatewayModelsCount(config: Required<GatewayConfig>, agentId: string): number {
  const protocol = agentGatewayProtocol(agentId);
  if (!protocol) return 0;
  return config.providers
    .filter((provider) => provider.enabled && provider.protocol === protocol)
    .reduce((sum, provider) => sum + provider.models.length, 0);
}

export function gatewayDynamicBindingIssue(config: Required<GatewayConfig>, agentId: string): string | null {
  const protocol = agentGatewayProtocol(agentId);
  if (!protocol) return "Gateway routing is available only for Claude Code, Codex, and ThoughtWorker.";
  return compatibleGatewayModelsCount(config, agentId) > 0
    ? null
    : `No enabled ${protocolLabels[protocol]} provider with a saved model`;
}

/** Mixed routes are valid; each agent can use only enabled targets of its own protocol. */
export function gatewayBindingIssue(
  config: Required<GatewayConfig>,
  route: ModelRoute,
  agentId: string,
): string | null {
  const protocol = agentGatewayProtocol(agentId);
  if (!protocol) return "Gateway routing is available only for Claude Code, Codex, and ThoughtWorker.";
  if (!route.enabled) return "Route disabled";
  const compatible = route.targets.some((target) =>
    config.providers.some(
      (provider) =>
        provider.id === target.providerId &&
        provider.enabled &&
        provider.protocol === protocol &&
        provider.models.some((model) => model.id === target.model),
    ),
  );
  return compatible ? null : `No enabled ${protocolLabels[protocol]} target`;
}
export function gatewayConfigBindingIssue(config: Required<GatewayConfig>): string | null {
  for (const binding of config.agentBindings) {
    if (binding.routeId === DYNAMIC_GATEWAY_BINDING) {
      if (!gatewayDynamicBindingIssue(config, binding.agentId)) continue;
      const agent =
        binding.agentId === "claude"
          ? "Claude Code"
          : binding.agentId === "codex"
            ? "Codex"
            : binding.agentId === "envision-nova"
              ? "Envision Nova"
              : binding.agentId === "thought-agent"
                ? "ThoughtWorker"
                : binding.agentId;
      const protocol = agentGatewayProtocol(binding.agentId);
      return `Unbind ${agent} in Agent bindings first. Its dynamic gateway binding requires at least one enabled ${protocol ? protocolLabels[protocol] : "compatible"} provider with a saved model.`;
    }
    const route = config.routes.find((r) => r.id === binding.routeId);
    if (route && !gatewayBindingIssue(config, route, binding.agentId)) continue;
    const agent =
      binding.agentId === "claude"
        ? "Claude Code"
        : binding.agentId === "codex"
          ? "Codex"
          : binding.agentId === "envision-nova"
            ? "Envision Nova"
            : binding.agentId === "thought-agent"
              ? "ThoughtWorker"
              : binding.agentId;
    const protocol = agentGatewayProtocol(binding.agentId);
    return `Unbind ${agent} from “${route?.name ?? binding.routeId}” in Agent bindings first. Its route must stay enabled with at least one enabled ${protocol ? protocolLabels[protocol] : "compatible"} target.`;
  }
  return null;
}

export const strategyLabels = { priority: "Priority", roundRobin: "Round robin", weighted: "Weighted" } as const;
export const priceFields = [
  ["inputPrice", "Input"],
  ["outputPrice", "Output"],
  ["cacheReadPrice", "Cache read"],
  ["cacheWritePrice", "Cache write"],
] as const;
export const emptyModel = (id = ""): GatewayModel => ({
  id,
  name: id,
  inputPrice: null,
  outputPrice: null,
  cacheReadPrice: null,
  cacheWritePrice: null,
});
export const gatewayError = (error: unknown) => (error instanceof Error ? error.message : String(error));
export const isGatewayConflict = (error: unknown) =>
  typeof error === "object" && error !== null && "kind" in error && error.kind === "outOfSync";

export type SaveGateway = (config: Required<GatewayConfig>, secrets?: ProviderSecretUpdate[]) => Promise<void>;
export type ReloadGateway = () => Promise<GatewaySnapshot>;

export function money(value: number | null): string {
  return value == null
    ? "Unknown"
    : new Intl.NumberFormat("en-US", {
        style: "currency",
        currency: "USD",
        minimumFractionDigits: 2,
        maximumFractionDigits: 6,
      }).format(value);
}
