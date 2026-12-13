import { cleanup, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";
import type { AgentSwarm, SwarmPdcaRound, SwarmPdcaState } from "@/bindings";
import { SwarmOverview } from "./SwarmOverview";
import { SwarmPdcaReports } from "./SwarmPdcaReports";

const first: SwarmPdcaRound = {
  round: 1,
  startedMs: 1000,
  endedMs: 3000,
  elapsedMs: 2000,
  tokens: 20,
  tokensIncomplete: false,
  plan: "Build login",
  execution: "Added checks",
  verification: "2 tests passed",
  improvement: "Review login",
  conclusion: "Need logout",
  feedback: "Add logout",
  decision: "continue",
  exitReason: null,
  memoryId: "memory-1",
  memoryError: null,
};
const current: SwarmPdcaRound = {
  ...first,
  round: 2,
  startedMs: 3000,
  endedMs: null,
  elapsedMs: 500,
  plan: "",
  execution: "",
  verification: "",
  improvement: "",
  conclusion: "",
  feedback: "",
  decision: null,
  memoryId: null,
  tokens: 0,
};
const active: SwarmPdcaState = {
  config: { enabled: true, maxRounds: 2, maxHours: 2, maxTokens: 10_000_000 },
  phase: "plan",
  round: 2,
  startedMs: 1000,
  elapsedMs: 2500,
  tokens: 20,
  tokensIncomplete: false,
  exitReason: null,
  rounds: [first, current],
};

afterEach(cleanup);

describe("Swarm PDCA round reports", () => {
  it.each(["blackboard", "conductor"] as const)("includes history in the %s overview only when present", (mode) => {
    const base: AgentSwarm = {
      id: "group",
      title: "Sign in",
      coordinator: "c",
      projectRoot: "/repo",
      state: "running",
      createdMs: 1000,
      mode,
      head: 0,
      members: [],
    };
    const overview = (swarm: AgentSwarm) => (
      <SwarmOverview swarm={swarm} posts={[]} thread={null} onThread={vi.fn()} onJump={vi.fn()} />
    );
    const { rerender } = render(overview(base));
    expect(screen.queryByText("PDCA reports")).toBeNull();
    rerender(overview({ ...base, pdca: active }));
    expect(screen.getByRole("region", { name: "PDCA reports" })).toBeTruthy();
    expect(screen.getByRole("progressbar", { name: "Rounds" }).getAttribute("max")).toBe("2");
    expect(screen.getByRole("progressbar", { name: "Tokens" }).getAttribute("value")).toBe("20");
    expect(screen.getByRole("progressbar", { name: "Wall time" }).getAttribute("max")).toBe("7200000");
    expect(screen.getByRole("status").textContent).toBe("P · Plan");
    rerender(overview({ ...base, pdca: { ...active, config: { enabled: false, maxRounds: 2 } } }));
    expect(screen.getByRole("status").textContent).toBe("Disabled");
    expect(screen.getAllByRole("progressbar")).toHaveLength(1);
    fireEvent.click(screen.getByRole("button", { name: /Round 1/ }));
    for (const text of [
      "Build login",
      "Added checks",
      "2 tests passed",
      "Review login",
      "Need logout",
      "Add logout",
      "memory-1",
    ]) {
      expect(screen.getByText(text)).toBeTruthy();
    }
  });

  it("keeps incoming feedback and comparison open across updates, with no false deletions or automatic continuation", () => {
    const { container, rerender } = render(<SwarmPdcaReports state="running" pdca={active} />);
    const rows = screen.getAllByRole("button");
    expect(rows[0]!.textContent).toContain("Round 2");
    fireEvent.click(rows[0]!);
    expect(screen.getByText("Add logout")).toBeTruthy();
    fireEvent.click(screen.getByRole("checkbox", { name: "Compare with round 1" }));
    expect(screen.getByText(first.plan)).toBeTruthy();
    expect(container.querySelector("del")).toBeNull();
    const finished: SwarmPdcaRound = {
      ...first,
      round: 2,
      startedMs: 3000,
      endedMs: 5000,
      plan: "Build logout",
      improvement: "Review logout",
      exitReason: "maxRounds",
      memoryError: "Storage unavailable",
      memoryId: null,
    };
    rerender(
      <SwarmPdcaReports
        state="done"
        pdca={{ ...active, phase: "finished", exitReason: "maxRounds", rounds: [first, finished] }}
      />,
    );
    expect(screen.getByRole("status").textContent).toBe("Round limit reached");
    expect(screen.getByText("Coordinator requested another round", { selector: "strong" })).toBeTruthy();
    expect(container.querySelectorAll("del")).toHaveLength(2);
    expect(container.querySelectorAll("ins")).toHaveLength(2);
    expect(screen.getByText("Project memory write failed")).toBeTruthy();
    expect(screen.getByText("Storage unavailable")).toBeTruthy();
    expect(screen.getByText('swarm({"action":"pdca","round":2,"retryMemory":true})')).toBeTruthy();
  });

  it.each([
    ["P · Plan", {}],
    ["D · Execution", { plan: "Plan" }],
    ["C · Verification", { plan: "Plan", execution: "Done" }],
    ["A · Improvements", { plan: "Plan", execution: "Done", verification: "Passed" }],
  ] as const)("preserves the interrupted %s stage without claiming a decision or memory", (phase, submitted) => {
    const interrupted: SwarmPdcaRound = {
      ...current,
      ...submitted,
      exitReason: "maxTokens",
      endedMs: 3500,
      tokensIncomplete: true,
    };
    render(
      <SwarmPdcaReports
        state="done"
        pdca={{
          ...active,
          phase: "finished",
          exitReason: "maxTokens",
          tokensIncomplete: true,
          rounds: [first, interrupted],
        }}
      />,
    );
    expect(screen.getByRole("status").textContent).toBe("Token limit reached");
    expect(screen.getByText("Incomplete token count")).toBeTruthy();
    expect(screen.queryByText(/Missing usage/)).toBeNull();
    fireEvent.click(screen.getByText(`Interrupted during ${phase}`));
    expect(screen.queryByText("Conclusion")).toBeNull();
    expect(screen.queryByText(/project memory/i)).toBeNull();
  });

  it("preserves a missing clock reading without showing zero usage or the Unix epoch", () => {
    const missing = { ...current, startedMs: null, elapsedMs: null };
    render(<SwarmPdcaReports state="running" pdca={{ ...active, elapsedMs: null, rounds: [first, missing] }} />);
    expect(screen.getByText("— / 2h 00m")).toBeTruthy();
    expect(screen.queryByRole("progressbar", { name: "Wall time" })).toBeNull();
    const row = screen.getByRole("button", { name: /Round 2/ });
    expect(row.textContent).toContain("— · Tokens 0");
    fireEvent.click(row);
    expect(screen.getByText("—")).toBeTruthy();
  });

  it("warns when a running swarm relies on incomplete token usage alone", () => {
    render(
      <SwarmPdcaReports
        state="running"
        pdca={{ ...active, config: { enabled: true, maxTokens: 10_000_000 }, tokensIncomplete: true }}
      />,
    );
    expect(screen.getByText(/Missing usage/)).toBeTruthy();
  });

  it("retains long plain text and elapsed time when a time-only limit interrupts Do", () => {
    const plan = "<img>" + "实施".repeat(9997);
    const last: SwarmPdcaRound = { ...current, plan, elapsedMs: 7_198_000, endedMs: 7_201_000, exitReason: "maxHours" };
    const done: SwarmPdcaState = {
      ...active,
      config: { enabled: true, maxHours: 2 },
      phase: "finished",
      elapsedMs: 7_200_000,
      exitReason: "maxHours",
      rounds: [first, last],
    };
    const { container } = render(<SwarmPdcaReports state="done" pdca={done} />);
    expect(screen.getByRole("status").textContent).toBe("Time limit reached");
    expect(screen.getAllByRole("progressbar")).toHaveLength(1);
    fireEvent.click(screen.getByRole("button", { name: /Round 2/ }));
    expect(screen.getByText(plan)).toBeTruthy();
    expect(container.querySelector("img")).toBeNull();
  });

  it("distinguishes an unchanged plan, missing memory confirmation, and a successful retry", () => {
    const finish: SwarmPdcaRound = {
      ...first,
      round: 2,
      decision: "finish",
      exitReason: "completed",
      memoryId: null,
      feedback: "",
    };
    const done: SwarmPdcaState = { ...active, phase: "finished", exitReason: "completed", rounds: [first, finish] };
    const { rerender } = render(<SwarmPdcaReports state="done" pdca={done} />);
    fireEvent.click(screen.getByRole("button", { name: /Round 2/ }));
    fireEvent.click(screen.getByRole("checkbox"));
    expect(screen.getAllByText("No changes")).toHaveLength(2);
    expect(screen.getByText("Coordinator chose to finish")).toBeTruthy();
    expect(screen.getByText("Project memory unconfirmed")).toBeTruthy();
    rerender(
      <SwarmPdcaReports state="done" pdca={{ ...done, rounds: [first, { ...finish, memoryId: "retry-key" }] }} />,
    );
    expect(screen.getByText("retry-key")).toBeTruthy();
    expect(screen.queryByText(/retryMemory/)).toBeNull();
  });
});
