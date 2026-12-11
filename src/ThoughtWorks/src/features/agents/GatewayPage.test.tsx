import { act, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, describe, expect, it, vi } from "vitest";
import type {
  GatewayConfig,
  GatewaySnapshot,
  GatewayStatus,
  GatewayUsageRecord,
  GatewayUsageReport,
  ProviderSecretUpdate,
  UsageQuery,
} from "@/bindings";
import { IpcError } from "@/platform/ipc";
import { setLocale } from "@/platform/i18n";
import { GatewayPage } from "./GatewayPage";
import { emptyModel, type GatewayBackend } from "./gateway";

function snapshot(): GatewaySnapshot & { config: Required<GatewayConfig> } {
  return {
    config: {
      revision: 7,
      providers: [
        {
          id: "north",
          name: "North AI",
          protocol: "openAi",
          baseUrl: "https://north.example/v1",
          enabled: true,
          hasApiKey: true,
          models: [{ ...emptyModel("model-a"), inputPrice: 0, outputPrice: 2.5 }, emptyModel("model-b")],
        },
      ],
      routes: [
        {
          id: "main",
          name: "Main route",
          enabled: true,
          strategy: "priority",
          targets: [{ providerId: "north", model: "model-a", weight: 1 }],
        },
      ],
      agentBindings: [{ agentId: "codex", routeId: "main" }],
      settings: { port: 47821, timeoutSeconds: 120 },
      embedding: null,
    },
    status: { running: false, baseUrl: null, error: null },
  };
}

function usageRecord(id: string, overrides: Partial<GatewayUsageRecord> = {}): GatewayUsageRecord {
  return {
    id,
    requestId: `request-${id}`,
    timeMs: 1793743200000,
    agentId: "claude",
    routeId: "main",
    providerId: "north",
    requestedModel: "main",
    model: "model-a",
    status: 200,
    success: true,
    finalAttempt: true,
    latencyMs: 30,
    inputTokens: 100,
    outputTokens: 20,
    cacheReadTokens: 0,
    cacheWriteTokens: 0,
    estimatedCost: 0,
    error: null,
    ...overrides,
  };
}

function report(): GatewayUsageReport {
  return {
    summary: {
      requests: 2,
      attempts: 2,
      failures: 1,
      inputTokens: 200,
      outputTokens: 20,
      cacheReadTokens: 0,
      cacheWriteTokens: 0,
      estimatedCost: 0,
      unpricedAttempts: 1,
    },
    records: [
      usageRecord("free"),
      usageRecord("unknown", {
        model: "model-b",
        status: 502,
        success: false,
        estimatedCost: null,
        error: "Upstream unavailable",
      }),
    ],
  };
}

class FakeGateway implements GatewayBackend {
  value = snapshot();
  report = report();
  snapshot = vi.fn(async (): Promise<GatewaySnapshot> => structuredClone(this.value));
  save = vi.fn(async (config: Required<GatewayConfig>, secrets: ProviderSecretUpdate[]): Promise<GatewaySnapshot> => {
    this.value = {
      ...this.value,
      config: {
        ...structuredClone(config),
        revision: config.revision + 1,
        providers: config.providers.map((p) => {
          const secret = secrets.find((s) => s.providerId === p.id);
          return { ...p, hasApiKey: secret ? secret.apiKey.length > 0 : p.hasApiKey };
        }),
      },
    };
    return structuredClone(this.value);
  });
  start = vi.fn(async (): Promise<GatewayStatus> => ({
    running: true,
    baseUrl: "http://127.0.0.1:47821",
    error: null,
  }));
  stop = vi.fn(async (): Promise<GatewayStatus> => ({ running: false, baseUrl: null, error: null }));
  token = vi.fn(async () => "test-only-gateway-token");
  usage = vi.fn(async (_query: UsageQuery) => structuredClone(this.report));
  probe = vi.fn(async (_id: string) => ({ models: ["model-a", "model-new", "model-new"], latencyMs: 42 }));
  agents = vi.fn(async () => [
    { id: "claude", name: "Claude Code" },
    { id: "codex", name: "Codex" },
    { id: "gemini", name: "Gemini CLI" },
    { id: "custom", name: "Custom Agent" },
  ]);
}

function deferred<T>() {
  let resolve!: (value: T) => void;
  let reject!: (reason: unknown) => void;
  const promise = new Promise<T>((yes, no) => {
    resolve = yes;
    reject = no;
  });
  return { promise, resolve, reject };
}
const change = (label: string, value: string) => fireEvent.change(screen.getByLabelText(label), { target: { value } });
const button = (name: string) => screen.getByRole("button", { name });
const region = (name: string) => within(screen.getByRole("region", { name }));
async function open(backend = new FakeGateway()) {
  render(<GatewayPage backend={backend} />);
  await screen.findByRole("region", { name: "North AI" });
  return backend;
}
async function tab(name: string) {
  fireEvent.click(screen.getByRole("tab", { name }));
}
async function select(label: string, option: string | RegExp) {
  fireEvent.click(screen.getByRole("combobox", { name: label }));
  fireEvent.click(await screen.findByRole("option", { name: option }));
}
async function editProvider() {
  fireEvent.click(region("North AI").getByRole("button", { name: "Edit" }));
  await screen.findByRole("dialog", { name: "Edit North AI" });
}
async function saved() {
  await waitFor(() => expect(screen.queryByRole("dialog")).not.toBeInTheDocument());
}

