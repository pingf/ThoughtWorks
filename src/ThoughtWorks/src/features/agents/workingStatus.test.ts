import type { AgentEntry } from "@/bindings";
import { describe, expect, it } from "vitest";
import {
  LONG_TOOL_MS,
  REMOTE_STALL_MS,
  activityOf,
  activitySignature,
  compactRetryError,
  diagnoseWorkingState,
  latestTurnTimestamp,
} from "./workingStatus";

const NOW = 1_750_000_000_000;

function toolEntry(overrides: Partial<Extract<AgentEntry, { type: "tool" }>> = {}): AgentEntry {
  return {
    type: "tool",
    id: "t1",
    title: "mcp_ThoughtWorks_read_file",
    kind: "read",
    status: "running",
    locations: [],
    output: null,
    diffs: [],
    startedMs: NOW - 2_000,
    endedMs: null,
    ...overrides,
  };
}

describe("workingStatus", () => {
  it("reports normal activity when updates are recent", () => {
    const turn: AgentEntry[] = [{ type: "thought", text: "Planning edits", startedMs: NOW - 5_000 }];
    expect(activityOf(turn)).toBe("thinking");
    expect(diagnoseWorkingState(turn, NOW - 5_000, NOW)).toEqual({
      kind: "normal",
      activity: "thinking",
    });
  });

  it("flags remote stream stall when silent past REMOTE_STALL_MS with no running tool", () => {
    const turn: AgentEntry[] = [
      toolEntry({ status: "completed", startedMs: NOW - 90_000, endedMs: NOW - 88_000 }),
      { type: "thought", text: "Inspecting proxy bypass...", startedMs: NOW - 85_000 },
    ];
    expect(diagnoseWorkingState(turn, NOW - REMOTE_STALL_MS - 5_000, NOW)).toEqual({
      kind: "remote_stalled",
      activity: "thinking",
      silentMs: REMOTE_STALL_MS + 5_000,
    });
  });

  it("distinguishes long-running local/MCP tools from remote model stalls", () => {
    const turn: AgentEntry[] = [
      toolEntry({
        title: "cargo test -p ide-host",
        kind: "execute",
        status: "running",
        startedMs: NOW - 90_000,
      }),
    ];
    expect(diagnoseWorkingState(turn, NOW - 90_000, NOW)).toEqual({
      kind: "tool_running",
      activity: "running",
      toolName: "cargo test -p ide-host",
      elapsedMs: 90_000,
    });

    // Short tool below LONG_TOOL_MS stays in normal state.
    const quick: AgentEntry[] = [toolEntry({ startedMs: NOW - (LONG_TOOL_MS - 1_000) })];
    expect(diagnoseWorkingState(quick, NOW - 5_000, NOW)).toEqual({
      kind: "normal",
      activity: "reading",
    });
  });

  it("detects long-running subagents", () => {
    const turn: AgentEntry[] = [
      {
        type: "subagent",
        id: "s1",
        title: "Explore ide-host MCP",
        description: "Researcher",
        status: "running",
        error: null,
        prompt: null,
        reply: null,
        tools: 2,
        activity: "search",
        startedMs: NOW - 30_000,
        endedMs: null,
        cancellable: true,
      },
    ];
    expect(diagnoseWorkingState(turn, NOW - 30_000, NOW)).toEqual({
      kind: "subagent_running",
      title: "Explore ide-host MCP",
      elapsedMs: 30_000,
    });
  });

  it("ignores synthetic epoch test timestamps in latestTurnTimestamp", () => {
    const turn: AgentEntry[] = [{ type: "thought", text: "ok", startedMs: 1000 }];
    expect(latestTurnTimestamp(turn, 0, NOW)).toBeNull();
    expect(latestTurnTimestamp([{ type: "thought", text: "ok", startedMs: NOW - 12_000 }], null, NOW)).toBe(
      NOW - 12_000,
    );
  });

  it("changes activitySignature whenever streaming text or tool output grows", () => {
    const a = activitySignature([{ type: "thought", text: "abc", startedMs: NOW }]);
    const b = activitySignature([{ type: "thought", text: "abcdef", startedMs: NOW }]);
    expect(a).not.toBe(b);
  });

  it("compacts verbose HTTP retry errors cleanly", () => {
    expect(
      compactRetryError(
        'API error (attempt 1): request failed: Post "https://daily-cloudcode-pa.googleapis.com/v1internal:streamGenerateContent?alt=sse": EOF',
      ),
    ).toBe("EOF");
    expect(compactRetryError("503 Service Unavailable")).toBe("503 Service Unavailable");
    expect(compactRetryError("")).toBeNull();
  });
});
