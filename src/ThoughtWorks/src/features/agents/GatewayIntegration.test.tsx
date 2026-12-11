import { afterEach, describe, expect, it, vi } from "vitest";
import { commands, IpcError } from "@/platform/ipc";
import { executeAction, getAction, registerAction } from "@/platform/actions";
import { useSettingsPages } from "@/workbench/contributions";
import { activate, activateSettingsPages } from "./index";
import { REGISTRY_PAGE } from "./model";
import { GATEWAY_PAGE, gatewayBackend } from "./gateway";

// Keep the real call() while replacing command functions; no transport or user
// credentials are accessed. IPC is already loaded by the shared test setup.
vi.mock("@/platform/ipc", async (importOriginal) => {
  const actual = await importOriginal<typeof import("@/platform/ipc")>();
  return {
    ...actual,
    commands: {
      ...actual.commands,
      gatewaySnapshot: vi.fn(),
      gatewaySave: vi.fn(),
      gatewayStart: vi.fn(),
      gatewayStop: vi.fn(),
      gatewayToken: vi.fn(),
      gatewayUsage: vi.fn(),
      gatewayProbe: vi.fn(),
      agentProviders: vi.fn(),
    },
  };
});

afterEach(() => vi.resetAllMocks());

describe("Model Gateway integration", () => {
  it("registers and disposes the coding-agent and gateway settings pages", () => {
    const dispose = activateSettingsPages();
    try {
      const pages = useSettingsPages.getState().pages;
      expect(pages.has(REGISTRY_PAGE)).toBe(true);
      expect(pages.has(GATEWAY_PAGE)).toBe(true);
    } finally {
      dispose();
    }
    expect(useSettingsPages.getState().pages.has(GATEWAY_PAGE)).toBe(false);
    expect(useSettingsPages.getState().pages.has(REGISTRY_PAGE)).toBe(false);
  });

  it("opens the new settings page through the Agents action", async () => {
    const run = vi.fn();
    const offSettings = registerAction({ id: "file.settings", title: "Settings", run });
    const dispose = activate();
    try {
      expect(await executeAction("agents.modelGateway")).toBe(true);
      expect(run).toHaveBeenCalledWith(expect.objectContaining({ arg: GATEWAY_PAGE }));
    } finally {
      dispose();
      offSettings();
    }
    expect(getAction("agents.modelGateway")).toBeUndefined();
  });

  it("preserves sparse generated configs at the backend boundary", async () => {
    const raw = { config: { revision: 9 }, status: { running: false, baseUrl: null, error: null } };
    vi.mocked(commands.gatewaySnapshot).mockResolvedValue({ status: "ok", data: raw });
    vi.mocked(commands.gatewaySave).mockResolvedValue({ status: "ok", data: raw });
    expect(await gatewayBackend.snapshot()).toBe(raw);
    expect(await gatewayBackend.save({}, [])).toBe(raw);
    expect(commands.gatewaySave).toHaveBeenCalledWith({}, []);
    expect(raw.config).toEqual({ revision: 9 });
  });

  it("unwraps every gateway command Result and preserves the exact save, usage and probe arguments", async () => {
    const mocked = vi.mocked(commands);
    const config = {
      revision: 8,
      providers: [],
      routes: [],
      agentBindings: [],
      settings: { port: 47821, timeoutSeconds: 120 },
    };
    const secrets = [{ providerId: "provider", apiKey: "test-only-key" }];
    const status = { running: false, baseUrl: null, error: null };
    const snapshot = { config, status };
    const usage = {
      summary: {
        requests: 0,
        attempts: 0,
        failures: 0,
        inputTokens: 0,
        outputTokens: 0,
        cacheReadTokens: 0,
        cacheWriteTokens: 0,
        estimatedCost: null,
        unpricedAttempts: 0,
      },
      records: [],
    };
    const probe = { models: ["model-a"], latencyMs: 21 };
    const query = { sinceMs: 10, untilMs: 20, providerId: "provider", agentId: "claude", limit: 100 };
    mocked.gatewaySnapshot!.mockResolvedValue({ status: "ok", data: snapshot });
    mocked.gatewaySave!.mockResolvedValue({ status: "ok", data: snapshot });
    mocked.gatewayStart!.mockResolvedValue({ status: "ok", data: status });
    mocked.gatewayStop!.mockResolvedValue({ status: "ok", data: status });
    mocked.gatewayToken!.mockResolvedValue({ status: "ok", data: "test-only-token" });
    mocked.gatewayUsage!.mockResolvedValue({ status: "ok", data: usage });
    mocked.gatewayProbe!.mockResolvedValue({ status: "ok", data: probe });
    mocked.agentProviders!.mockResolvedValue({ status: "ok", data: [] });
    expect(await gatewayBackend.snapshot()).toEqual(snapshot);
    expect(await gatewayBackend.save(config, secrets)).toEqual(snapshot);
    expect(mocked.gatewaySave).toHaveBeenCalledWith(config, secrets);
    expect(await gatewayBackend.start()).toEqual(status);
    expect(await gatewayBackend.stop()).toEqual(status);
    expect(await gatewayBackend.token()).toBe("test-only-token");
    expect(await gatewayBackend.usage(query)).toEqual(usage);
    expect(mocked.gatewayUsage).toHaveBeenCalledWith(query);
    expect(await gatewayBackend.probe("provider")).toEqual(probe);
    expect(mocked.gatewayProbe).toHaveBeenCalledWith("provider");
    expect(await gatewayBackend.agents()).toEqual([]);
    mocked.gatewaySave!.mockResolvedValue({
      status: "error",
      error: { kind: "outOfSync", message: "Revision changed", data: null },
    });
    await expect(gatewayBackend.save(config, [])).rejects.toBeInstanceOf(IpcError);
    await expect(gatewayBackend.save(config, [])).rejects.toMatchObject({
      kind: "outOfSync",
      message: "Revision changed",
    });
  });
});