describe("Gateway translated templates and verbatim user content", () => {
  afterEach(async () => {
    await act(() => setLocale("en"));
  });

  it("updates an open provider editor on locale changes without translating names or secrets", async () => {
    const backend = new FakeGateway();
    backend.value.config.providers[0]!.name = "Save";
    backend.value.config.providers[0]!.models[0]!.name = "Output";
    render(<GatewayPage backend={backend} />);
    const provider = await screen.findByRole("region", { name: "Save" });
    fireEvent.click(within(provider).getByRole("button", { name: "Edit" }));
    expect(screen.getByRole("dialog", { name: "Edit Save" })).toBeInTheDocument();
    const name = screen.getByLabelText("Provider name");
    const modelName = screen.getByLabelText("Model 1 name");
    const key = screen.getByLabelText("API key");
    fireEvent.change(key, { target: { value: "Save" } });
    await act(() => setLocale("zh"));
    expect(screen.getByRole("dialog", { name: "编辑 Save" })).toBeInTheDocument();
    expect(screen.getByLabelText("提供商名称")).toBe(name);
    expect(name).toHaveValue("Save");
    expect(modelName).toHaveValue("Output");
    expect(key).toHaveValue("Save");
    await act(() => setLocale("en"));
    expect(screen.getByRole("dialog", { name: "Edit Save" })).toBeInTheDocument();
    fireEvent.click(button("Save provider"));
    await saved();
    expect(backend.save).toHaveBeenCalledWith(
      expect.objectContaining({ providers: expect.arrayContaining([expect.objectContaining({ name: "Save" })]) }),
      [{ providerId: "north", apiKey: "Save" }],
    );
    expect(backend.value.config.providers[0]!.models[0]!.name).toBe("Output");
  });

  it("translates route edit and missing-value labels while leaving provider and model IDs verbatim", async () => {
    const backend = new FakeGateway();
    backend.value.config.routes[0]!.name = "Save";
    backend.value.config.routes[0]!.targets = [{ providerId: "Save", model: "Input", weight: 1 }];
    await open(backend);
    await tab("Routes");
    fireEvent.click(region("Save").getByRole("button", { name: "Edit" }));
    const provider = screen.getByRole("combobox", { name: "Target 1 provider" });
    const model = screen.getByRole("combobox", { name: "Target 1 model" });
    expect(provider).toHaveTextContent("Save (missing)");
    expect(model).toHaveTextContent("Input (missing)");
    await act(() => setLocale("zh"));
    expect(screen.getByRole("dialog", { name: "编辑 Save" })).toBeInTheDocument();
    expect(provider).toHaveTextContent("Save（缺失）");
    expect(model).toHaveTextContent("Input（缺失）");
    expect(screen.getByDisplayValue("Save")).toHaveValue("Save");
    await act(() => setLocale("en"));
    expect(provider).toHaveTextContent("Save (missing)");
    expect(model).toHaveTextContent("Input (missing)");
    expect(backend.save).not.toHaveBeenCalled();
  });

  it("renders translated internal Gateway controls without exposing token or port fields", async () => {
    const backend = await open();
    await act(() => setLocale("zh"));
    await tab("网关");
    expect(backend.token).not.toHaveBeenCalled();
    expect(screen.getByText("内置网关")).toBeInTheDocument();
    expect(screen.queryByRole("button", { name: "显示令牌" })).not.toBeInTheDocument();
    expect(screen.queryByText(/47821/)).not.toBeInTheDocument();
    expect(button("启动网关")).toBeInTheDocument();
    await act(() => setLocale("en"));
    expect(screen.getByText("Internal gateway")).toBeInTheDocument();
    expect(button("Start gateway")).toBeInTheDocument();
  });
});

