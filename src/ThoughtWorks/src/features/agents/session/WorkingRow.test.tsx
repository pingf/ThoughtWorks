import type { AgentEntry, AgentTask } from "@/bindings";
import { render, screen } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { WorkingRow } from "./WorkingRow";

const NOW = 1_750_000_000_000;

function makeTask(overrides: Partial<AgentTask> = {}): AgentTask {
  return {
    id: "task-1",
    title: "Test task",
    provider: "antigravity",
    status: "running",
    cwd: "/tmp/proj",
    projectRoot: "/tmp/proj",
    isolation: "local",
    branch: null,
    base: null,
    baseCommit: null,
    createdMs: NOW - 120_000,
    updatedMs: NOW - 60_000,
    model: null,
    config: [],
    commands: [],
    queue: [],
    mcpOverrides: {},
    usage: null,
    error: null,
    retry: null,
    background: [],
    stats: { compressions: 0 },
    ...overrides,
  };
}

describe("WorkingRow", () => {
  beforeEach(() => {
    vi.useFakeTimers();
    vi.setSystemTime(NOW);
  });

  afterEach(() => {
    vi.useRealTimers();
  });

  it("shows remote stall warning when thinking stream has been silent for >= 45s", () => {
    const entries: AgentEntry[] = [
      {
        type: "user",
        text: "Fix nova MCP",
        attachments: [],
        images: [],
        sentMs: NOW - 120_000,
        doneMs: null,
        steered: false,
      },
      { type: "thought", text: "Inspecting proxy...", startedMs: NOW - 75_000 },
    ];
    render(<WorkingRow task={makeTask()} entries={entries} subagent={null} />);
    expect(screen.getByText(/No response from remote model for 1m 15s/)).toBeTruthy();
  });

  it("shows active tool name and duration when a tool runs for >= 10s", () => {
    const entries: AgentEntry[] = [
      {
        type: "user",
        text: "Run tests",
        attachments: [],
        images: [],
        sentMs: NOW - 40_000,
        doneMs: null,
        steered: false,
      },
      {
        type: "tool",
        id: "t1",
        title: "cargo test -p ide-agent",
        kind: "execute",
        status: "running",
        locations: [],
        output: null,
        diffs: [],
        startedMs: NOW - 25_000,
        endedMs: null,
      },
    ];
    render(<WorkingRow task={makeTask()} entries={entries} subagent={null} />);
    expect(screen.getByText(/Running tool "cargo test -p ide-agent" \(25s\)/)).toBeTruthy();
  });

  it("renders retry reason inline alongside retry attempt", () => {
    const task = makeTask({
      retry: {
        attempt: 2,
        maxRetries: 5,
        retryAtMs: NOW + 4_000,
        error: 'Post "https://example.com/sse": EOF',
      },
    });
    render(<WorkingRow task={task} entries={[]} subagent={null} />);
    expect(screen.getByText(/API request failed, retrying in 4s \(attempt 2\/5\) · EOF/)).toBeTruthy();
  });
});
