import { useState } from "react";
import { beforeEach, describe, expect, it, vi } from "vitest";
import { fireEvent, render, screen } from "@testing-library/react";
import type { AgentConfigOption, ThoughtDispatchPolicy } from "@/bindings";
import { persistentState } from "@/platform/persistentState";
import { DispatchableAgentsPicker } from "./DispatchableAgentsPicker";
import { DISPATCH_POLICY_MEMORY_KEY, loadRememberedDispatchPolicy } from "./dispatchPolicyMemory";
import { useAgents } from "./store";

const CLAUDE_MODELS: AgentConfigOption = {
  id: "model",
  name: "Model",
  description: null,
  category: "model",
  current: "claude-sonnet-4-6",
  values: [
    { value: "claude-sonnet-4-6", name: "Claude Sonnet 4.6", description: null, usageMultiplier: null },
    { value: "claude-opus-4-6", name: "Claude Opus 4.6", description: null, usageMultiplier: null },
  ],
  via: "option",
};

const CODEX_MODELS: AgentConfigOption = {
  id: "model",
  name: "Model",
  description: null,
  category: "model",
  current: "gpt-5.3-codex",
  values: [
    { value: "gpt-5.3-codex", name: "GPT-5.3 Codex", description: null, usageMultiplier: null },
    { value: "o4-mini", name: "o4-mini", description: null, usageMultiplier: null },
  ],
  via: "option",
};

const PROVIDERS = [
  { id: "thought-agent", name: "ThoughtWorker", installed: true },
  { id: "claude", name: "Claude Code", installed: true, config: [CLAUDE_MODELS] },
  { id: "codex", name: "Codex", installed: true },
];

function Harness({
  initial,
  onRefreshModels,
  rememberFor,
  restore,
  onPolicyChange,
}: {
  initial?: ThoughtDispatchPolicy | null;
  onRefreshModels?: (providerId: string, force: boolean) => void;
  rememberFor?: string;
  restore?: boolean;
  onPolicyChange?: (next: ThoughtDispatchPolicy) => void;
}) {
  const [policy, setPolicy] = useState<ThoughtDispatchPolicy | null>(initial ?? null);
  return (
    <div>
      <DispatchableAgentsPicker
        policy={policy}
        onChange={(next) => {
          onPolicyChange?.(next);
          setPolicy(next);
        }}
        rememberFor={rememberFor}
        restore={restore}
        providers={PROVIDERS}
        onRefreshModels={onRefreshModels}
      />
      <pre data-testid="policy-json">{JSON.stringify(policy)}</pre>
    </div>
  );
}

