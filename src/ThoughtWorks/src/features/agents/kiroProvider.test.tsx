import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { act, cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import type {
  GatewayConfig,
  GatewaySnapshot,
  KiroProviderStatus,
  ProviderSecretUpdate,
} from "@/bindings";
import { usePlugins } from "@/features/plugins/store";
import { GatewayPage } from "./GatewayPage";
import { KIRO_BASE_URL, KIRO_PROVIDER_PLUGIN_ID, emptyModel, type GatewayBackend } from "./gateway";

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
  const kiroStatus = vi.fn<() => Promise<KiroProviderStatus>>();
  const kiroLogin = vi.fn<
    (method: string, identityProvider?: string | null, region?: string | null) => Promise<KiroProviderStatus>
  >();
  const kiroLogout = vi.fn<() => Promise<void>>().mockResolvedValue(undefined);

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
    kiroStatus,
    kiroLogin,
    kiroLogout,
  };

  return { backend, savedSecrets, kiroStatus, kiroLogin, kiroLogout, getSnapshot: () => current };
}

function enablePlugin() {
  usePlugins.setState({
    plugins: [
      {
        id: KIRO_PROVIDER_PLUGIN_ID,
        name: "Kiro Provider",
        version: "0.1.0",
        enabled: true,
        status: "static",
      } as never,
    ],
  });
}

describe("Kiro Provider official plugin", () => {
  const originalPlugins = usePlugins.getState().plugins;

  beforeEach(() => {
    usePlugins.setState({ plugins: [] });
  });

  afterEach(() => {
    cleanup();
    usePlugins.setState({ plugins: originalPlugins });
  });

  it("hides Kiro Provider controls when the official plugin is not enabled", async () => {
    const { backend } = makeBackend();
    render(<GatewayPage backend={backend} />);
    await waitFor(() => expect(screen.getByRole("button", { name: "Add provider" })).toBeVisible());
    expect(screen.queryByRole("button", { name: /Bind Kiro provider/i })).toBeNull();
  });

  it("binds an active Kiro CLI session, enforces single binding, and allows unbinding to sign in to another account", async () => {
    enablePlugin();

    const { backend, kiroStatus, kiroLogin, kiroLogout, getSnapshot } = makeBackend();
    kiroStatus
      .mockResolvedValueOnce({
        authenticated: true,
        account: "alice@example.com",
        accountType: "IAM Identity Center",
        startUrl: "https://d-123456.awsapps.com/start",
        region: "us-east-1",
        suggestedName: "Kiro (alice@example.com · IAM Identity Center)",
        baseUrl: KIRO_BASE_URL,
        models: ["auto", "claude-sonnet-4.6"],
      })
      .mockResolvedValueOnce({
        authenticated: false,
        account: null,
        accountType: null,
        startUrl: null,
        region: null,
        suggestedName: "Kiro",
        baseUrl: KIRO_BASE_URL,
        models: [],
      });

    kiroLogin.mockResolvedValueOnce({
      authenticated: true,
      account: "bob@example.com",
      accountType: "Builder ID",
      startUrl: null,
      region: null,
      suggestedName: "Kiro (bob@example.com · Builder ID)",
      baseUrl: KIRO_BASE_URL,
      models: ["auto", "claude-opus-4.6"],
    });

    render(<GatewayPage backend={backend} />);
    await waitFor(() => expect(screen.getByRole("button", { name: /Bind Kiro provider/i })).toBeVisible());

    fireEvent.click(screen.getByRole("button", { name: /Bind Kiro provider/i }));
    await waitFor(() => expect(screen.getByTestId("kiro-session-active")).toBeVisible());
    expect(screen.getByText("alice@example.com")).toBeVisible();

    // Bind Account 1
    await act(async () => {
      fireEvent.click(screen.getByRole("button", { name: "Bind Kiro Provider" }));
    });
    await waitFor(() => expect(screen.getByTestId("kiro-provider-bound")).toBeVisible());
    expect(screen.getAllByText("Kiro (alice@example.com · IAM Identity Center)").length).toBeGreaterThan(0);
    expect(screen.queryByRole("button", { name: "Bind Kiro Provider" })).toBeNull();
    expect(getSnapshot().config.providers).toHaveLength(1);

    // Unbind & sign out first
    await act(async () => {
      fireEvent.click(screen.getByRole("button", { name: "Unbind & Sign Out" }));
    });
    await waitFor(() => expect(screen.getByTestId("kiro-login-form")).toBeVisible());
    expect(kiroLogout).toHaveBeenCalledTimes(1);
    expect(getSnapshot().config.providers).toHaveLength(0);

    // Sign in & bind Account 2
    await act(async () => {
      fireEvent.click(screen.getByRole("button", { name: "Sign in & Bind Kiro" }));
    });
    await waitFor(() => expect(screen.getByTestId("kiro-provider-bound")).toBeVisible());
    expect(kiroLogin).toHaveBeenCalledWith("free", null, null);

    const providers = getSnapshot().config.providers ?? [];
    expect(providers).toHaveLength(1);
    expect(providers[0]!.name).toBe("Kiro (bob@example.com · Builder ID)");
    expect(providers[0]!.baseUrl).toBe(KIRO_BASE_URL);
    expect(providers[0]!.hasApiKey).toBe(false);
  });

  it("blocks unbinding the Kiro provider when a route still targets it", async () => {
    enablePlugin();
    const { backend } = makeBackend({
      providers: [
        {
          id: "kiro-1",
          name: "Kiro (alice@example.com)",
          protocol: "openAi",
          baseUrl: KIRO_BASE_URL,
          enabled: true,
          models: [emptyModel("auto")],
          hasApiKey: false,
        },
      ],
      routes: [
        {
          id: "r1",
          name: "Kiro Route",
          enabled: true,
          strategy: "priority",
          targets: [{ providerId: "kiro-1", model: "auto", weight: 1 }],
        },
      ],
    });

    render(<GatewayPage backend={backend} />);
    await waitFor(() => expect(screen.getByRole("button", { name: /Kiro provider/i })).toBeVisible());
    fireEvent.click(screen.getByRole("button", { name: /Kiro provider/i }));
    await waitFor(() => expect(screen.getByTestId("kiro-provider-bound")).toBeVisible());

    expect(screen.getByRole("button", { name: "Unbind Kiro Provider" })).toBeDisabled();
    expect(screen.getByRole("button", { name: "Unbind & Sign Out" })).toBeDisabled();
    expect(screen.getByText(/Route “Kiro Route” still targets it/i)).toBeVisible();
  });
});