describe("Model Gateway providers and safe saves", () => {
  it("recovers from initial failure and keeps stale content visible during a failed background refresh", async () => {
    const backend = new FakeGateway();
    const initial = deferred<GatewaySnapshot>();
    backend.snapshot.mockImplementationOnce(() => initial.promise);
    render(<GatewayPage backend={backend} />);
    expect(screen.getByRole("status", { name: "Loading Model Gateway…" })).toBeInTheDocument();
    await act(async () => initial.reject(new Error("Offline")));
    expect(screen.getByRole("alert")).toHaveTextContent("Could not load Model Gateway: Offline");
    fireEvent.click(button("Retry"));
    await screen.findByRole("region", { name: "North AI" });
    const refresh = deferred<GatewaySnapshot>();
    backend.snapshot.mockImplementationOnce(() => refresh.promise);
    fireEvent.click(button("Refresh gateway"));
    expect(screen.getByText("Refreshing configuration; showing the previous snapshot.")).toBeInTheDocument();
    expect(screen.getByRole("region", { name: "North AI" })).toBeInTheDocument();
    await act(async () => refresh.reject(new Error("Still offline")));
    expect(screen.getByRole("alert")).toHaveTextContent("showing stale configuration");
    expect(screen.getByRole("region", { name: "North AI" })).toBeInTheDocument();
    fireEvent.click(button("Retry"));
    await waitFor(() => expect(screen.queryByRole("alert")).not.toBeInTheDocument());
  });

  it("keeps a blank secret, explicitly clears it, and sends a replacement separately from config", async () => {
    const backend = await open();
    await editProvider();
    expect(screen.getByLabelText("API key")).toHaveValue("");
    change("Model 1 input price", "0");
    change("Model 1 output price", "3.25");
    change("Model 1 cache read price", "0.5");
    change("Model 1 cache write price", "");
    fireEvent.click(button("Save provider"));
    await saved();
    expect(backend.save.mock.calls[0]?.[1]).toEqual([]);
    expect(backend.save.mock.calls[0]?.[0].providers[0]?.models[0]).toMatchObject({
      inputPrice: 0,
      outputPrice: 3.25,
      cacheReadPrice: 0.5,
      cacheWritePrice: null,
    });
    expect(backend.save.mock.calls[0]?.[0].revision).toBe(7);
    await editProvider();
    fireEvent.click(screen.getByRole("checkbox", { name: "Clear saved key on save" }));
    expect(screen.getByLabelText("API key")).toBeDisabled();
    fireEvent.click(button("Save provider"));
    await saved();
    expect(backend.save.mock.calls[1]?.[1]).toEqual([{ providerId: "north", apiKey: "" }]);
    await editProvider();
    change("API key", "test-only-replacement");
    fireEvent.click(button("Save provider"));
    await saved();
    expect(backend.save.mock.calls[2]?.[1]).toEqual([{ providerId: "north", apiKey: "test-only-replacement" }]);
    expect(JSON.stringify(backend.save.mock.calls[2]?.[0])).not.toContain("test-only-replacement");
    expect(backend.token).not.toHaveBeenCalled();
  });

  it.each(["Anthropic", "Gemini"])(
    "creates a %s provider and validates model IDs and prices before saving",
    async (protocol) => {
      const backend = await open();
      fireEvent.click(button("Add provider"));
      change("Provider name", "New provider");
      change("Base URL", "https://new.example/v1");
      await select("Protocol", protocol);
      fireEvent.click(button("Add model"));
      fireEvent.click(button("Save provider"));
      expect(screen.getByRole("alert")).toHaveTextContent("Every model needs an ID");
      change("Model 1 ID", "new-model");
      change("Model 1 input price", "-1");
      fireEvent.click(button("Save provider"));
      expect(screen.getByRole("alert")).toHaveTextContent("Prices must be non-negative");
      expect(backend.save).not.toHaveBeenCalled();
      change("Model 1 input price", "0");
      fireEvent.click(screen.getByRole("checkbox", { name: "Provider enabled" }));
      fireEvent.click(button("Save provider"));
      await saved();
      expect(backend.value.config.providers[1]).toMatchObject({
        name: "New provider",
        protocol: protocol.toLowerCase(),
        enabled: false,
        models: [{ id: "new-model", name: "new-model", inputPrice: 0, outputPrice: null }],
      });
    },
  );

  it("keeps draft and password on failure, disables duplicate submissions, and ignores an older snapshot after save", async () => {
    const backend = await open();
    const oldSnapshot = structuredClone(backend.value);
    const refresh = deferred<GatewaySnapshot>();
    backend.snapshot.mockImplementationOnce(() => refresh.promise);
    fireEvent.click(button("Refresh gateway"));
    await editProvider();
    change("Provider name", "North revised");
    change("API key", "test-only-draft");
    const saving = deferred<GatewaySnapshot>();
    backend.save.mockImplementationOnce(() => saving.promise);
    fireEvent.click(button("Save provider"));
    expect(button("Saving…")).toBeDisabled();
    expect(button("Cancel")).toBeDisabled();
    expect(screen.getByLabelText("Provider name")).toBeDisabled();
    fireEvent.click(button("Saving…"));
    expect(backend.save).toHaveBeenCalledTimes(1);
    await act(async () => saving.reject(new Error("Disk full")));
    expect(screen.getByRole("alert")).toHaveTextContent("Disk full");
    expect(screen.getByLabelText("Provider name")).toHaveValue("North revised");
    expect(screen.getByLabelText("API key")).toHaveValue("test-only-draft");
    fireEvent.click(button("Save provider"));
    await saved();
    await act(async () => refresh.resolve(oldSnapshot));
    expect(screen.getByRole("region", { name: "North revised" })).toBeInTheDocument();
    expect(screen.queryByRole("region", { name: "North AI" })).not.toBeInTheDocument();
  });

  it("preserves a conflicting edit until an explicit reload, and retains it if reload fails", async () => {
    const backend = await open();
    backend.save.mockRejectedValueOnce(new IpcError({ kind: "outOfSync", message: "Revision changed", data: null }));
    await editProvider();
    change("Provider name", "Local draft");
    fireEvent.click(button("Save provider"));
    await screen.findByText("Configuration changed in another window.");
    expect(screen.getByLabelText("Provider name")).toHaveValue("Local draft");
    expect(button("Save provider")).toBeDisabled();
    fireEvent.click(button("Reload latest…"));
    expect(button("Keep editing")).toHaveFocus();
    fireEvent.click(button("Keep editing"));
    expect(screen.getByLabelText("Provider name")).toHaveValue("Local draft");
    backend.snapshot.mockRejectedValueOnce(new Error("Reload unavailable"));
    fireEvent.click(button("Reload latest…"));
    fireEvent.click(button("Discard edits and reload"));
    await screen.findByText(/Could not reload. Your edits are still kept/);
    expect(screen.getByLabelText("Provider name")).toHaveValue("Local draft");
    backend.value.config.revision = 10;
    backend.value.config.providers[0]!.name = "Remote edit";
    fireEvent.click(button("Discard edits and reload"));
    await saved();
    expect(screen.getByRole("region", { name: "Remote edit" })).toBeInTheDocument();
    expect(backend.save).toHaveBeenCalledTimes(1);
  });

  it("confirms a named deletion, keeps the dialog on failure, and waits for backend success", async () => {
    const backend = new FakeGateway();
    backend.value.config.routes = [];
    backend.value.config.agentBindings = [];
    await open(backend);
    const saving = deferred<GatewaySnapshot>();
    backend.save.mockImplementationOnce(() => saving.promise);
    fireEvent.click(region("North AI").getByRole("button", { name: "Delete…" }));
    expect(screen.getByRole("dialog", { name: "Delete North AI" })).toHaveTextContent(
      "Its saved key and model catalog will be removed",
    );
    expect(button("Cancel")).toHaveFocus();
    fireEvent.click(button("Delete"));
    expect(button("Deleting…")).toBeDisabled();
    expect(button("Cancel")).toBeDisabled();
    fireEvent.keyDown(document.body, { key: "Escape" });
    expect(screen.getByRole("dialog", { name: "Delete North AI" })).toBeInTheDocument();
    await act(async () => saving.reject(new Error("Cannot write config")));
    expect(screen.getByRole("dialog")).toHaveTextContent("Cannot write config");
    expect(screen.getByText("https://north.example/v1")).toBeInTheDocument();
    fireEvent.click(button("Delete"));
    await saved();
    expect(screen.queryByRole("region", { name: "North AI" })).not.toBeInTheDocument();
    expect(backend.value.config.providers).toEqual([]);
  });

  it("keeps Delete disabled with the blocking routes named while a route uses the provider", async () => {
    const backend = await open();
    fireEvent.click(region("North AI").getByRole("button", { name: "Delete…" }));
    const dialog = screen.getByRole("dialog", { name: "Delete North AI" });
    expect(dialog).toHaveTextContent("North AI can’t be deleted yet. Route “Main route” still targets it.");
    expect(button("Delete")).toBeDisabled();
    expect(button("Cancel")).toHaveFocus();
    fireEvent.click(button("Delete"));
    expect(backend.save).not.toHaveBeenCalled();
    fireEvent.click(button("Cancel"));
    await saved();
  });

  it("blocks removing a model referenced by a route and names the model in confirmation", async () => {
    const backend = await open();
    await editProvider();
    fireEvent.click(button("Remove model model-a"));
    expect(screen.getByRole("dialog", { name: "Delete model-a" })).toBeInTheDocument();
    fireEvent.click(button("Delete"));
    await waitFor(() => expect(screen.queryByRole("dialog", { name: "Delete model-a" })).not.toBeInTheDocument());
    fireEvent.click(button("Save provider"));
    expect(screen.getByText(/still used by a route/)).toBeInTheDocument();
    expect(screen.getByText(/Unbind Codex/)).toBeInTheDocument();
    expect(backend.save).not.toHaveBeenCalled();
  });

  it("requires unbinding before disabling the last compatible provider or changing its protocol", async () => {
    const backend = await open();
    await editProvider();
    fireEvent.click(screen.getByRole("checkbox", { name: "Provider enabled" }));
    expect(screen.getByRole("alert")).toHaveTextContent("Unbind Codex from “Main route” in Agent bindings first");
    fireEvent.click(button("Save provider"));
    expect(backend.save).not.toHaveBeenCalled();
    expect(backend.value.config.providers[0]?.enabled).toBe(true);
    expect(screen.getByRole("checkbox", { name: "Provider enabled" })).not.toBeChecked();
    fireEvent.click(screen.getByRole("checkbox", { name: "Provider enabled" }));
    await select("Protocol", "Anthropic");
    expect(screen.getByRole("alert")).toHaveTextContent("at least one enabled OpenAI target");
    fireEvent.click(button("Save provider"));
    expect(backend.save).not.toHaveBeenCalled();
    await select("Protocol", "OpenAI");
    expect(screen.queryByRole("alert")).not.toBeInTheDocument();
    fireEvent.click(button("Cancel"));
    await tab("Agent bindings");
    fireEvent.click(region("Codex").getByRole("button", { name: "Choose route" }));
    await select("Codex route", "Original connection");
    fireEvent.click(button("Save binding"));
    await saved();
    await tab("Providers");
    await editProvider();
    fireEvent.click(screen.getByRole("checkbox", { name: "Provider enabled" }));
    fireEvent.click(button("Save provider"));
    await saved();
    expect(backend.value.config.providers[0]?.enabled).toBe(false);
    expect(backend.value.config.agentBindings).toEqual([]);
  });

  it.each([false, true])(
    "allows disabling a provider only when an enabled compatible fallback exists: %s",
    async (enabled) => {
      const backend = new FakeGateway();
      backend.value.config.providers.push({
        ...backend.value.config.providers[0]!,
        id: "backup",
        name: "Backup AI",
        enabled,
      });
      backend.value.config.routes[0]!.targets.push({ providerId: "backup", model: "model-a", weight: 1 });
      await open(backend);
      await editProvider();
      fireEvent.click(screen.getByRole("checkbox", { name: "Provider enabled" }));
      fireEvent.click(button("Save provider"));
      if (enabled) {
        await saved();
        expect(backend.value.config.providers[0]?.enabled).toBe(false);
        expect(backend.value.config.agentBindings).toEqual([{ agentId: "codex", routeId: "main" }]);
      } else {
        expect(screen.getByRole("alert")).toHaveTextContent("Unbind Codex");
        expect(backend.save).not.toHaveBeenCalled();
      }
    },
  );

  it("probes only on request, retries errors, and reviews discovery without overwriting model prices", async () => {
    const backend = await open();
    expect(backend.probe).not.toHaveBeenCalled();
    backend.probe.mockRejectedValueOnce(new Error("Unauthorized"));
    fireEvent.click(button("Probe / discover"));
    await screen.findByText(/Probe failed.*Unauthorized/);
    fireEvent.click(button("Retry"));
    await screen.findByText("Connected");
    expect(backend.probe).toHaveBeenLastCalledWith("north");
    fireEvent.click(button("Review 1 discovered models"));
    expect(screen.getByLabelText("Model 1 output price")).toHaveValue(2.5);
    expect(screen.getByLabelText("Model 3 ID")).toHaveValue("model-new");
    expect(backend.save).not.toHaveBeenCalled();
    fireEvent.click(button("Save provider"));
    await saved();
    expect(screen.queryByText("Connected")).not.toBeInTheDocument();
    expect(backend.value.config.providers[0]?.models).toHaveLength(3);
    expect(backend.save.mock.calls[0]?.[1]).toEqual([]);
  });
});