describe("DispatchableAgentsPicker", () => {
  beforeEach(() => {
    useAgents.setState({ modelCatalogs: new Map(), modelRequests: new Set() });
    persistentState.removeItem(DISPATCH_POLICY_MEMORY_KEY);
  });

  const readPolicy = () =>
    JSON.parse(screen.getByTestId("policy-json").textContent ?? "null") as ThoughtDispatchPolicy | null;

  it("remembers the allowed agents per coordinator and restores them for the next task", () => {
    const first = render(<Harness rememberFor="thought-agent" restore />);
    fireEvent.click(screen.getByTestId("dispatchable-agents-trigger"));
    fireEvent.click(screen.getByLabelText("Allow dispatching Codex"));
    expect(loadRememberedDispatchPolicy("thought-agent")?.agents?.find((a) => a.providerId === "codex")?.enabled).toBe(
      false,
    );
    expect(loadRememberedDispatchPolicy("claude")).toBeNull();
    first.unmount();

    // A fresh picker with no policy (the next New Task) restores the remembered selection.
    render(<Harness rememberFor="thought-agent" restore />);
    expect(readPolicy()?.agents?.find((a) => a.providerId === "codex")?.enabled).toBe(false);
    expect(screen.getByTestId("dispatchable-agents-trigger").textContent).toContain("1/2");
  });

  it("keeps each coordinator's own list when switching coordinators", () => {
    const view = render(<Harness rememberFor="thought-agent" restore />);
    fireEvent.click(screen.getByTestId("dispatchable-agents-trigger"));
    fireEvent.click(screen.getByLabelText("Allow dispatching Codex"));

    // Switching to a coordinator with nothing stored falls back to the default (all installed).
    view.rerender(<Harness rememberFor="hermes" restore />);
    expect(readPolicy()?.agents ?? []).toEqual([]);
    expect(screen.getByTestId("dispatchable-agents-trigger").textContent).toContain("2");

    view.rerender(<Harness rememberFor="thought-agent" restore />);
    expect(readPolicy()?.agents?.find((a) => a.providerId === "codex")?.enabled).toBe(false);
  });

  it("never restores into an existing task's picker, but still saves its edits", () => {
    const stored = {
      "thought-agent": {
        agents: [{ providerId: "codex", enabled: false, model: null, isolation: null, roleHint: null, returnContract: null }],
        defaultReturnContract: null,
        requirePlanApproval: false,
      },
    };
    persistentState.setItem(DISPATCH_POLICY_MEMORY_KEY, JSON.stringify(stored));
    const onPolicyChange = vi.fn();
    const view = render(<Harness rememberFor="thought-agent" onPolicyChange={onPolicyChange} />);
    view.rerender(<Harness rememberFor="claude" onPolicyChange={onPolicyChange} />);
    expect(onPolicyChange).not.toHaveBeenCalled();
    expect(readPolicy()).toBeNull();

    fireEvent.click(screen.getByTestId("dispatchable-agents-trigger"));
    fireEvent.click(screen.getByLabelText("Approve plan dataflow graph before execution"));
    expect(onPolicyChange).toHaveBeenCalledTimes(1);
    expect(loadRememberedDispatchPolicy("claude")?.requirePlanApproval).toBe(true);
  });

  it("does not override a policy the task already has, and Reset forgets the stored list", () => {
    persistentState.setItem(
      DISPATCH_POLICY_MEMORY_KEY,
      JSON.stringify({
        "thought-agent": {
          agents: [{ providerId: "codex", enabled: false, model: null, isolation: null, roleHint: null, returnContract: null }],
          defaultReturnContract: null,
          requirePlanApproval: false,
        },
      }),
    );
    const own: ThoughtDispatchPolicy = { agents: [], defaultReturnContract: null, requirePlanApproval: true };
    render(<Harness rememberFor="thought-agent" restore initial={own} />);
    expect(readPolicy()).toEqual(own);

    fireEvent.click(screen.getByTestId("dispatchable-agents-trigger"));
    fireEvent.click(screen.getByRole("button", { name: "Reset" }));
    expect(loadRememberedDispatchPolicy("thought-agent")).toBeNull();
    expect(persistentState.getItem(DISPATCH_POLICY_MEMORY_KEY)).toBeNull();
  });

  it("lists dispatchable worker agents (excluding thought-agent) and updates policy & return contract", () => {
    const refresh = vi.fn();
    render(<Harness onRefreshModels={refresh} />);

    const trigger = screen.getByTestId("dispatchable-agents-trigger");
    expect(trigger.textContent).toContain("2");

    fireEvent.click(trigger);

    expect(screen.getByText("Claude Code")).toBeTruthy();
    expect(screen.getByText("Codex")).toBeTruthy();
    expect(screen.queryByText("ThoughtWorker")).toBeNull();
    // Codex had no models cached yet, so opening the popup triggers dynamic discovery for it only.
    expect(refresh).toHaveBeenCalledWith("codex", false);
    expect(refresh).not.toHaveBeenCalledWith("claude", false);

    // Toggle off Codex
    const codexToggle = screen.getByLabelText("Allow dispatching Codex");
    fireEvent.click(codexToggle);

    // Enable plan approval gate
    const approvalToggle = screen.getByLabelText("Approve plan dataflow graph before execution");
    fireEvent.click(approvalToggle);

    // Set required fields on default return contract
    const fieldsInput = screen.getByLabelText("Required Fields / Sections");
    fireEvent.change(fieldsInput, { target: { value: "status, summary" } });

    const parsed = JSON.parse(screen.getByTestId("policy-json").textContent ?? "null") as ThoughtDispatchPolicy;
    expect(parsed.requirePlanApproval).toBe(true);
    expect(parsed.defaultReturnContract?.requiredFields).toEqual(["status", "summary"]);
    expect(parsed.agents?.find((a) => a.providerId === "claude")?.enabled).toBe(true);
    expect(parsed.agents?.find((a) => a.providerId === "codex")?.enabled).toBe(false);
    expect(trigger.textContent).toContain("1/2");
  });

  it("displays dynamic per-agent model lists, persists chosen model, and supports manual refresh", () => {
    useAgents.setState({
      modelCatalogs: new Map([
        [
          "codex",
          {
            provider: "codex",
            config: [CODEX_MODELS],
            thoughtLevels: {},
            commands: [],
            refreshing: false,
            refreshedAtMs: null,
            retryAtMs: null,
            error: null,
          },
        ],
      ]),
    });
    const refresh = vi.fn();
    render(<Harness onRefreshModels={refresh} />);

    fireEvent.click(screen.getByTestId("dispatchable-agents-trigger"));

    // Select a Claude-specific model
    const claudeModelSelect = screen.getByRole("combobox", { name: "Model for Claude Code" });
    fireEvent.click(claudeModelSelect);
    fireEvent.click(screen.getByRole("option", { name: /Claude Opus 4\.6/ }));

    // Select a Codex-specific model from dynamically fetched modelCatalogs
    const codexModelSelect = screen.getByRole("combobox", { name: "Model for Codex" });
    fireEvent.click(codexModelSelect);
    fireEvent.click(screen.getByRole("option", { name: /o4-mini/ }));

    let parsed = JSON.parse(screen.getByTestId("policy-json").textContent ?? "null") as ThoughtDispatchPolicy;
    expect(parsed.agents?.find((a) => a.providerId === "claude")?.model).toBe("claude-opus-4-6");
    expect(parsed.agents?.find((a) => a.providerId === "codex")?.model).toBe("o4-mini");

    // Manual refresh forces a live catalog reload for that provider
    fireEvent.click(screen.getByRole("button", { name: "Refresh models for Codex" }));
    expect(refresh).toHaveBeenCalledWith("codex", true);

    // Switching back to Agent Default clears model override to null
    fireEvent.click(claudeModelSelect);
    fireEvent.click(screen.getByRole("option", { name: /Agent Default/ }));
    parsed = JSON.parse(screen.getByTestId("policy-json").textContent ?? "null") as ThoughtDispatchPolicy;
    expect(parsed.agents?.find((a) => a.providerId === "claude")?.model).toBeNull();
  });
});
