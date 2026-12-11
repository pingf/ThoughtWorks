import type { AgentEntry } from "@/bindings";
import { describe, expect, it } from "vitest";
import {
  buildAgentExecutionTraceModel,
  buildAgentKnowledgeChainModel,
  classifyKnowledgeTool,
  extractSessionKnowledge,
  outcomeNodeId,
  turnNodeId,
} from "./knowledgeTrace";

function toolEntry(
  id: string,
  title: string,
  output: string,
  kind: "search" | "read" | "edit" | "other" = "search",
): Extract<AgentEntry, { type: "tool" }> {
  return {
    type: "tool",
    id,
    title,
    kind,
    status: "completed",
    output,
    command: null,
    locations: [],
    diffs: [],
    images: [],
    startedMs: null,
    endedMs: null,
  };
}

describe("knowledgeTrace", () => {
  it("classifies MCP and native Memory/Wiki tools across agent providers", () => {
    expect(
      classifyKnowledgeTool(toolEntry("t1", "mcp__thoughtworks__memory_search", "{}")),
    ).toMatchObject({ domain: "memory", op: "memory_search", mode: "read", autoRecall: false });

    expect(
      classifyKnowledgeTool(toolEntry("ta-recall-1", "memory_search(auto recall · strategic)", "{}")),
    ).toMatchObject({ domain: "memory", op: "memory_search", mode: "read", autoRecall: true });

    expect(
      classifyKnowledgeTool(toolEntry("t2", "thoughtworks:wiki_read(page: Architecture)", "{}")),
    ).toMatchObject({ domain: "wiki", op: "wiki_read", mode: "read" });

    expect(
      classifyKnowledgeTool(toolEntry("t3", "mcp_ThoughtWorks_wiki_write", "{}")),
    ).toMatchObject({ domain: "wiki", op: "wiki_write", mode: "write" });

    expect(classifyKnowledgeTool(toolEntry("t4", "read_file(src/main.rs)", ""))).toBeNull();
  });

  it("extracts per-turn Memory & Wiki provenance and builds a 4-column InferenceChain", () => {
    const entries: AgentEntry[] = [
      {
        type: "user",
        text: "Design the memory tier architecture",
        attachments: [],
        images: [],
        steered: false,
        sentMs: 1000,
        doneMs: 5000,
      },
      toolEntry(
        "ta-recall-abc",
        "memory_search(auto recall · strategic)",
        JSON.stringify({
          autoRecall: true,
          intent: "strategic",
          weightL1: 0.85,
          weightL2: 1.25,
          weightL3: 1.55,
          items: [
            {
              key: "tiered-memory-principle",
              tier: "l3",
              confidence: 0.94,
              evidenceCount: 5,
              projectKey: "proj-a",
              projectName: "ThoughtWorks",
              content: "Separate L1 surface facts from L3 anti-overfitting principles.",
              tags: ["architecture", "memory"],
              sourceRefs: [{ kind: "wiki", id: "p-arch", title: "Memory Architecture" }],
            },
          ],
        }),
      ),
      toolEntry(
        "call-wiki-1",
        "mcp__thoughtworks__wiki_search",
        JSON.stringify([
          {
            pageId: "p-arch",
            title: "Memory Architecture",
            kind: "overview",
            spaceId: "project",
            snippet: "Dedicated DuckDB storage for cross-window L1/L2/L3 memories.",
          },
        ]),
      ),
      {
        type: "agent",
        text: "Based on the L3 principle and Memory Architecture wiki page, we use DuckDB.",
      },
      {
        type: "user",
        text: "Fix typo in README",
        attachments: [],
        images: [],
        steered: false,
        sentMs: 6000,
        doneMs: 8000,
      },
      {
        type: "agent",
        text: "Fixed the typo in README.md.",
      },
    ];

    const trace = extractSessionKnowledge(entries);
    expect(trace.hasAny).toBe(true);
    expect(trace.memories).toHaveLength(1);
    expect(trace.wikiPages).toHaveLength(1);
    expect(trace.memoryCallCount).toBe(1);
    expect(trace.wikiCallCount).toBe(1);

    const turn0 = trace.byTurn.get(0);
    expect(turn0?.hasAutoRecall).toBe(true);
    expect(turn0?.intent).toBe("strategic");
    expect(turn0?.memories[0]?.tier).toBe("l3");
    expect(turn0?.wikiPages[0]?.title).toBe("Memory Architecture");

    const turn1 = trace.byTurn.get(1);
    expect(turn1?.memories).toHaveLength(0);
    expect(turn1?.wikiPages).toHaveLength(0);

    expect(trace.byToolId.get("ta-recall-abc")?.domain).toBe("memory");
    expect(trace.byToolId.get("call-wiki-1")?.domain).toBe("wiki");

    const model = buildAgentKnowledgeChainModel(null, entries);
    expect(model.columns.map((c) => c.id)).toEqual(["turns", "memory", "wiki", "outcomes"]);
    expect(model.nodes.some((n) => n.id === turnNodeId(0))).toBe(true);
    expect(model.nodes.some((n) => n.id === outcomeNodeId(0))).toBe(true);
    // Memory -> Wiki citation link should be created
    const memId = trace.memories[0]!.nodeId;
    const wikiId = trace.wikiPages[0]!.nodeId;
    expect(model.edges.some((e) => e.from === memId && e.to === wikiId && e.label === "cites")).toBe(true);
    // Turn 1 had no lookups, so direct Turn 1 -> Outcome 1 edge connects them cleanly
    expect(model.edges.some((e) => e.from === turnNodeId(1) && e.to === outcomeNodeId(1))).toBe(true);
  });

  it("handles ThoughtEngine wiki_search `{ hits }` and Markdown wiki_index output", () => {
    const entries: AgentEntry[] = [
      {
        type: "user",
        text: "Check project wiki",
        attachments: [],
        images: [],
        steered: false,
        sentMs: 1000,
        doneMs: 2000,
      },
      toolEntry(
        "ta-w1",
        "wiki_search({\"q\":\"physics\"})",
        JSON.stringify({
          space: "project",
          query: "physics",
          hits: [{ pageId: "w-phys", title: "Ground Physics", kind: "concept", snippet: "Floor collider at y=0.15m" }],
        }),
      ),
      toolEntry(
        "ta-w2",
        "wiki_index",
        "# Index\n- [[Ground Physics]] — floor collision\n- [[Vehicle IK]] — steering hand pose",
        "read",
      ),
      {
        type: "agent",
        text: "Reviewed Ground Physics and Vehicle IK.",
      },
    ];

    const trace = extractSessionKnowledge(entries);
    expect(trace.wikiPages.map((w) => w.title)).toContain("Ground Physics");
    expect(trace.wikiPages.map((w) => w.title)).toContain("Vehicle IK");
  });

  it("recovers intact memories, intent, and tierWeights from middle-truncated MCP output and summarized titles", () => {
    const truncatedOutput = [
      "The tool's output was truncated due to being too long.",
      '{"intent":"strategic","memories":[{"author":"thought-reverie","confidence":0.91,"content":"Tiered DuckDB memory architecture.","evidenceCount":3,"generalizability":"All memory crates","key":"thought_reverie_tiered_memory_architecture","origin":"auto","parentRefs":[{"key":"qa_shared_memory_duckdb_migration","projectKey":"p1","relation":"distilled_from","tier":"l1","weight":0.75}],"projectKey":"p1","projectName":"ThoughtWorks","sourceRefs":[],"tags":["reverie","l2"],"tier":"l2"},{"author":"thought-reverie","key":"cut_off_item","content":"partial...',
      "<truncated 6485 of 16375 bytes from the middle of the output>",
      '...broken tail"},{"author":"thought-reverie","confidence":0.75,"content":"Migrated to memory.duckdb.","evidenceCount":1,"key":"qa_shared_memory_duckdb_migration","origin":"auto","parentRefs":[],"projectKey":"p1","projectName":"ThoughtWorks","sourceRefs":[],"tags":["l1"],"tier":"l1"}],"tierWeights":{"l1":0.85,"l2":1.25,"l3":1.55}}',
    ].join("\n");

    const entries: AgentEntry[] = [
      {
        type: "user",
        text: "What memory calls were used?",
        attachments: [],
        images: [],
        steered: false,
        sentMs: 1000,
        doneMs: 2000,
      },
      // Humanized toolSummary title (does not literally contain "memory_search")
      toolEntry("call-trunc-1", "Search shared memory for architecture", truncatedOutput),
      {
        type: "agent",
        text: "Found tiered memory architecture and DuckDB migration memories.",
      },
    ];

    const trace = extractSessionKnowledge(entries);
    expect(trace.memoryCallCount).toBe(1);
    expect(trace.memories.map((m) => m.key)).toEqual([
      "thought_reverie_tiered_memory_architecture",
      "qa_shared_memory_duckdb_migration",
    ]);
    expect(trace.memories[0]?.tier).toBe("l2");
    expect(trace.memories[0]?.parentKeys).toEqual(["qa_shared_memory_duckdb_migration"]);
    expect(trace.byTurn.get(0)?.intent).toBe("strategic");
    expect(trace.byTurn.get(0)?.weights).toEqual({ l1: 0.85, l2: 1.25, l3: 1.55 });
  });

  it("extracts unified pre-turn auto-recalled Memory and LLM Wiki entries for any agent", () => {
    const entries: AgentEntry[] = [
      {
        type: "user",
        text: "How does SQLAlchemy connect in FastAPI?",
        attachments: [],
        images: [],
        steered: false,
        sentMs: 1000,
        doneMs: null,
      },
      toolEntry(
        "tw-recall-mem-abc",
        "memory_search(auto recall · balanced)",
        JSON.stringify({
          autoRecall: true,
          intent: "balanced",
          weightL1: 1.0,
          weightL2: 1.15,
          weightL3: 1.0,
          items: [
            {
              key: "qa_fastapi_sqlalchemy_session",
              tier: "l2",
              content: "Yield AsyncSession per request.",
              projectKey: "__global__",
              projectName: "Global",
              confidence: 0.9,
              evidenceCount: 3,
              tags: ["fastapi", "sqlalchemy"],
            },
          ],
        }),
      ),
      toolEntry(
        "tw-recall-wiki-def",
        "wiki_search(auto recall)",
        JSON.stringify({
          autoRecall: true,
          hits: [
            {
              pageId: "p-db",
              title: "Database Layer",
              kind: "overview",
              space: "project:api",
              snippet: "Async SQLAlchemy engine setup.",
              score: 0.88,
            },
          ],
        }),
      ),
    ];

    const trace = extractSessionKnowledge(entries);
    expect(trace.memoryCallCount).toBe(1);
    expect(trace.wikiCallCount).toBe(1);
    expect(trace.memories[0]?.autoRecalled).toBe(true);
    expect(trace.wikiPages[0]?.autoRecalled).toBe(true);
    expect(trace.byTurn.get(0)?.hasAutoRecall).toBe(true);
    expect(trace.byTurn.get(0)?.replyRowIndex).toBeNull();
    expect(trace.byToolId.get("tw-recall-wiki-def")?.autoRecall).toBe(true);
  });

  it("builds chronological ExecutionTrace preserving exact order across Memory, Tools, Wiki, and Reply", () => {
    const entries: AgentEntry[] = [
      {
        type: "user",
        text: "Audit the project and summarize findings",
        attachments: [],
        images: [],
        steered: false,
        sentMs: 1000,
        doneMs: 9000,
      },
      {
        ...toolEntry(
          "mem-1",
          "memory_search(auto recall · strategic)",
          JSON.stringify({
            autoRecall: true,
            items: [
              {
                key: "vite_react_three_wasm_bundle",
                tier: "l2",
                confidence: 0.9,
                evidenceCount: 2,
                projectKey: "demo",
                content: "Keep wasm assets externalized.",
              },
            ],
          }),
        ),
        startedMs: 1100,
        endedMs: 1220,
      },
      {
        ...toolEntry("read-1", "read_file /repo/package.json", "{}", "read"),
        locations: ["/repo/package.json"],
        startedMs: 1300,
        endedMs: 1380,
      },
      {
        ...toolEntry("read-2", "read_file /repo/vite.config.ts", "{}", "read"),
        locations: ["/repo/vite.config.ts"],
        startedMs: 1400,
        endedMs: 1490,
      },
      {
        ...toolEntry(
          "wiki-1",
          "mcp__thoughtworks__wiki_read",
          JSON.stringify({
            id: "w-arch",
            spaceId: "project",
            title: "Architecture Guide",
            kind: "overview",
            summary: "Core module boundaries.",
          }),
          "read",
        ),
        startedMs: 1600,
        endedMs: 1750,
      },
      {
        type: "tool",
        id: "exec-1",
        title: "cd /repo && npm run build",
        command: "cd /repo && npm run build",
        kind: "execute",
        status: "completed",
        output: "Build succeeded",
        locations: [],
        diffs: [],
        images: [],
        startedMs: 2000,
        endedMs: 3200,
      },
      {
        type: "agent",
        text: "Audit complete with 3 improvement recommendations.",
      },
    ];

    const trace = extractSessionKnowledge(entries);
    const exec = buildAgentExecutionTraceModel(null, entries, trace);

    expect(exec.lanes.map((l) => l.id)).toEqual(["conversation", "memory", "wiki", "tools"]);
    expect(exec.steps.map((s) => `${s.order}:${s.laneId}`)).toEqual([
      "1:conversation",
      "2:memory",
      "3:tools",
      "4:tools",
      "5:wiki",
      "6:tools",
      "7:conversation",
    ]);
    expect(exec.memoryStepCount).toBe(1);
    expect(exec.wikiStepCount).toBe(1);
    expect(exec.regularToolCount).toBe(3);
    expect(exec.steps[2]?.foldable).toBe(true);
    expect(exec.steps[2]?.foldKey).toBe("tool:read");
    expect(exec.steps[3]?.foldKey).toBe("tool:read");
    expect(exec.steps[5]?.title).toBe("npm run build");
    expect(exec.stepIdByKnowledgeNodeId.get(trace.memories[0]!.nodeId)).toBe(exec.steps[1]!.id);
    expect(exec.stepIdByKnowledgeNodeId.get(trace.wikiPages[0]!.nodeId)).toBe(exec.steps[4]!.id);
  });
});