describe("routes and agent bindings", () => {
  it("edits weighted targets and their order through keyboard-operable controls", async () => {
    const user = userEvent.setup();
    const backend = await open();
    await tab("Routes");
    fireEvent.click(region("Main route").getByRole("button", { name: "Edit" }));
    await select("Strategy", "Weighted");
    fireEvent.click(button("Add target"));
    await select("Target 2 model", "model-a");
    fireEvent.click(button("Save route"));
    expect(screen.getByRole("alert")).toHaveTextContent("Each provider / model target must be unique");
    await select("Target 2 model", "model-b");
    change("Target 2 weight", "1000001");
    fireEvent.click(button("Save route"));
    expect(screen.getByRole("alert")).toHaveTextContent("between 1 and 1,000,000");
    expect(backend.save).not.toHaveBeenCalled();
    change("Target 2 weight", "5");
    const up = button("Move target 2 up");
    up.focus();
    await user.keyboard("{Enter}");
    expect(screen.getByRole("combobox", { name: "Target 1 model" })).toHaveTextContent("model-b");
    expect(screen.getByLabelText("Target 1 weight")).toHaveValue(5);
    fireEvent.click(button("Save route"));
    await saved();
    expect(backend.value.config.routes[0]).toMatchObject({
      strategy: "weighted",
      targets: [
        { providerId: "north", model: "model-b", weight: 5 },
        { providerId: "north", model: "model-a", weight: 1 },
      ],
    });
  });

  it("requires unbinding before disabling a route and allows saving after the explicit unbind", async () => {
    const backend = await open();
    await tab("Routes");
    fireEvent.click(region("Main route").getByRole("button", { name: "Edit" }));
    fireEvent.click(screen.getByRole("checkbox", { name: "Route enabled" }));
    expect(screen.getByRole("alert")).toHaveTextContent("Unbind Codex from “Main route” in Agent bindings first");
    fireEvent.click(button("Save route"));
    expect(backend.save).not.toHaveBeenCalled();
    expect(backend.value.config.routes[0]?.enabled).toBe(true);
    fireEvent.click(button("Cancel"));
    await tab("Agent bindings");
    fireEvent.click(region("Codex").getByRole("button", { name: "Choose route" }));
    await select("Codex route", "Original connection");
    fireEvent.click(button("Save binding"));
    await saved();
    await tab("Routes");
    fireEvent.click(region("Main route").getByRole("button", { name: "Edit" }));
    fireEvent.click(screen.getByRole("checkbox", { name: "Route enabled" }));
    fireEvent.click(button("Save route"));
    await saved();
    expect(backend.value.config.routes[0]?.enabled).toBe(false);
  });

  it("requires unbinding before removing the last compatible target from a mixed route", async () => {
    const backend = new FakeGateway();
    backend.value.config.providers.push({
      id: "anthropic",
      name: "Anthropic provider",
      protocol: "anthropic",
      baseUrl: "https://anthropic.example",
      enabled: true,
      hasApiKey: false,
      models: [emptyModel("claude-model")],
    });
    backend.value.config.routes[0]!.targets.push({ providerId: "anthropic", model: "claude-model", weight: 1 });
    await open(backend);
    await tab("Routes");
    fireEvent.click(region("Main route").getByRole("button", { name: "Edit" }));
    expect(screen.queryByRole("alert")).not.toBeInTheDocument();
    fireEvent.click(button("Remove target 1"));
    fireEvent.click(button("Delete"));
    await waitFor(() =>
      expect(screen.queryByRole("dialog", { name: "Delete North AI / model-a" })).not.toBeInTheDocument(),
    );
    expect(screen.getByRole("alert")).toHaveTextContent("Unbind Codex");
    fireEvent.click(button("Save route"));
    expect(backend.save).not.toHaveBeenCalled();
    expect(backend.value.config.routes[0]?.targets).toHaveLength(2);
    fireEvent.click(button("Add target"));
    expect(screen.queryByRole("alert")).not.toBeInTheDocument();
    fireEvent.click(button("Save route"));
    await saved();
  });

  it("creates round robin routes and removes their agent bindings only after named confirmation", async () => {
    const backend = await open();
    await tab("Routes");
    fireEvent.click(button("Add route"));
    change("Route name", "Rotation");
    await select("Strategy", "Round robin");
    fireEvent.click(button("Save route"));
    expect(screen.getByRole("alert")).toHaveTextContent("Add at least one target");
    fireEvent.click(button("Add target"));
    fireEvent.click(button("Save route"));
    await saved();
    expect(backend.value.config.routes[1]).toMatchObject({ name: "Rotation", strategy: "roundRobin" });
    fireEvent.click(region("Main route").getByRole("button", { name: "Delete…" }));
    expect(backend.value.config.agentBindings).toHaveLength(1);
    expect(screen.getByRole("dialog", { name: "Delete Main route" })).toHaveTextContent(
      "agent bindings will also be removed",
    );
    fireEvent.click(button("Delete"));
    await saved();
    expect(backend.value.config.agentBindings).toEqual([]);
    expect(backend.value.config.routes.map((r) => r.name)).toEqual(["Rotation"]);
  });

  it("offers only Claude/Codex route selection, preserves other bindings and supports the original connection", async () => {
    const backend = new FakeGateway();
    backend.value.config.agentBindings.push({ agentId: "custom", routeId: "legacy" });
    await open(backend);
    await tab("Agent bindings");
    await screen.findByRole("region", { name: "Gemini CLI" });
    expect(screen.getAllByRole("button", { name: "Choose route" })).toHaveLength(3);
    expect(region("Gemini CLI").getByText("Original connection")).toBeInTheDocument();
    expect(region("Custom Agent").queryByRole("combobox")).not.toBeInTheDocument();
    fireEvent.click(region("Codex").getByRole("button", { name: "Choose route" }));
    await select("Codex route", /^Main route/);
    fireEvent.click(button("Save binding"));
    await saved();
    expect(backend.value.config.agentBindings).toContainEqual({ agentId: "codex", routeId: "main" });
    expect(backend.value.config.agentBindings).toContainEqual({ agentId: "custom", routeId: "legacy" });
    fireEvent.click(region("Claude Code").getByRole("button", { name: "Choose route" }));
    await select("Claude Code route", "Original connection");
    fireEvent.click(button("Save binding"));
    await saved();
    expect(backend.value.config.agentBindings.some((b) => b.agentId === "claude")).toBe(false);
  });

  it("filters bindings by enabled protocol targets while allowing compatible subsets of mixed routes", async () => {
    const backend = new FakeGateway();
    backend.value.config.agentBindings = [];
    backend.value.config.providers.push(
      {
        id: "anthropic",
        name: "Anthropic provider",
        protocol: "anthropic",
        baseUrl: "https://anthropic.example",
        enabled: true,
        hasApiKey: false,
        models: [emptyModel("claude-model")],
      },
      {
        id: "gemini",
        name: "Gemini provider",
        protocol: "gemini",
        baseUrl: "https://gemini.example",
        enabled: true,
        hasApiKey: false,
        models: [emptyModel("gemini-model")],
      },
      {
        id: "off",
        name: "Disabled Anthropic",
        protocol: "anthropic",
        baseUrl: "https://off.example",
        enabled: false,
        hasApiKey: false,
        models: [emptyModel("off-model")],
      },
    );
    const route = backend.value.config.routes[0]!;
    backend.value.config.routes.push(
      {
        ...route,
        id: "anthropic-route",
        name: "Anthropic route",
        targets: [{ providerId: "anthropic", model: "claude-model", weight: 1 }],
      },
      {
        ...route,
        id: "mixed",
        name: "Mixed route",
        targets: [...route.targets, { providerId: "anthropic", model: "claude-model", weight: 1 }],
      },
      {
        ...route,
        id: "gemini-route",
        name: "Gemini route",
        targets: [{ providerId: "gemini", model: "gemini-model", weight: 1 }],
      },
      {
        ...route,
        id: "disabled",
        name: "Disabled route",
        enabled: false,
        targets: [{ providerId: "anthropic", model: "claude-model", weight: 1 }],
      },
      {
        ...route,
        id: "off-route",
        name: "Provider disabled route",
        targets: [{ providerId: "off", model: "off-model", weight: 1 }],
      },
      {
        ...route,
        id: "missing-model",
        name: "Missing model route",
        targets: [{ providerId: "anthropic", model: "removed", weight: 1 }],
      },
    );
    await open(backend);
    await tab("Agent bindings");
    fireEvent.click(region("Claude Code").getByRole("button", { name: "Choose route" }));
    expect(screen.getByText(/Mixed routes use only their Anthropic targets/)).toBeInTheDocument();
    expect(screen.getByText("Main route · No enabled Anthropic target")).toBeInTheDocument();
    expect(screen.getByText("Disabled route · Route disabled")).toBeInTheDocument();
    fireEvent.click(screen.getByRole("combobox", { name: "Claude Code route" }));
    expect(screen.getAllByRole("option")).toHaveLength(4);
    expect(screen.getByRole("option", { name: /^All compatible models & routes \(Dynamic\)/ })).toBeInTheDocument();
    expect(screen.getByRole("option", { name: /^Anthropic route/ })).toBeInTheDocument();
    expect(screen.queryByRole("option", { name: /^Main route/ })).not.toBeInTheDocument();
    expect(screen.queryByRole("option", { name: /^Gemini route/ })).not.toBeInTheDocument();
    fireEvent.click(screen.getByRole("option", { name: /^Mixed route/ }));
    fireEvent.click(button("Save binding"));
    await saved();
    expect(backend.value.config.agentBindings).toContainEqual({ agentId: "claude", routeId: "mixed" });
    fireEvent.click(region("Codex").getByRole("button", { name: "Choose route" }));
    fireEvent.click(screen.getByRole("combobox", { name: "Codex route" }));
    expect(screen.getAllByRole("option")).toHaveLength(4);
    expect(screen.getByRole("option", { name: /^All compatible models & routes \(Dynamic\)/ })).toBeInTheDocument();
    expect(screen.getByRole("option", { name: /^Main route/ })).toBeInTheDocument();
    expect(screen.queryByRole("option", { name: /^Anthropic route/ })).not.toBeInTheDocument();
    fireEvent.click(screen.getByRole("option", { name: /^Mixed route/ }));
    fireEvent.click(button("Save binding"));
    await saved();
    expect(backend.value.config.agentBindings).toContainEqual({ agentId: "codex", routeId: "mixed" });
  });

  it("allows dynamic gateway binding without any configured routes when an enabled compatible provider exists", async () => {
    const backend = new FakeGateway();
    backend.value.config.routes = [];
    backend.value.config.agentBindings = [];
    await open(backend);
    await tab("Agent bindings");
    fireEvent.click(region("ThoughtWorker").getByRole("button", { name: "Choose route" }));
    await select("ThoughtWorker route", /^All compatible models & routes \(Dynamic\)/);
    fireEvent.click(button("Save binding"));
    await saved();
    expect(backend.value.config.agentBindings).toContainEqual({ agentId: "thought-agent", routeId: "*" });
    expect(region("ThoughtWorker").getByText("Gateway (dynamic)")).toBeInTheDocument();
  });

  it("marks an incompatible saved binding unavailable and cannot silently save it again", async () => {
    const backend = new FakeGateway();
    backend.value.config.agentBindings = [{ agentId: "claude", routeId: "main" }];
    await open(backend);
    await tab("Agent bindings");
    expect(region("Claude Code").getByText("Route unavailable")).toBeInTheDocument();
    expect(region("Claude Code").getByText(/No enabled Anthropic target/)).toBeInTheDocument();
    fireEvent.click(region("Claude Code").getByRole("button", { name: "Choose route" }));
    fireEvent.click(button("Save binding"));
    await screen.findByText(/Choose an enabled route with an enabled Anthropic target/);
    expect(backend.save).not.toHaveBeenCalled();
    await select("Claude Code route", "Original connection");
    fireEvent.click(button("Save binding"));
    await saved();
    expect(backend.value.config.agentBindings).toEqual([]);
  });

  it("keeps a binding choice when connected or idle sessions prevent saving, then retries it", async () => {
    const backend = new FakeGateway();
    backend.value.config.agentBindings = [];
    backend.save.mockRejectedValueOnce(
      new IpcError({
        kind: "unavailable",
        data: null,
        message:
          "cannot change codex gateway binding while a session or probe is connected or starting; close the session and retry",
      }),
    );
    await open(backend);
    await tab("Agent bindings");
    fireEvent.click(region("Codex").getByRole("button", { name: "Choose route" }));
    expect(screen.getByText(/Close or archive.*including idle sessions/)).toBeInTheDocument();
    await select("Codex route", /^Main route/);
    fireEvent.click(button("Save binding"));
    await screen.findByText(/cannot change codex gateway binding/);
    expect(screen.getByRole("dialog", { name: "Route for Codex" })).toBeInTheDocument();
    expect(screen.getByRole("combobox", { name: "Codex route" })).toHaveTextContent("Main route");
    expect(backend.value.config.agentBindings).toEqual([]);
    expect(button("Save binding")).toBeEnabled();
    fireEvent.click(button("Save binding"));
    await saved();
    expect(backend.value.config.agentBindings).toEqual([{ agentId: "codex", routeId: "main" }]);
  });

  it("keeps a route deletion open when removing its bindings is blocked by connected sessions", async () => {
    const backend = await open();
    backend.save.mockRejectedValueOnce(
      new IpcError({ kind: "unavailable", data: null, message: "Close or archive connected sessions and retry" }),
    );
    await tab("Routes");
    fireEvent.click(region("Main route").getByRole("button", { name: "Delete…" }));
    expect(screen.getByRole("dialog")).toHaveTextContent("including idle sessions");
    fireEvent.click(button("Delete"));
    await screen.findByRole("alert");
    expect(screen.getByRole("dialog", { name: "Delete Main route" })).toBeInTheDocument();
    expect(backend.value.config.agentBindings).toHaveLength(1);
    expect(backend.value.config.routes).toHaveLength(1);
    fireEvent.click(button("Delete"));
    await saved();
    expect(backend.value.config.agentBindings).toEqual([]);
    expect(backend.value.config.routes).toEqual([]);
  });

  it("lets the keyboard select tabs, edit, cancel and restore focus", async () => {
    const user = userEvent.setup();
    const backend = await open();
    screen.getByRole("tab", { name: "Providers" }).focus();
    await user.keyboard("{ArrowRight}{Enter}");
    expect(screen.getByRole("tab", { name: "Routes" })).toHaveAttribute("aria-selected", "true");
    const edit = region("Main route").getByRole("button", { name: "Edit" });
    edit.focus();
    await user.keyboard("{Enter}");
    expect(screen.getByLabelText("Route name")).toHaveFocus();
    await user.keyboard("{Escape}");
    await saved();
    expect(edit).toHaveFocus();
    expect(backend.save).not.toHaveBeenCalled();
  });
});

