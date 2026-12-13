import { useRef } from "react";
import userEvent from "@testing-library/user-event";
import { act, cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import type { AgentSwarm, AgentTask, SwarmMode } from "@/bindings";
import { useFormFactor } from "@/platform/formFactor";
import { HomeEditor } from "./HomeEditor";
import { SessionComposer } from "./session/SessionComposer";
import { HOME, startTask, updateComposer, updateDraft, useAgents } from "./store";
import { resetSwarms, setDraftSwarmPdca, useSwarms } from "./swarm";

const ipc = vi.hoisted(() => ({ create: vi.fn(), change: vi.fn(), notify: vi.fn() }));
vi.mock("@/platform/ipc", async (original) => {
  const api = await original<typeof import("@/platform/ipc")>();
  return { ...api, commands: { ...api.commands, agentCreate: ipc.create, agentSetSwarm: ipc.change } };
});
vi.mock("@/workbench/contributions", async (original) => ({
  ...(await original<typeof import("@/workbench/contributions")>()),
  editorService: () => ({ closeInput: () => false }),
  notifications: () => ({ notify: ipc.notify }),
}));

const task: AgentTask = {
  id: "lead",
  title: "Review",
  isolation: "local",
  model: null,
  cwd: "/project",
  branch: null,
  base: null,
  baseCommit: null,
  error: null,
  createdMs: 0,
  updatedMs: 0,
  usage: null,
  provider: "codex",
  status: "ready",
  config: [],
  commands: [],
  queue: [],
  swarm: { swarmId: "team", member: "coordinator" },
};

function Session({ current = task }: { current?: AgentTask }) {
  const root = useRef<HTMLDivElement>(null);
  return (
    <div ref={root}>
      <SessionComposer
        task={current}
        focusRequest={0}
        focusRoot={root}
        entries={[]}
        changes={[]}
        commits={[]}
        onOpenChanges={vi.fn()}
        onOpenSubagent={vi.fn()}
      />
    </div>
  );
}

function loadTeam(mode: SwarmMode, finished = false) {
  const team: AgentSwarm = {
    id: "team",
    title: "Review",
    coordinator: task.id,
    projectRoot: null,
    createdMs: 0,
    head: 0,
    members: [
      { name: "coordinator", task: task.id, provider: task.provider },
      { name: "worker", task: "worker", provider: task.provider },
    ],
    state: finished ? "done" : "running",
    mode,
    pdca: {
      phase: finished ? "finished" : "plan",
      config: { enabled: true, maxHours: 5 },
      startedMs: 0,
      round: 1,
      elapsedMs: 0,
      tokens: 0,
      tokensIncomplete: false,
      exitReason: finished ? "completed" : null,
      rounds: [],
    },
  };
  useSwarms.setState({ swarms: new Map([[team.id, team]]) });
}

const checkbox = () => screen.getByRole("checkbox", { name: "PDCA" });
const select = (name: string) => screen.getByRole("combobox", { name });
function choose(label: string, name: string, expected?: string[]) {
  fireEvent.click(select(label));
  if (expected)
    expect(screen.getAllByRole("option").map((o) => o.textContent?.trim())).toEqual(["No limit", ...expected]);
  fireEvent.click(screen.getByRole("option", { name }));
}
function onPhone() {
  useFormFactor.setState({ formFactor: "phone", touch: true });
}
function openPhoneSettings() {
  fireEvent.click(screen.getByRole("button", { name: /^Agent settings/ }));
}

beforeEach(() => {
  resetSwarms();
  vi.resetAllMocks();
  ipc.create.mockResolvedValue({ status: "ok", data: task });
  ipc.change.mockResolvedValue({ status: "ok", data: task });
  useAgents.setState({
    loaded: true,
    tasks: new Map([[task.id, task]]),
    providers: [{ id: "codex", installed: true, name: "Codex", config: [], source: { kind: "builtin" } } as never],
    draft: { provider: "codex", config: {}, isolation: "local", base: null },
    composers: new Map(),
  });
  updateComposer(HOME, { text: "Review the project" });
});
afterEach(() => {
  cleanup();
  resetSwarms();
  useFormFactor.setState({ formFactor: "desktop", touch: false });
});

it("keeps valid combined limits across mode changes and sends raw token counts once", async () => {
  render(<HomeEditor />);
  expect(screen.queryByRole("checkbox", { name: "PDCA" })).toBeNull();
  fireEvent.click(screen.getByTestId("swarm-toggle"));
  expect(checkbox()).not.toBeChecked();
  fireEvent.click(checkbox());
  expect(select("Maximum rounds")).toHaveTextContent("3");
  choose("Maximum rounds", "No limit", ["1", "2", "3", "4", "5", "6", "7", "8"]);
  expect(screen.getByRole("alert")).toHaveTextContent("Set another limit");
  expect(select("Maximum rounds")).toHaveTextContent("3");
  choose("Total tokens", "300M", ["10M", "50M", "100M", "300M", "500M"]);
  expect(screen.queryByRole("alert")).toBeNull();
  choose("Elapsed time (hours)", "18", ["2", "3", "5", "6", "8", "12", "18", "24"]);
  choose("Maximum rounds", "8");
  fireEvent.keyDown(document, { key: "Escape" });
  expect(screen.queryByRole("dialog", { name: "PDCA limits" })).toBeNull();
  choose("Swarm mode", "Conductor");
  expect(checkbox()).toBeChecked();
  await act(() => startTask());
  expect(ipc.create).toHaveBeenCalledWith(
    expect.objectContaining({
      swarm: true,
      swarmMode: "conductor",
      swarmPdca: { enabled: true, maxRounds: 8, maxTokens: 300_000_000, maxHours: 18 },
    }),
  );
  expect(useSwarms.getState().draftPdca).toBeNull();
  expect(screen.queryByRole("checkbox", { name: "PDCA" })).toBeNull();
});

it("supports a single limit on phone for a typed /swarm and keeps it on failed creation", async () => {
  onPhone();
  updateComposer(HOME, { text: "/swarm Review" });
  render(<HomeEditor />);
  openPhoneSettings();
  choose("Swarm mode", "Conductor");
  choose("Swarm mode", "Blackboard");
  fireEvent.click(checkbox());
  choose("Elapsed time (hours)", "2");
  choose("Maximum rounds", "No limit");
  ipc.create.mockRejectedValueOnce(new Error("offline"));
  await expect(startTask()).rejects.toThrow("offline");
  expect(checkbox()).toBeChecked();
  await act(() => startTask());
  expect(ipc.create).toHaveBeenLastCalledWith(
    expect.objectContaining({
      swarm: true,
      swarmMode: "blackboard",
      swarmPdca: { enabled: true, maxRounds: null, maxHours: 2 },
    }),
  );
});

it("warns when missing usage data can delay a token-only stop and forgets settings when Swarm is turned off", () => {
  updateDraft({ swarm: true });
  render(<HomeEditor />);
  fireEvent.click(checkbox());
  choose("Total tokens", "50M");
  choose("Maximum rounds", "No limit");
  expect(screen.getByText(/Missing usage can delay/)).toHaveAttribute("role", "status");
  fireEvent.keyDown(document, { key: "Escape" });
  fireEvent.click(screen.getByTestId("swarm-toggle"));
  expect(useSwarms.getState().draftPdca).toBeNull();
});

it.each([false, true])("omits PDCA on ordinary tasks or when unchecked (swarm %s)", async (swarm) => {
  updateDraft({ swarm });
  setDraftSwarmPdca(swarm ? { enabled: false } : { enabled: true, maxRounds: 3 });
  await startTask();
  expect(ipc.create.mock.calls[0]![0]).not.toHaveProperty("swarmPdca");
});

it.each(["blackboard", "conductor"] as const)(
  "updates an existing %s swarm independently of draft and mode",
  async (mode) => {
    const phone = mode === "conductor";
    if (phone) onPhone();
    setDraftSwarmPdca({ enabled: true, maxRounds: 1 });
    loadTeam(mode);
    render(<Session />);
    if (phone) openPhoneSettings();
    else fireEvent.click(screen.getByRole("button", { name: "PDCA limits" }));
    expect(select("Maximum rounds")).toHaveTextContent("No limit");
    expect(select("Elapsed time (hours)")).toHaveTextContent("5");
    choose("Total tokens", "10M");
    expect(ipc.change).toHaveBeenCalledWith("lead", true, null, { enabled: true, maxHours: 5, maxTokens: 10_000_000 });
    await waitFor(() => expect(checkbox()).toBeEnabled());
    if (!phone) fireEvent.keyDown(document, { key: "Escape" });
    const next = mode === "blackboard" ? "conductor" : "blackboard";
    choose("Swarm mode", next === "conductor" ? "Conductor" : "Blackboard");
    expect(ipc.change).toHaveBeenLastCalledWith("lead", true, next, null);
    await waitFor(() => expect(checkbox()).toBeEnabled());
    ipc.change.mockRejectedValueOnce(new Error("write failed"));
    fireEvent.click(checkbox());
    expect(ipc.change).toHaveBeenLastCalledWith("lead", true, null, { enabled: false });
    await waitFor(() =>
      expect(ipc.notify).toHaveBeenCalledWith(expect.objectContaining({ level: "error", body: "Error: write failed" })),
    );
    expect(checkbox()).toBeChecked();
    expect(useSwarms.getState().draftPdca).toEqual({ enabled: true, maxRounds: 1 });
  },
);

it("enables an older swarm by keyboard and waits for the server snapshot before showing limits", async () => {
  const user = userEvent.setup();
  loadTeam("blackboard");
  const team = useSwarms.getState().swarms.get("team")!;
  const legacy = { ...team };
  delete legacy.pdca;
  useSwarms.setState({ swarms: new Map([[team.id, legacy]]) });
  render(<Session />);
  expect(checkbox()).not.toBeChecked();
  checkbox().focus();
  await user.keyboard(" ");
  expect(ipc.change).toHaveBeenCalledWith("lead", true, null, { enabled: true, maxRounds: 3 });
  expect(checkbox()).not.toBeChecked();
  act(() => {
    const updated = { ...team, pdca: { ...team.pdca!, config: { enabled: true, maxRounds: 3 } } };
    useSwarms.setState({ swarms: new Map([[updated.id, updated]]) });
  });
  expect(checkbox()).toBeChecked();
  expect(select("Maximum rounds")).toHaveTextContent("3");
  await user.keyboard("{Escape}");
  expect(screen.queryByRole("dialog", { name: "PDCA limits" })).toBeNull();
});

it("keeps completed runs read-only and hides controls for workers", () => {
  loadTeam("blackboard", true);
  const { rerender } = render(<Session />);
  expect(checkbox()).toBeDisabled();
  fireEvent.click(screen.getByRole("button", { name: "PDCA limits" }));
  expect(select("Maximum rounds")).toHaveAttribute("aria-disabled", "true");
  rerender(<Session current={{ ...task, swarm: { swarmId: "team", member: "worker" } }} />);
  expect(screen.queryByRole("checkbox", { name: "PDCA" })).toBeNull();
});

it.each(["blank", "planned", "interrupted"])("protects %s PDCA history before the first worker joins", (state) => {
  const interrupted = state === "interrupted";
  if (interrupted) onPhone();
  loadTeam("conductor", interrupted);
  const team = structuredClone(useSwarms.getState().swarms.get("team")!);
  const pdca = team.pdca!;
  team.members = team.members.slice(0, 1);
  if (interrupted) pdca.exitReason = "maxHours";
  if (state === "planned") pdca.phase = "do";
  pdca.rounds = [
    {
      round: 1,
      startedMs: 0,
      endedMs: interrupted ? 100 : null,
      elapsedMs: 100,
      tokens: 0,
      tokensIncomplete: false,
      plan: state === "planned" ? "Review" : "",
      execution: "",
      verification: "",
      improvement: "",
      conclusion: "",
      feedback: "",
      decision: null,
      exitReason: interrupted ? "maxHours" : null,
      memoryId: null,
      memoryError: null,
    },
  ];
  useSwarms.setState({ swarms: new Map([[team.id, team]]) });
  render(<Session />);
  if (interrupted) {
    openPhoneSettings();
    expect(select("Swarm")).toHaveAttribute("aria-disabled", "true");
  } else if (state === "planned") {
    expect(screen.getByTestId("swarm-toggle")).toBeDisabled();
    expect(checkbox()).toBeEnabled();
  } else {
    expect(screen.getByTestId("swarm-toggle")).toBeEnabled();
  }
});
