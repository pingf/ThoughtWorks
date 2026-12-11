import { cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { AgentAccessInventory } from "@/bindings";
import {
  AGENT_DISABLED_MCPS_ENV,
  AGENT_DISABLED_TOOLS_ENV,
  AgentToolAccessPanel,
} from "./AgentToolAccess";

const mockAgentAccessInventory = vi.fn();

vi.mock("@/platform/ipc", () => ({
  call: async <T,>(p: Promise<T>): Promise<T> => p,
  commands: {
    agentAccessInventory: (...args: unknown[]) => mockAgentAccessInventory(...args),
  },
}));

vi.mock("./store", () => ({
  useAgents: () => undefined,
}));

function claudeInventory(): AgentAccessInventory {
  return {
    providerId: "claude",
    driver: "claude",
    supportsMcp: true,
    builtinMcpEnabled: true,
    receivesBuiltinTools: true,
    supportsSkills: true,
    tools: [
      {
        id: "memory_list",
        label: "memory_list",
        description: "List tiered shared memories",
        group: "memory",
        sourceLabel: "ThoughtWorks",
        builtin: true,
        pluginId: null,
        disabled: false,
      },
      {
        id: "memory_save",
        label: "memory_save",
        description: "Save a shared memory",
        group: "memory",
        sourceLabel: "ThoughtWorks",
        builtin: true,
        pluginId: null,
        disabled: false,
      },
      {
        id: "thoughtworks_browser_pro__navigate",
        label: "thoughtworks_browser_pro__navigate",
        description: "Open a URL in Browser Pro",
        group: "browser",
        sourceLabel: "Browser Pro",
        builtin: true,
        pluginId: "thoughtworks.browser-pro",
        disabled: false,
      },
      {
        id: "thoughtworks_browser_pro__click",
        label: "thoughtworks_browser_pro__click",
        description: "Click an element in Browser Pro",
        group: "browser",
        sourceLabel: "Browser Pro",
        builtin: true,
        pluginId: "thoughtworks.browser-pro",
        disabled: false,
      },
    ],
    mcps: [
      {
        id: "thoughtworks",
        label: "ThoughtWorks",
        scope: "builtin",
        transport: "stdio",
        builtin: true,
        toolCount: 2,
        disabled: false,
      },
      {
        id: "postgres",
        label: "postgres",
        scope: "workspace",
        transport: "stdio",
        builtin: false,
        toolCount: null,
        disabled: false,
      },
    ],
    skills: [
      {
        id: "frontend-design",
        label: "frontend-design",
        source: "workspace",
        builtin: false,
        delivery: "staged",
        mode: "auto",
        disabled: false,
      },
      {
        id: "browser-guide",
        label: "browser-guide",
        source: "plugin",
        builtin: true,
        delivery: "staged",
        mode: "auto",
        disabled: false,
      },
    ],
  };
}

function novaInventory(): AgentAccessInventory {
  return {
    providerId: "nova-custom",
    driver: "nova",
    supportsMcp: false,
    builtinMcpEnabled: true,
    receivesBuiltinTools: false,
    supportsSkills: false,
    tools: [],
    mcps: [],
    skills: [],
  };
}

describe("AgentToolAccessPanel", () => {
  beforeEach(() => {
    mockAgentAccessInventory.mockReset();
  });

  afterEach(() => {
    cleanup();
  });

  it("renders tools as a collapsed tree by default with parent select-all, counts, and parent-only badges", async () => {
    mockAgentAccessInventory.mockResolvedValue(claudeInventory());
    const onUpdateEnv = vi.fn();

    const { rerender } = render(
      <AgentToolAccessPanel
        agentId="claude"
        driver="claude"
        env={{}}
        onUpdateEnv={onUpdateEnv}
      />,
    );

    // Collapsed by default: parent nodes and counts are shown, child tools are hidden
    await waitFor(() => {
      expect(screen.getByText("Browser Pro")).toBeTruthy();
      expect(screen.getByText("Memory")).toBeTruthy();
    });
    expect(screen.queryByText("memory_list")).toBeNull();
    expect(screen.queryByText("thoughtworks_browser_pro__navigate")).toBeNull();
    const tree = screen.getByRole("tree");
    expect(within(tree).getAllByText("2/2")).toHaveLength(2);
    // Built-in badge appears once per parent group (2 groups), not per child tool
    expect(within(tree).getAllByText("ThoughtWorks Built-in")).toHaveLength(2);

    // Parent checkbox unchecks all children in that group in one call
    fireEvent.click(screen.getByLabelText("Browser Pro"));
    await waitFor(() => {
      expect(onUpdateEnv).toHaveBeenCalledWith({
        [AGENT_DISABLED_TOOLS_ENV]: "thoughtworks_browser_pro__click,thoughtworks_browser_pro__navigate",
      });
    });

    // Reflect partial selection on Memory: parent shows 1/2 and indeterminate checkbox
    rerender(
      <AgentToolAccessPanel
        agentId="claude"
        driver="claude"
        env={{ [AGENT_DISABLED_TOOLS_ENV]: "memory_list" }}
        onUpdateEnv={onUpdateEnv}
      />,
    );
    await waitFor(() => {
      expect(screen.getByText("1/2")).toBeTruthy();
    });
    const memoryParentCheckbox = screen.getByLabelText("Memory") as HTMLInputElement;
    expect(memoryParentCheckbox.checked).toBe(false);
    expect(memoryParentCheckbox.indeterminate).toBe(true);

    // Clicking an indeterminate parent selects all children (clears disabled env)
    onUpdateEnv.mockClear();
    fireEvent.click(memoryParentCheckbox);
    await waitFor(() => {
      expect(onUpdateEnv).toHaveBeenCalledWith({});
    });

    // Expand Memory group: children appear without duplicating parent badges
    rerender(
      <AgentToolAccessPanel
        agentId="claude"
        driver="claude"
        env={{}}
        onUpdateEnv={onUpdateEnv}
      />,
    );
    fireEvent.click(screen.getByLabelText("Expand Memory"));
    await waitFor(() => {
      expect(screen.getByText("memory_list")).toBeTruthy();
      expect(screen.getByText("memory_save")).toBeTruthy();
    });
    // Still only 2 Built-in badges (one per parent, none on children)
    expect(screen.getAllByText("ThoughtWorks Built-in")).toHaveLength(2);

    // Unchecking a single child tool persists THOUGHTWORKS_AGENT_DISABLED_TOOLS
    onUpdateEnv.mockClear();
    fireEvent.click(screen.getByLabelText("memory_list"));
    await waitFor(() => {
      expect(onUpdateEnv).toHaveBeenCalledWith({
        [AGENT_DISABLED_TOOLS_ENV]: "memory_list",
      });
    });

    // Switch to MCP tab: ThoughtWorks Built-in MCP server is listed with badge alongside user/workspace servers
    fireEvent.click(screen.getByRole("tab", { name: /MCP/i }));
    expect(screen.getByText("ThoughtWorks")).toBeTruthy();
    expect(screen.getByText("postgres")).toBeTruthy();
    expect(screen.getByText("ThoughtWorks Built-in")).toBeTruthy();

    fireEvent.click(screen.getByLabelText("ThoughtWorks"));
    await waitFor(() => {
      expect(onUpdateEnv).toHaveBeenCalledWith({
        [AGENT_DISABLED_MCPS_ENV]: "thoughtworks",
      });
    });

    // Switch to Skills tab: plugin skill shows ThoughtWorks Built-in badge
    fireEvent.click(screen.getByRole("tab", { name: /Skills/i }));
    expect(screen.getByText("frontend-design")).toBeTruthy();
    expect(screen.getByText("browser-guide")).toBeTruthy();
    expect(screen.getByText("ThoughtWorks Built-in")).toBeTruthy();
  });

  it("shows honest empty states for Nova instead of hardcoded fake tools/MCP/skills", async () => {
    mockAgentAccessInventory.mockResolvedValue(novaInventory());

    render(
      <AgentToolAccessPanel
        agentId="nova-custom"
        driver="nova"
        env={{}}
        onUpdateEnv={vi.fn()}
      />,
    );

    await waitFor(() => {
      expect(
        screen.getByText("This agent driver does not accept injected tools or MCP servers from ThoughtWorks."),
      ).toBeTruthy();
    });
    expect(screen.queryByText("memory_list")).toBeNull();
    expect(screen.queryByText("web_search")).toBeNull();

    fireEvent.click(screen.getByRole("tab", { name: /MCP/i }));
    expect(screen.getByText("This agent driver does not support MCP server injection.")).toBeTruthy();

    fireEvent.click(screen.getByRole("tab", { name: /Skills/i }));
    expect(screen.getByText("This agent driver does not receive staged skills from ThoughtWorks.")).toBeTruthy();
  });
});