describe("gateway runtime and usage", () => {
  it("starts/stops with retry, hides port/URL/access token, and saves timeout without port input", async () => {
    const backend = await open();
    await tab("Gateway");
    expect(backend.token).not.toHaveBeenCalled();
    expect(screen.queryByText(/47821/)).not.toBeInTheDocument();
    expect(screen.queryByRole("button", { name: /Show token/i })).not.toBeInTheDocument();
    const start = deferred<Awaited<ReturnType<GatewayBackend["start"]>>>();
    backend.start.mockImplementationOnce(() => start.promise);
    fireEvent.click(button("Start gateway"));
    expect(button("Starting…")).toBeDisabled();
    await act(async () => start.reject(new Error("Listener failed")));
    await screen.findByText(/Could not start the gateway: Listener failed/);
    fireEvent.click(button("Retry"));
    await screen.findByText(/Running internally for bound ThoughtWorks agents/);
    expect(screen.queryByText(/http:\/\/127\.0\.0\.1/)).not.toBeInTheDocument();
    fireEvent.click(button("Stop gateway"));
    await waitFor(() => expect(button("Start gateway")).toBeEnabled());
    expect(backend.stop).toHaveBeenCalledTimes(1);
    fireEvent.click(button("Edit settings"));
    expect(screen.queryByLabelText("Port")).not.toBeInTheDocument();
    change("Timeout (seconds)", "3601");
    fireEvent.click(button("Save settings"));
    expect(screen.getByRole("alert")).toHaveTextContent("between 1 and 3600");
    change("Timeout (seconds)", "60");
    fireEvent.click(button("Save settings"));
    await saved();
    expect(backend.value.config.settings).toEqual({ port: 47821, timeoutSeconds: 60 });
    expect(backend.token).not.toHaveBeenCalled();
  });

  it("allows timeout changes while running without exposing port settings", async () => {
    const backend = new FakeGateway();
    backend.value.status = { running: true, baseUrl: null, error: null };
    await open(backend);
    await tab("Gateway");
    expect(screen.getByText(/No external port is exposed/)).toBeInTheDocument();
    expect(screen.queryByText(/47821/)).not.toBeInTheDocument();
    fireEvent.click(button("Edit settings"));
    expect(screen.queryByLabelText("Port")).not.toBeInTheDocument();
    expect(screen.getByLabelText("Timeout (seconds)")).toBeEnabled();
    change("Timeout (seconds)", "90");
    fireEvent.click(button("Save settings"));
    await saved();
    expect(backend.value.config.settings).toEqual({ port: 47821, timeoutSeconds: 90 });
  });

  it("retains a timeout draft when saving fails and lets the user retry", async () => {
    const backend = await open();
    backend.save.mockRejectedValueOnce(
      new IpcError({ kind: "invalidInput", data: null, message: "gateway temporarily busy" }),
    );
    await tab("Gateway");
    fireEvent.click(button("Edit settings"));
    change("Timeout (seconds)", "75");
    fireEvent.click(button("Save settings"));
    await screen.findByText(/gateway temporarily busy/);
    expect(screen.getByRole("dialog", { name: "Gateway connection settings" })).toBeInTheDocument();
    expect(screen.getByLabelText("Timeout (seconds)")).toHaveValue(75);
    expect(button("Save settings")).toBeEnabled();
    fireEvent.click(button("Save settings"));
    await saved();
    expect(backend.value.config.settings.timeoutSeconds).toBe(75);
  });

  it.each([null, 0])("preserves generated summary estimatedCost %s without inventing a zero", async (estimatedCost) => {
    const backend = new FakeGateway();
    backend.report.summary.estimatedCost = estimatedCost;
    backend.report.summary.unpricedAttempts = estimatedCost === null ? 2 : 0;
    await open(backend);
    await tab("Usage");
    const label = await screen.findByText(estimatedCost === null ? "Known estimated cost (partial)" : "Estimated cost");
    expect(label.parentElement).toHaveTextContent(estimatedCost === null ? "Unknown" : "$0.00");
    if (estimatedCost === null) expect(label.parentElement).not.toHaveTextContent("$0.00");
  });

  it("distinguishes unknown cost from zero and sends local date, provider and agent filters", async () => {
    const backend = await open();
    await tab("Usage");
    await screen.findByText("Incomplete cost");
    const rows = within(screen.getByRole("table")).getAllByRole("row");
    expect(rows[1]).toHaveTextContent("$0.00");
    expect(rows[2]).toHaveTextContent("Unknown");
    expect(rows[1]).toHaveTextContent("Succeeded · 200");
    expect(rows[2]).toHaveTextContent("Failed · 502");
    expect(screen.getByText("Known estimated cost (partial)")).toBeInTheDocument();
    change("Since", "2026-11-01T09:00");
    change("Until", "2026-11-03T18:00");
    await select("Usage provider", "North AI");
    change("Usage agent ID", "codex");
    fireEvent.click(button("Apply filters"));
    await waitFor(() =>
      expect(backend.usage).toHaveBeenLastCalledWith({
        sinceMs: new Date("2026-11-01T09:00").getTime(),
        untilMs: new Date("2026-11-03T18:00").getTime(),
        providerId: "north",
        agentId: "codex",
        limit: 100,
      }),
    );
    change("Until", "2026-10-01T09:00");
    fireEvent.click(button("Apply filters"));
    expect(screen.getByRole("alert")).toHaveTextContent("Since must be before");
    expect(backend.usage).toHaveBeenCalledTimes(2);
  });

  it("keeps prior results and applied filters during a failed query, and ignores out-of-order responses", async () => {
    const backend = await open();
    await tab("Usage");
    await screen.findByRole("table");
    const first = deferred<GatewayUsageReport>();
    const second = deferred<GatewayUsageReport>();
    backend.usage.mockImplementationOnce(() => first.promise).mockImplementationOnce(() => second.promise);
    change("Usage agent ID", "claude");
    fireEvent.click(button("Apply filters"));
    await waitFor(() => expect(backend.usage).toHaveBeenCalledTimes(2));
    change("Usage agent ID", "codex");
    fireEvent.click(button("Apply filters"));
    await waitFor(() => expect(backend.usage).toHaveBeenCalledTimes(3));
    expect(screen.getByText("Refreshing usage; showing the previous results and filters.")).toBeInTheDocument();
    expect(screen.getByLabelText("Applied usage filters")).toHaveTextContent("All agents");
    await act(async () => second.reject(new Error("Usage unavailable")));
    expect(screen.getByRole("alert")).toHaveTextContent("showing stale results");
    expect(screen.getByRole("table")).toBeInTheDocument();
    fireEvent.click(button("Retry"));
    await waitFor(() => expect(screen.getByLabelText("Applied usage filters")).toHaveTextContent("codex"));
    await act(async () => first.resolve({ ...report(), records: [] }));
    expect(screen.getByRole("table")).toBeInTheDocument();
    expect(screen.getByLabelText("Applied usage filters")).toHaveTextContent("codex");
  });

  it("paginates loaded attempts and distinguishes an empty filtered report", async () => {
    const backend = new FakeGateway();
    backend.report.records = Array.from({ length: 27 }, (_, i) => usageRecord(String(i), { model: `model-${i}` }));
    await open(backend);
    await tab("Usage");
    await screen.findByRole("table");
    expect(within(screen.getByRole("table")).getAllByRole("row")).toHaveLength(26);
    expect(button("Previous page")).toBeDisabled();
    fireEvent.click(button("Next page"));
    expect(within(screen.getByRole("table")).getAllByRole("row")).toHaveLength(3);
    expect(screen.getByText("model-26")).toBeInTheDocument();
    expect(button("Next page")).toBeDisabled();
    backend.report.records = [];
    change("Usage agent ID", "missing-agent");
    fireEvent.click(button("Apply filters"));
    await screen.findByText("No usage matches these filters.");
    fireEvent.click(button("Clear filters"));
    await screen.findByText(/No requests recorded yet/);
    expect(backend.usage).toHaveBeenLastCalledWith({ limit: 100 });
  });

  it("configures an independent proxy in Gateway connection settings and redacts credentials in summary", async () => {
    const backend = await open();
    await tab("Gateway");
    fireEvent.click(region("Gateway settings").getByRole("button", { name: "Edit settings" }));
    await select("Proxy", "Custom proxy");
    fireEvent.click(button("Save settings"));
    expect(screen.getByRole("alert")).toHaveTextContent("Proxy URL is required");
    change("Proxy URL", "http://user:secret@127.0.0.1:7890");
    change("No proxy", "localhost,127.0.0.1,.internal");
    fireEvent.click(button("Save settings"));
    await saved();
    expect(backend.value.config.settings.proxy).toEqual({
      mode: "custom",
      url: "http://user:secret@127.0.0.1:7890",
      noProxy: "localhost,127.0.0.1,.internal",
    });
    expect(region("Gateway settings").getByText("http://127.0.0.1:7890")).toBeInTheDocument();
  });
});
