import { beforeEach, describe, expect, it, vi } from "vitest";
import { act, fireEvent, render, screen, within } from "@testing-library/react";
import type { AgentEntry, AgentTask } from "@/bindings";

const ipc = vi.hoisted(() => ({ respond: vi.fn(), entries: [] as unknown[] }));

vi.mock("@/platform/ipc", async (original) => ({
  ...(await original<typeof import("@/platform/ipc")>()),
  commands: {
    agentEntries: async () => ({ status: "ok", data: ipc.entries }),
    agentChanges: async () => ({ status: "ok", data: [] }),
    agentCommands: async () => ({ status: "ok", data: [] }),
    vcsBranchInfo: async () => ({ status: "ok", data: { head: "main" } }),
    agentRespond: ipc.respond,
  },
}));
vi.mock("@tauri-apps/api/webview", () => ({
  getCurrentWebview: () => ({ onDragDropEvent: () => Promise.resolve(() => {}) }),
}));

import { SessionEditor } from "./SessionEditor";
import { useAgents } from "./store";

const task: AgentTask = {
  id: "dishui",
  title: "Fix the lexer",
  provider: "codex",
  status: "running",
  isolation: "local",
  model: null,
  cwd: "/project",
  branch: null,
  base: null,
  baseCommit: null,
  error: null,
  createdMs: 0,
  updatedMs: 0,
  config: [],
  commands: [],
  usage: null,
  queue: [],
};

const conversation: AgentEntry[] = [
  { type: "user", text: "Fix it", attachments: [], sentMs: 1, doneMs: null, steered: false },
  { type: "thought", text: "Read the lexer first.\n\nThe needle is in a haystack." },
  {
    type: "tool",
    id: "t1",
    title: "Read /project/src/lexer.rs",
    kind: "read",
    status: "completed",
    locations: [],
    output: "fn lex() {}",
    diffs: [],
  },
  {
    type: "tool",
    id: "t2",
    title: "cargo test",
    kind: "execute",
    status: "failed",
    locations: [],
    output: null,
    diffs: [],
  },
  {
    type: "plan",
    items: [
      { content: "Read the lexer", status: "completed" },
      { content: "Fix the bug", status: "in_progress" },
      { content: "Run the tests", status: "pending" },
    ],
  },
  { type: "agent", text: "Working on **it**" },
];

const permission: AgentEntry = {
  type: "permission",
  id: 7,
  title: "Edit /project/src/lexer.rs",
  chosen: null,
  options: [
    { id: "a1", name: "Allow", kind: "allow_once" },
    { id: "a2", name: "Always Allow", kind: "allow_always" },
    { id: "r1", name: "Reject", kind: "reject_once" },
  ],
};

function open(entries: AgentEntry[], status: AgentTask["status"] = "running") {
  useAgents.setState({
    tasks: new Map([[task.id, { ...task, status }]]),
    entries: new Map([[task.id, entries]]),
    changes: new Map([[task.id, []]]),
    composers: new Map(),
  });
  ipc.entries = entries;
  return render(<SessionEditor input={{ kind: "agent-session", key: task.id, data: { task: task.id } }} />);
}

beforeEach(() => {
  ipc.respond.mockReset().mockResolvedValue({ status: "ok", data: null });
});

