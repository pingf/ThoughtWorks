import { act, fireEvent, render, screen } from "@testing-library/react";
import { beforeEach, expect, it, vi } from "vitest";
import type { AgentTask } from "@/bindings";
import { WikiReplyActions } from "./WikiReplyActions";

const mocks = vi.hoisted(() => ({
  save: vi.fn(), apply: vi.fn(), prompt: vi.fn(), pick: vi.fn(), notify: vi.fn(),
  project: { trusted: true },
  workflow: { operation: "query", space: "global", opId: "query-op", query: "Question" },
}));
vi.mock("../knowledge/agentWorkflows", () => ({
  workflowFromEntries: () => mocks.workflow,
  saveWikiAnswer: mocks.save,
  applyWikiSuggestion: mocks.apply,
  lintSuggestions: () => [
    { id: "first", title: "First fix", description: "Fix [[A]]." },
    { id: "second", title: "Second fix", description: "Fix [[B]]." },
  ],
}));
vi.mock("./store", () => ({ useAgents: (select: (state: { entries: Map<string, never[]> }) => unknown) => select({ entries: new Map() }) }));
vi.mock("@/platform/project", () => ({
  useProject: Object.assign((select: (state: { project: { trusted: boolean } }) => unknown) => select({ project: mocks.project }), {
    getState: () => ({ project: mocks.project }),
  }),
}));
vi.mock("@/workbench/inputDialogs", () => ({ promptInput: mocks.prompt, pickItems: mocks.pick }));
vi.mock("@/workbench/contributions", () => ({ notifications: () => ({ notify: mocks.notify }) }));

const task = { id: "task", title: "Wiki task", status: "ready" } as AgentTask;
beforeEach(() => {
  vi.clearAllMocks();
  mocks.project = { trusted: true };
  mocks.workflow.operation = "query";
  mocks.prompt.mockResolvedValue("Answer title");
  mocks.save.mockResolvedValue(undefined);
  mocks.apply.mockResolvedValue(undefined);
});

it("offers an answer save again after a failure and keeps the exact cited Markdown", async () => {
  mocks.save.mockRejectedValueOnce(new Error("Stale operation"));
  render(<WikiReplyActions task={task} text="Answer from [[Evidence]]" />);
  await act(async () => fireEvent.click(screen.getByRole("button", { name: "Save as Wiki Answer" })));
  expect(mocks.notify).toHaveBeenCalledWith(expect.objectContaining({ level: "error" }));
  expect(screen.getByRole("button", { name: "Save as Wiki Answer" })).toBeEnabled();
  await act(async () => fireEvent.click(screen.getByRole("button", { name: "Save as Wiki Answer" })));
  expect(mocks.save).toHaveBeenLastCalledWith(mocks.workflow, "Answer from [[Evidence]]", "Answer title");
  expect(screen.getByRole("button", { name: "Saved as Wiki Answer" })).toBeDisabled();
});

it("applies the chosen suggestion alone", async () => {
  mocks.workflow.operation = "lint";
  mocks.pick.mockResolvedValue(["second"]);
  render(<WikiReplyActions task={task} text="Suggestions" />);
  await act(async () => fireEvent.click(screen.getByRole("button", { name: "Apply Wiki Suggestion" })));
  expect(mocks.pick).toHaveBeenCalledWith(expect.objectContaining({ multiple: false }));
  expect(mocks.apply).toHaveBeenCalledExactlyOnceWith(mocks.workflow, { id: "second", title: "Second fix", description: "Fix [[B]]." });
});

it("blocks answer writes if the project changes while the title dialog is open", async () => {
  mocks.prompt.mockImplementationOnce(async () => {
    mocks.project = { trusted: true };
    return "Answer title";
  });
  render(<WikiReplyActions task={task} text="Private answer" />);
  await act(async () => fireEvent.click(screen.getByRole("button", { name: "Save as Wiki Answer" })));
  expect(mocks.save).not.toHaveBeenCalled();
  expect(mocks.notify).toHaveBeenCalledWith(expect.objectContaining({ level: "error" }));
});
