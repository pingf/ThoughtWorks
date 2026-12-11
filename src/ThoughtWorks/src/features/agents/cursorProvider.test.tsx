import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { act, cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import type {
  CursorLoginPoll,
  CursorLoginStart,
  GatewayConfig,
  GatewaySnapshot,
  ProviderSecretUpdate,
} from "@/bindings";
import { usePlugins } from "@/features/plugins/store";
import { GatewayPage } from "./GatewayPage";
import { CURSOR_PROVIDER_PLUGIN_ID, emptyModel, type GatewayBackend } from "./gateway";

function makeBackend(initial?: Partial<GatewayConfig>) {
  let current: GatewaySnapshot = {
    config: {
      revision: 1,
      providers: [],
      routes: [],
      agentBindings: [],
      settings: { port: 47821, timeoutSeconds: 120 },
      embedding: null,
      ...initial,
    },
    status: { running: false, baseUrl: null, error: null },
  };
  const savedSecrets: ProviderSecretUpdate[][] = [];
  const startLogin = vi.fn<(openBrowser: boolean) => Promise<CursorLoginStart>>();
  const pollLogin = vi.fn<(sessionId: string) => Promise<CursorLoginPoll>>();
  const cancelLogin = vi.fn<(sessionId: string) => Promise<void>>().mockResolvedValue(undefined);

  const backend: GatewayBackend = {
    snapshot: vi.fn(async () => current),
    save: vi.fn(async (config: GatewayConfig, secrets: ProviderSecretUpdate[]) => {
      savedSecrets.push(secrets);
      current = {
        ...current,
        config: {
          ...config,
          revision: (config.revision ?? 0) + 1,
        },
      };
      return current;
    }),
    start: vi.fn(async () => current.status),
    stop: vi.fn(async () => current.status),
    token: vi.fn(async () => "tok"),
    usage: vi.fn(async () => ({
      summary: {
        requests: 0,
        attempts: 0,
        failures: 0,
        inputTokens: 0,
        outputTokens: 0,
        cacheReadTokens: 0,
        cacheWriteTokens: 0,
        estimatedCost: 0,
        unpricedAttempts: 0,
      },
      records: [],
    })),
    probe: vi.fn(async () => ({ models: ["auto"], latencyMs: 12 })),
    agents: vi.fn(async () => []),
    cursorLoginStart: startLogin,
    cursorLoginPoll: pollLogin,
    cursorLoginCancel: cancelLogin,
  };

  return { backend, savedSecrets, startLogin, pollLogin, cancelLogin, getSnapshot: () => current };
}

function enablePlugin() {
  usePlugins.setState({
    plugins: [
      {
        id: CURSOR_PROVIDER_PLUGIN_ID,
        name: "Cursor Provider",
        version: "0.1.0",
        enabled: true,
        status: "static",
      } as never,
    ],
  });
}

describe("Cursor Provider official plugin", () => {
  const originalPlugins = usePlugins.getState().plugins;

  beforeEach(() => {
    usePlugins.setState({ plugins: [] });
  });

  afterEach(() => {
    cleanup();
    usePlugins.setState({ plugins: originalPlugins });
  });

  it("hides Cursor Provider controls when the official plugin is not enabled", async () => {
    const { backend } = makeBackend();
    render(<GatewayPage backend={backend} />);
    await waitFor(() => expect(screen.getByRole("button", { name: "Add provider" })).toBeVisible());
    expect(screen.queryByRole("button", { name: /Bind Cursor provider/i })).toBeNull();
  });

  it("binds only one Cursor provider at a time and requires unbinding before binding another account", async () => {
    enablePlugin();

    const { backend, savedSecrets, startLogin, pollLogin, getSnapshot } = makeBackend();
    startLogin
      .mockResolvedValueOnce({ sessionId: "sess-1", loginUrl: "https://cursor.com/loginDeepControl?uuid=sess-1" })
      .mockResolvedValueOnce({ sessionId: "sess-2", loginUrl: "https://cursor.com/loginDeepControl?uuid=sess-2" });

    pollLogin
      .mockResolvedValueOnce({
        status: "completed",
        accessToken: "eyJhbGciOiJIUzI1NiJ9.eyJlbWFpbCI6ImFsaWNlQGV4YW1wbGUuY29tIn0.sig1",
        account: "alice@example.com",
        tier: "Pro",
        authId: "auth0|1",
        suggestedName: "Cursor (alice@example.com · Pro)",
        baseUrl: "https://api2.cursor.sh",
        models: ["auto", "claude-4-sonnet"],
      })
      .mockResolvedValueOnce({
        status: "completed",
        accessToken: "eyJhbGciOiJIUzI1NiJ9.eyJlbWFpbCI6ImJvYkBleGFtcGxlLmNvbSJ9.sig2",
        account: "bob@example.com",
        tier: "Ultra",
        authId: "auth0|2",
        suggestedName: "Cursor (bob@example.com · Ultra)",
        baseUrl: "https://api2.cursor.sh",
        models: ["auto", "gpt-5"],
      });

    render(<GatewayPage backend={backend} />);
    await waitFor(() => expect(screen.getByRole("button", { name: /Bind Cursor provider/i })).toBeVisible());

    fireEvent.click(screen.getByRole("button", { name: /Bind Cursor provider/i }));
    await waitFor(() => expect(screen.getByTestId("cursor-provider-dialog")).toBeVisible());

    // Bind Account 1
    await act(async () => {
      fireEvent.click(screen.getByRole("button", { name: "Sign in with Browser" }));
    });
    await waitFor(() => expect(screen.getByTestId("cursor-provider-bound")).toBeVisible(), { timeout: 3000 });
    expect(screen.getAllByText("Cursor (alice@example.com · Pro)").length).toBeGreaterThan(0);
    // Cannot sign in to a second account while already bound
    expect(screen.queryByRole("button", { name: "Sign in with Browser" })).toBeNull();
    expect(getSnapshot().config.providers).toHaveLength(1);

    // Unbind Account 1 first
    await act(async () => {
      fireEvent.click(screen.getByRole("button", { name: "Unbind Cursor Provider" }));
    });
    await waitFor(() => expect(screen.getByRole("button", { name: "Sign in with Browser" })).toBeVisible());
    expect(getSnapshot().config.providers).toHaveLength(0);

    // Now bind Account 2
    await act(async () => {
      fireEvent.click(screen.getByRole("button", { name: "Sign in with Browser" }));
    });
    await waitFor(() => expect(screen.getByTestId("cursor-provider-bound")).toBeVisible(), { timeout: 3000 });
    expect(screen.getAllByText("Cursor (bob@example.com · Ultra)").length).toBeGreaterThan(0);

    const providers = getSnapshot().config.providers ?? [];
    expect(providers).toHaveLength(1);
    expect(providers[0]!.name).toBe("Cursor (bob@example.com · Ultra)");
    expect(savedSecrets[savedSecrets.length - 1]![0]).toEqual({
      providerId: providers[0]!.id,
      apiKey: "eyJhbGciOiJIUzI1NiJ9.eyJlbWFpbCI6ImJvYkBleGFtcGxlLmNvbSJ9.sig2",
    });
  });

  it("blocks unbinding the Cursor provider when a route still targets it", async () => {
    enablePlugin();
    const { backend } = makeBackend({
      providers: [
        {
          id: "cursor-1",
          name: "Cursor (alice@example.com)",
          protocol: "openAi",
          baseUrl: "https://api2.cursor.sh",
          enabled: true,
          models: [emptyModel("auto")],
          hasApiKey: true,
        },
      ],
      routes: [
        {
          id: "r1",
          name: "Cursor Route",
          enabled: true,
          strategy: "priority",
          targets: [{ providerId: "cursor-1", model: "auto", weight: 1 }],
        },
      ],
    });

    render(<GatewayPage backend={backend} />);
    await waitFor(() => expect(screen.getByRole("button", { name: /Cursor provider/i })).toBeVisible());
    fireEvent.click(screen.getByRole("button", { name: /Cursor provider/i }));
    await waitFor(() => expect(screen.getByTestId("cursor-provider-bound")).toBeVisible());

    expect(screen.getByRole("button", { name: "Unbind Cursor Provider" })).toBeDisabled();
    expect(screen.getByText(/Route “Cursor Route” still targets it/i)).toBeVisible();
  });
});
