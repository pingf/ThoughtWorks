import { cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";
import type {
  AgentProvider,
  GatewaySnapshot,
  ReverieConfig,
  ReverieRunDetail,
  ReverieRunRecord,
  ReverieSnapshot,
} from "@/bindings";
import { ThoughtReverieView, type ReverieBackend } from "./ThoughtReverieView";

function makeConfig(overrides: Partial<ReverieConfig> = {}): ReverieConfig {
  return {
    enabled: false,
    intervalMinutes: 60,
    onlyWhenIdle: true,
    minNewMessages: 4,
    modelMode: "gateway",
    gatewayTarget: "",
    proxyAgentId: "",
    proxyAgentModel: "",
    customProtocol: "openAi",
    customBaseUrl: "https://api.openai.com/v1",
    customModel: "gpt-4o-mini",
    hasCustomApiKey: false,
    reasoningEffort: "auto",
    thinkingBudgetTokens: 0,
    temperature: 0.2,
    maxOutputTokens: 4096,
    lookbackHours: 24,
    scope: "allProjects",
    maxSessionsPerRun: 12,
    maxCharsPerSession: 8000,
    includeMemoryComparison: true,
    includeWikiComparison: true,
    updateMemory: true,
    updateWiki: true,
    maxMemoryUpdatesPerRun: 8,
    maxWikiUpdatesPerRun: 4,
    wikiTargetSpace: "auto",
    customInstructions: "",
    l2Layer: {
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
    },
    l3Layer: {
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
    },
    ...overrides,
  };
}

function makeRun(overrides: Partial<ReverieRunRecord> = {}): ReverieRunRecord {
  return {
    id: "run-1",
    tier: "l1",
    trigger: "manual",
    status: "succeeded",
    startedMs: Date.now() - 60_000,
    finishedMs: Date.now() - 55_000,
    durationMs: 5000,
    modelUsed: "openai/gpt-4o-mini",
    originWindow: "main",
    originProjectName: "ThoughtWorks",
    sourceProjects: ["ThoughtWorks", "alpha-service"],
    sourceAgents: ["claude", "codex"],
    sessionsScanned: 3,
    messagesScanned: 28,
    newMessagesCount: 12,
    memoriesCompared: 6,
    wikiPagesCompared: 4,
    memoryUpserted: 2,
    memoryDeleted: 0,
    wikiCreated: 1,
    wikiUpdated: 0,
    inputTokens: 1800,
    outputTokens: 650,
    reflection: "Distilled gateway auth Q&A and documented the Salvo routing architecture.",
    hotTopics: ["gateway", "salvo"],
    appliedMemories: [
      {
        action: "upsert",
        scope: "project",
        projectKey: "proj-1",
        projectName: "ThoughtWorks",
        key: "qa_gateway_auth",
        tier: "l1",
        question: "How does Model Gateway authenticate local requests?",
        answer: "Via Bearer token generated per session in GatewayService.",
        tags: ["qa", "reverie", "gateway"],
        reason: "Asked across multiple sessions",
        confidence: 0.85,
        evidenceCount: 2,
        generalizability: "",
        parentKeys: [],
        sourceRefsCount: 1,
      },
    ],
    appliedWiki: [
      {
        action: "create",
        space: "project:proj-1",
        pageId: "page-1",
        title: "Model Gateway Routing",
        kind: "overview",
        summary: "Multi-protocol routing and failover inside ide-gateway.",
        tags: ["reverie", "gateway"],
        reason: "Rich multi-turn design overview",
        opId: "reverie-run-1",
      },
    ],
    error: null,
    ...overrides,
  };
}

function makeSnapshot(overrides: Partial<ReverieSnapshot> = {}): ReverieSnapshot {
  const run = makeRun();
  return {
    config: makeConfig(),
    status: {
      running: false,
      activeTier: null,
      phase: "idle",
      phaseDetail: null,
      activeRunId: null,
      lastRunMs: run.finishedMs,
      nextRunMs: null,
      l1NextRunMs: null,
      l2NextRunMs: null,
      l3NextRunMs: null,
      totalRuns: 1,
      successfulRuns: 1,
      totalMemoriesDistilled: 2,
      totalWikiUpdates: 1,
      totalInputTokens: 1800,
      totalOutputTokens: 650,
    },
    history: [run],
    ...overrides,
  };
}

function makeGatewaySnapshot(): GatewaySnapshot {
  return {
    config: {
      revision: 1,
      providers: [
        {
          id: "openai",
          name: "OpenAI",
          protocol: "openAi",
          baseUrl: "https://api.openai.com/v1",
          enabled: true,
          models: [
            {
              id: "gpt-4o-mini",
              name: "GPT-4o mini",
              inputPrice: null,
              outputPrice: null,
              cacheReadPrice: null,
              cacheWritePrice: null,
            },
          ],
          hasApiKey: true,
        },
      ],
      routes: [
        {
          id: "dream-route",
          name: "Dream Route",
          enabled: true,
          strategy: "priority",
          targets: [{ providerId: "openai", model: "gpt-4o-mini", weight: 1 }],
        },
      ],
      agentBindings: [],
      settings: { port: 47821, timeoutSeconds: 120 },
      embedding: null,
    },
    status: { running: false, baseUrl: null, error: null },
  };
}

function makeRunDetail(run = makeRun()): ReverieRunDetail {
  return {
    run,
    originWindow: "main",
    originProjectName: "ThoughtWorks",
    originProjectRoot: "/repo/ThoughtWorks",
    scope: "allProjects",
    sources: [
      {
        windowLabels: ["main"],
        projectKey: "proj-1",
        projectName: "ThoughtWorks",
        projectRoot: "/repo/ThoughtWorks",
        provider: "claude",
        taskId: "task-1",
        taskTitle: "Gateway Auth Audit",
        messageCount: 14,
        newMessageCount: 6,
        updatedMs: Date.now() - 120_000,
        contextExcerpt:
          "[User]: How does Model Gateway authenticate local requests?\n[Agent]: Via Bearer token generated per session in GatewayService.",
      },
      {
        windowLabels: ["project-2"],
        projectKey: "proj-2",
        projectName: "alpha-service",
        projectRoot: "/repo/alpha-service",
        provider: "codex",
        taskId: "task-2",
        taskTitle: "Salvo Router Tuning",
        messageCount: 14,
        newMessageCount: 6,
        updatedMs: Date.now() - 90_000,
        contextExcerpt: "[User]: Check Salvo routing failover\n[Agent]: Configured multi-protocol router.",
      },
    ],
    comparedMemories: [
      {
        key: "qa_gateway_auth",
        scope: "project",
        projectName: "ThoughtWorks",
        origin: "auto",
        author: "thought-reverie",
      },
    ],
    comparedWiki: [
      {
        space: "project:proj-1",
        pageId: "page-1",
        title: "Model Gateway Routing",
        kind: "overview",
      },
    ],
    steps: [
      {
        id: "scan",
        phase: "scanning",
        kind: "scan",
        title: "Scanned 2 chats across 2 project(s)",
        status: "completed",
        startedMs: run.startedMs,
        durationMs: 120,
        summary: "28 messages (12 new)",
        detail: "- [window: main | ThoughtWorks (/repo/ThoughtWorks)] agent=claude · \"Gateway Auth Audit\"",
      },
      {
        id: "meditate",
        phase: "meditating",
        kind: "llm_meditate",
        title: "Meditated with openai/gpt-4o-mini",
        status: "completed",
        startedMs: (run.startedMs ?? Date.now()) + 200,
        durationMs: 4200,
        summary: "Proposed 1 memory op(s) & 1 wiki op(s)",
        detail: "Distilled gateway auth Q&A and documented the Salvo routing architecture.",
      },
    ],
    promptPreview: "## Recent Unarchived Agent Conversations\n### Session `task-1`",
    rawModelOutput: '{"reflection":"Distilled gateway auth Q&A"}',
  };
}

function createBackend(snap = makeSnapshot()): ReverieBackend {
  let current = snap;
  return {
    snapshot: vi.fn(async () => current),
    saveConfig: vi.fn(async (config) => {
      current = { ...current, config };
      return current;
    }),
    runNow: vi.fn(async (dryRun) => {
      const rec = makeRun({ id: dryRun ? "run-dry" : "run-2", trigger: dryRun ? "dryRun" : "manual" });
      current = { ...current, history: [rec, ...current.history] };
      return rec;
    }),
    runDetail: vi.fn(async (runId) => {
      const match = current.history.find((r) => r.id === runId) ?? makeRun({ id: runId });
      return makeRunDetail(match);
    }),
    cancel: vi.fn(async () => true),
    testConnection: vi.fn(async () => ({
      ok: true,
      modelUsed: "openai/gpt-4o-mini",
      latencyMs: 210,
      reply: "OK, ThoughtReverie ready.",
    })),
    clearHistory: vi.fn(async () => {
      current = { ...current, history: [] };
      return current;
    }),
    gatewaySnapshot: vi.fn(async () => makeGatewaySnapshot()),
    agentProviders: vi.fn(async (): Promise<AgentProvider[]> => [
      {
        id: "claude",
        name: "Claude Code",
        command: "claude",
        program: "claude",
        args: [],
        defaultProgram: "claude",
        defaultArgs: [],
        loginHint: null,
        commandOverridden: false,
        commandEditable: true,
        commandReadOnlyReason: null,
        installed: true,
        canSignIn: true,
        canCheckCliUpdate: false,
        env: {},
        config: [
          {
            id: "model",
            name: "Model",
            description: null,
            category: "model",
            current: "claude-sonnet-4-5",
            values: [
              { value: "claude-sonnet-4-5", name: "Claude Sonnet 4.5", description: "Balanced" },
              { value: "claude-opus-4", name: "Claude Opus 4", description: "Deep reasoning" },
            ],
            via: "model",
          },
        ],
        thoughtLevels: {},
        commands: [],
        source: { kind: "builtin" },
        driver: "claude",
      },
      {
        id: "codex",
        name: "Codex",
        command: "codex",
        program: "codex",
        args: [],
        defaultProgram: "codex",
        defaultArgs: [],
        loginHint: null,
        commandOverridden: false,
        commandEditable: true,
        commandReadOnlyReason: null,
        installed: false,
        canSignIn: true,
        canCheckCliUpdate: false,
        env: {},
        config: [],
        thoughtLevels: {},
        commands: [],
        source: { kind: "builtin" },
        driver: "codex",
      },
    ]),
  };
}

afterEach(() => {
  cleanup();
});

describe("ThoughtReverieView", () => {
  it("renders monitor KPIs, latest reflection, Q&A memory and Wiki diff cards", async () => {
    const backend = createBackend();
    render(<ThoughtReverieView backend={backend} />);

    expect(await screen.findByText(/Distilled gateway auth Q&A/i)).toBeTruthy();
    expect(screen.getByText(/How does Model Gateway authenticate local requests/i)).toBeTruthy();
    expect(screen.getByText("Model Gateway Routing")).toBeTruthy();
    expect(screen.getByText("qa_gateway_auth")).toBeTruthy();
  });

  it("triggers manual meditation and dry-run preview from Monitor tab", async () => {
    const backend = createBackend();
    render(<ThoughtReverieView backend={backend} />);

    const runBtn = await screen.findByRole("button", { name: "Meditate Now" });
    fireEvent.click(runBtn);
    await waitFor(() => expect(backend.runNow).toHaveBeenCalledWith(false));

    const previewBtn = screen.getByRole("button", { name: "Preview (Dry Run)" });
    fireEvent.click(previewBtn);
    await waitFor(() => expect(backend.runNow).toHaveBeenCalledWith(true));
  });

  it("allows editing configuration, testing connection, and saving", async () => {
    const backend = createBackend();
    render(<ThoughtReverieView backend={backend} />);

    const configTab = await screen.findByRole("tab", { name: "Configure" });
    fireEvent.click(configTab);

    const testBtn = await screen.findByRole("button", { name: "Test Connection" });
    fireEvent.click(testBtn);
    expect(await screen.findByText(/Connected to openai\/gpt-4o-mini in 210ms/i)).toBeTruthy();

    const guidance = screen.getByLabelText("Meditation Guidance (Optional)");
    fireEvent.change(guidance, { target: { value: "Prioritize Rust and DishUI conventions." } });

    const saveBtn = screen.getByRole("button", { name: "Save Configuration" });
    fireEvent.click(saveBtn);
    await waitFor(() =>
      expect(backend.saveConfig).toHaveBeenCalledWith(
        expect.objectContaining({ customInstructions: "Prioritize Rust and DishUI conventions." }),
        null,
      ),
    );
  });

  it("shows history entries and lets user clear history", async () => {
    const backend = createBackend();
    render(<ThoughtReverieView backend={backend} />);

    const historyTab = await screen.findByRole("tab", { name: /History/i });
    fireEvent.click(historyTab);

    const clearBtn = await screen.findByRole("button", { name: "Clear History" });
    fireEvent.click(clearBtn);
    await waitFor(() => expect(backend.clearHistory).toHaveBeenCalled());
  });

  it("queries and displays Agent-style execution trace, window/project provenance, and source contexts on click", async () => {
    const backend = createBackend();
    render(<ThoughtReverieView backend={backend} />);

    const inspectBtn = await screen.findByRole("button", { name: "Inspect Details" });
    fireEvent.click(inspectBtn);

    await waitFor(() => expect(backend.runDetail).toHaveBeenCalledWith("run-1"));
    const dialog = await screen.findByRole("dialog", { name: "Meditation Execution Details" });

    // Provenance card shows triggering window, participating project windows, and participating agents.
    expect(within(dialog).getAllByText(/Window: main/i).length).toBeGreaterThan(0);
    expect(within(dialog).getByText(/Window: project-2/i)).toBeTruthy();
    expect(within(dialog).getByText("/repo/ThoughtWorks")).toBeTruthy();
    expect(within(dialog).getByText("alpha-service")).toBeTruthy();
    expect(within(dialog).getByText("claude")).toBeTruthy();
    expect(within(dialog).getByText("codex")).toBeTruthy();

    // Execution trace steps render and expand on click.
    expect(within(dialog).getByText("Scanned 2 chats across 2 project(s)")).toBeTruthy();
    const stepToggles = within(dialog).getAllByRole("button", { name: "View step output" });
    fireEvent.click(stepToggles[0]!);
    expect(await within(dialog).findByText(/agent=claude · "Gateway Auth Audit"/i)).toBeTruthy();

    // Source Contexts tab shows per-window, per-project, per-agent conversation context excerpts.
    fireEvent.click(within(dialog).getByRole("tab", { name: /Source Contexts/i }));
    expect(await within(dialog).findByText("Gateway Auth Audit")).toBeTruthy();
    expect(within(dialog).getByText("Salvo Router Tuning")).toBeTruthy();
    expect(within(dialog).getByText(/How does Model Gateway authenticate local requests/i)).toBeTruthy();
    expect(within(dialog).getByText(/Compared Shared Memories \(1\)/i)).toBeTruthy();
    expect(within(dialog).getByText(/Compared LLM Wiki Pages \(1\)/i)).toBeTruthy();

    // Outputs & Raw I/O tab shows distilled Q&A, Wiki updates, and raw model I/O.
    fireEvent.click(within(dialog).getByRole("tab", { name: /Outputs & Raw I\/O/i }));
    expect(await within(dialog).findByText("Meditation Prompt Context")).toBeTruthy();
    expect(within(dialog).getByText("Raw Model Output")).toBeTruthy();
  });

  it("supports configuring Agent Proxy mode with an installed agent and optional model", async () => {
    const backend = createBackend(
      makeSnapshot({
        config: makeConfig({
          modelMode: "agentProxy",
          proxyAgentId: "claude",
          proxyAgentModel: "claude-sonnet-4-5",
        }),
      }),
    );
    (backend.testConnection as ReturnType<typeof vi.fn>).mockResolvedValueOnce({
      ok: true,
      modelUsed: "agent:claude/claude-sonnet-4-5",
      latencyMs: 640,
      reply: "OK via Claude Code.",
    });

    render(<ThoughtReverieView backend={backend} />);

    // Monitor hero pill displays the configured proxy agent & model.
    expect((await screen.findAllByText("Agent Proxy: Claude Code / claude-sonnet-4-5")).length).toBeGreaterThan(0);

    // Configure tab shows Proxy Agent & Agent Model selectors and hides Temperature/Max Output Tokens.
    fireEvent.click(screen.getByRole("tab", { name: "Configure" }));
    expect(await screen.findByLabelText("Proxy Agent")).toBeTruthy();
    expect(screen.getByLabelText("Agent Model (Optional)")).toBeTruthy();
    expect(screen.queryByLabelText("Temperature")).toBeNull();
    expect(screen.queryByLabelText("Max Output Tokens")).toBeNull();
    expect(screen.getByRole("button", { name: "Open Agent Setup" })).toBeTruthy();

    // Test Connection verifies the proxied agent path.
    fireEvent.click(screen.getByRole("button", { name: "Test Connection" }));
    expect(await screen.findByText(/Connected to agent:claude\/claude-sonnet-4-5 in 640ms/i)).toBeTruthy();
  });

  it("supports triggering L2/L3 distillation runs and editing independent L2/L3 layer configuration", async () => {
    const backend = createBackend();
    render(<ThoughtReverieView backend={backend} />);

    const runL2Btn = await screen.findByRole("button", { name: "Run L2" });
    fireEvent.click(runL2Btn);
    await waitFor(() => expect(backend.runNow).toHaveBeenCalledWith(false, "l2"));

    const runL3Btn = screen.getByRole("button", { name: "Run L3" });
    fireEvent.click(runL3Btn);
    await waitFor(() => expect(backend.runNow).toHaveBeenCalledWith(false, "l3"));

    // Switch to Configure tab -> L2 · Patterns subtab and edit independent L2 settings
    fireEvent.click(screen.getByRole("tab", { name: "Configure" }));
    fireEvent.click(await screen.findByRole("tab", { name: "L2 · Patterns" }));

    const l2Guidance = await screen.findByLabelText("Tier Distillation Guidance (Optional)");
    fireEvent.change(l2Guidance, { target: { value: "Verify uncertain claims before promoting to L2." } });

    fireEvent.click(screen.getByRole("button", { name: "Test Connection" }));
    await waitFor(() =>
      expect(backend.testConnection).toHaveBeenCalledWith(
        expect.objectContaining({
          l2Layer: expect.objectContaining({
            customInstructions: "Verify uncertain claims before promoting to L2.",
          }),
        }),
        null,
        "l2",
      ),
    );

    fireEvent.click(screen.getByRole("button", { name: "Save Configuration" }));
    await waitFor(() =>
      expect(backend.saveConfig).toHaveBeenCalledWith(
        expect.objectContaining({
          l2Layer: expect.objectContaining({
            customInstructions: "Verify uncertain claims before promoting to L2.",
          }),
        }),
        null,
      ),
    );
  });

  it("configures an independent network proxy and passes it to Test Connection and Save Configuration", async () => {
    const backend = createBackend();
    render(<ThoughtReverieView backend={backend} />);
    await screen.findByText("ThoughtReverie");

    fireEvent.click(screen.getByRole("tab", { name: "Configure" }));
    const proxyRegion = screen.getByRole("region", { name: "Network proxy" });
    const proxyTrigger = within(proxyRegion).getByRole("combobox", { name: "Proxy" });
    fireEvent.click(proxyTrigger);
    fireEvent.click(await screen.findByRole("option", { name: "Custom proxy" }));

    fireEvent.change(within(proxyRegion).getByLabelText("Proxy URL"), {
      target: { value: "socks5://127.0.0.1:1080" },
    });
    fireEvent.change(within(proxyRegion).getByLabelText("No proxy"), {
      target: { value: "localhost,127.0.0.1,.corp" },
    });

    fireEvent.click(screen.getByRole("button", { name: "Test Connection" }));
    await waitFor(() =>
      expect(backend.testConnection).toHaveBeenCalledWith(
        expect.objectContaining({
          proxy: {
            mode: "custom",
            url: "socks5://127.0.0.1:1080",
            noProxy: "localhost,127.0.0.1,.corp",
          },
        }),
        null,
      ),
    );

    fireEvent.click(screen.getByRole("button", { name: "Save Configuration" }));
    await waitFor(() =>
      expect(backend.saveConfig).toHaveBeenCalledWith(
        expect.objectContaining({
          proxy: {
            mode: "custom",
            url: "socks5://127.0.0.1:1080",
            noProxy: "localhost,127.0.0.1,.corp",
          },
        }),
        null,
      ),
    );
  });
});