describe("session view with dishui AI components", () => {
  it("renders thoughts, tool calls, the plan and the streaming reply with dishui components", async () => {
    const { container } = open(conversation);
    await act(async () => {});
    const process = container.querySelector<HTMLDetailsElement>("details")!;
    expect(process).not.toHaveAttribute("open");
    fireEvent.click(process.querySelector("summary")!);
    expect(process).toHaveAttribute("open");
    // Folded content renders on the (asynchronous) `toggle` event.
    await act(async () => fireEvent(process, new Event("toggle")));
    const thinking = container.querySelector(".dishui-ai-thinking")!;
    expect(thinking).toBeInTheDocument();
    // Folded, a finished thought is titled by its first line.
    expect(within(thinking as HTMLElement).getByRole("button", { name: /Read the lexer first/ })).toHaveAttribute(
      "aria-expanded",
      "false",
    );

    const chips = container.querySelectorAll(".dishui-ai-tool-chips__item");
    expect(chips).toHaveLength(2);
    expect(chips[0]).toHaveClass("dishui-ai-tool-chips__item--completed");
    expect(chips[0]).toHaveTextContent("Read src/lexer.rs");
    expect(chips[1]).toHaveClass("dishui-ai-tool-chips__item--failed");
    // Output opens under the chip; a call without output isn't a toggle.
    const chip = within(chips[0] as HTMLElement).getByRole("button");
    expect(screen.getByText("fn lex() {}").closest("[hidden]")).not.toBeNull();
    fireEvent.click(chip);
    expect(chip).toHaveAttribute("aria-expanded", "true");
    expect(screen.getByText("fn lex() {}").closest("[hidden]")).toBeNull();
    expect(within(chips[1] as HTMLElement).getByRole("button")).not.toHaveAttribute("aria-expanded");

    const plan = container.querySelector(".dishui-ai-task-rows")!;
    expect(plan).toHaveClass("dishui-ai-task-rows--list");
    const rows = plan.querySelectorAll(".dishui-ai-task-rows__task");
    expect([...rows].map((r) => r.className.match(/task--(\w+)/)?.[1])).toEqual(["completed", "running", "pending"]);
    expect(screen.getByText("1/3")).toBeInTheDocument();

    // The last entry streams: Markdown inside the live streaming shell.
    const reply = screen.getByText("it", { selector: "strong" }).closest(".dishui-ai-streaming")!;
    expect(reply).toHaveClass("dishui-ai-streaming--live");
    expect(container.querySelector(".dishui-ai-loading")).toHaveTextContent("Writing…");
  });

  it("shows the reply without the caret and no loading state once the turn ended", async () => {
    const { container } = open(conversation, "ready");
    await act(async () => {});
    expect(container.querySelector(".dishui-ai-streaming")).not.toHaveClass("dishui-ai-streaming--live");
    expect(container.querySelector(".dishui-ai-thinking--thinking")).toBeNull();
    expect(container.querySelector(".dishui-ai-loading")).toBeNull();
  });

  it("expands reasoning while the agent is still writing it", async () => {
    open([conversation[0]!, conversation[1]!]);
    await act(async () => {});
    expect(screen.getByRole("button", { name: /Thinking/ })).toHaveAttribute("aria-expanded", "true");
    expect(screen.getByText("The needle is in a haystack.")).toBeVisible();
  });

  it("answers a permission request from the approval card", async () => {
    const { container } = open([...conversation, permission], "needsInput");
    await act(async () => {});
    const alert = screen.getByRole("alert", { name: "Edit /project/src/lexer.rs" });
    expect(alert.querySelector(".dishui-ai-approval-card")).not.toBeNull();
    expect(within(alert).getByText("Edit src/lexer.rs")).toBeInTheDocument();
    // Allow once is preselected; Reject is its own button.
    const radios = within(alert).getAllByRole("radio");
    expect(radios.map((r) => r.textContent)).toEqual(["AllowOnly this time", "Always AllowDon't ask again for this"]);
    expect(radios[0]).toHaveAttribute("aria-checked", "true");
    // No loading state while the agent waits for the answer.
    expect(container.querySelector(".dishui-ai-loading")).toBeNull();

    fireEvent.click(radios[1]!);
    await act(async () => fireEvent.click(within(alert).getByRole("button", { name: "Always Allow" })));
    expect(ipc.respond).toHaveBeenLastCalledWith(task.id, 7, "a2");

    await act(async () => fireEvent.click(within(alert).getByRole("button", { name: "Reject" })));
    expect(ipc.respond).toHaveBeenLastCalledWith(task.id, 7, "r1");
  });

  it("cancels a request that offers no rejecting option", async () => {
    open([{ ...permission, options: [permission.options[0]!] }], "needsInput");
    await act(async () => {});
    await act(async () => fireEvent.click(screen.getByRole("button", { name: "Cancel" })));
    expect(ipc.respond).toHaveBeenLastCalledWith(task.id, 7, null);
  });

  it("Find in Conversation opens the collapsed thought holding the match", async () => {
    const { container } = open(conversation, "ready");
    await act(async () => {});
    // ⌘F (a workbench action) opens the find bar of the focused session.
    const { focusedSession } = await import("./sessionFocus");
    fireEvent.focus(container.querySelector('[tabindex="-1"]')!);
    act(() => focusedSession()?.openFind());
    const field = screen.getByLabelText("Find in Conversation");
    const header = container.querySelector(".dishui-ai-thinking__header")!;
    expect(header).toHaveAttribute("aria-expanded", "false");
    fireEvent.change(field, { target: { value: "needle" } });
    // Matches are collected on the next animation frame.
    await act(() => new Promise((r) => requestAnimationFrame(() => r(undefined))));
    fireEvent.keyDown(field, { key: "Enter" });
    expect(header).toHaveAttribute("aria-expanded", "true");
  });
});
