import { describe, expect, it } from "vitest";
import type { AgentSwarm, AgentTask, ReturnValidationResult, SwarmMember, SwarmPost } from "@/bindings";
import type { SwarmMode } from "./swarm";
import type { SwarmPostKind } from "./swarmBoard";
import { FLOW_NODE_HEIGHT, FLOW_NODE_WIDTH, layoutSwarmFlow } from "./swarmFlowLayout";

type ExtSwarm = AgentSwarm & { mode?: SwarmMode };
type ExtMember = SwarmMember & { window?: string | null; projectName?: string | null };
type ExtPost = SwarmPost & { kind?: SwarmPostKind | null; validation?: ReturnValidationResult | null };

function makeMember(name: string, patch: Partial<ExtMember> = {}): ExtMember {
  return {
    name,
    task: `task-${name}`,
    provider: "claude",
    briefSeq: name === "coordinator" ? null : 1,
    ...patch,
  };
}

function makeSwarm(members: ExtMember[], patch: Partial<ExtSwarm> = {}): ExtSwarm {
  return {
    id: "s1",
    title: "Refactor parser",
    coordinator: "task-coordinator",
    projectRoot: "/repo",
    state: "running",
    createdMs: 1000,
    head: 5,
    members,
    ...patch,
  };
}

function makePost(seq: number, author: string, mentions: string[], text: string, patch: Partial<ExtPost> = {}): ExtPost {
  return {
    seq,
    author,
    mentions,
    text,
    timeMs: seq * 1000,
    ...patch,
  };
}

function makeTask(id: string, status: AgentTask["status"], model?: string): AgentTask {
  return { id, status, model: model ?? null } as AgentTask;
}

describe("layoutSwarmFlow", () => {
  it("places coordinator centered at depth 0, workers at depth 1, and helpers under their parent at depth 2", () => {
    const swarm = makeSwarm([
      makeMember("coordinator"),
      makeMember("backend", { provider: "codex", model: "gpt-5" }),
      makeMember("frontend", { provider: "claude", model: "sonnet" }),
      makeMember("db-helper", { parent: "backend", provider: "codex" }),
      makeMember("cache-helper", { parent: "backend", provider: "gemini" }),
    ]);

    const layout = layoutSwarmFlow(swarm, []);
    const byName = new Map(layout.nodes.map((n) => [n.name, n]));

    const coord = byName.get("coordinator")!;
    const backend = byName.get("backend")!;
    const frontend = byName.get("frontend")!;
    const dbHelper = byName.get("db-helper")!;
    const cacheHelper = byName.get("cache-helper")!;

    expect(coord.depth).toBe(0);
    expect(backend.depth).toBe(1);
    expect(frontend.depth).toBe(1);
    expect(dbHelper.depth).toBe(2);
    expect(cacheHelper.depth).toBe(2);

    // Top-down vertical layering.
    expect(coord.y).toBeLessThan(backend.y);
    expect(backend.y).toBe(frontend.y);
    expect(backend.y).toBeLessThan(dbHelper.y);
    expect(dbHelper.y).toBe(cacheHelper.y);

    // Backend sits centered directly above its two helpers.
    const helperCenter = (dbHelper.x + cacheHelper.x + FLOW_NODE_WIDTH) / 2;
    expect(backend.x + FLOW_NODE_WIDTH / 2).toBeCloseTo(helperCenter, 5);

    // Coordinator sits centered above the whole team span.
    const minChildX = Math.min(dbHelper.x, frontend.x);
    const maxChildX = Math.max(cacheHelper.x, frontend.x) + FLOW_NODE_WIDTH;
    expect(coord.x + FLOW_NODE_WIDTH / 2).toBeCloseTo((minChildX + maxChildX) / 2, 5);

    // Hierarchy edges match parent -> child pairs in deterministic pre-order traversal.
    expect(layout.hierarchyEdges.map((e) => `${e.from}->${e.to}`)).toEqual([
      "coordinator->backend",
      "backend->db-helper",
      "backend->cache-helper",
      "coordinator->frontend",
    ]);
    expect(layout.width).toBeGreaterThanOrEqual(maxChildX);
    expect(layout.height).toBeGreaterThanOrEqual(dbHelper.y + FLOW_NODE_HEIGHT);
  });

  it("restricts mention edges to parent-child pairs in conductor mode, while allowing peer edges in blackboard mode", () => {
    const members = [
      makeMember("coordinator"),
      makeMember("api", { briefSeq: 1 }),
      makeMember("web", { briefSeq: 1 }),
      makeMember("api-helper", { parent: "api", briefSeq: 2 }),
    ];
    const posts = [
      makePost(1, "coordinator", ["api", "web"], "@api @web start"),
      makePost(2, "api", ["api-helper"], "@api-helper check schema"),
      makePost(3, "api", ["web"], "@web here is the payload"),
      makePost(4, "web", ["api"], "@api got it"),
      makePost(5, "api-helper", ["api"], "@api [done] schema checked", { kind: "done" }),
    ];

    const conductorLayout = layoutSwarmFlow(makeSwarm(members, { mode: "conductor" }), posts);
    expect(conductorLayout.mode).toBe("conductor");
    expect(conductorLayout.mentionEdges.every((e) => e.isHierarchyPair)).toBe(true);
    expect(conductorLayout.mentionEdges.map((e) => `${e.from}->${e.to}`)).not.toContain("api->web");
    expect(conductorLayout.mentionEdges.map((e) => `${e.from}->${e.to}`)).not.toContain("web->api");
    expect(conductorLayout.mentionEdges.map((e) => `${e.from}->${e.to}`)).toContain("api-helper->api");

    const blackboardLayout = layoutSwarmFlow(makeSwarm(members, { mode: "blackboard" }), posts);
    expect(blackboardLayout.mode).toBe("blackboard");
    expect(blackboardLayout.mentionEdges.map((e) => `${e.from}->${e.to}`)).toContain("api->web");
    expect(blackboardLayout.mentionEdges.map((e) => `${e.from}->${e.to}`)).toContain("web->api");
    const latestEdge = blackboardLayout.mentionEdges.find((e) => e.from === "api-helper" && e.to === "api");
    expect(latestEdge?.isLatest).toBe(true);
    expect(latestEdge?.seq).toBe(5);
  });

  it("derives member states, latest post kind, contract validation failure, and location badges", () => {
    const swarm = makeSwarm([
      makeMember("coordinator"),
      makeMember("worker-run", { machine: "gpu-1", machineLabel: "GPU Box" }),
      makeMember("worker-win", { window: "win-2", projectName: "SharedLib" }),
      makeMember("worker-queued", { task: null, queued: true }),
      makeMember("worker-failed"),
      makeMember("worker-done"),
      makeMember("worker-old", { removed: true }),
    ]);

    const tasks = new Map<string, AgentTask>([
      ["task-coordinator", makeTask("task-coordinator", "ready", "opus-4")],
      ["task-worker-run", makeTask("task-worker-run", "running", "sonnet-4")],
      ["task-worker-win", makeTask("task-worker-win", "ready")],
      ["task-worker-failed", makeTask("task-worker-failed", "failed")],
      ["task-worker-done", makeTask("task-worker-done", "ready")],
      ["task-worker-old", makeTask("task-worker-old", "ready")],
    ]);

    const posts = [
      makePost(1, "worker-win", ["coordinator"], "@coordinator [report] partial", {
        kind: "report",
        validation: {
          valid: false,
          format: "json",
          missingFields: ["tests"],
          warnings: ["Missing tests field"],
        },
      }),
      makePost(2, "worker-done", ["coordinator"], "@coordinator [done] finished", { kind: "done" }),
      makePost(3, "worker-run", ["coordinator"], "@coordinator [blocked] waiting for token", { kind: "blocked" }),
      makePost(4, "thoughtworks", [], "worker-old was removed from the swarm."),
    ];

    const layout = layoutSwarmFlow(swarm, posts, tasks);
    const byName = new Map(layout.nodes.map((n) => [n.name, n]));

    expect(byName.get("worker-run")?.status).toBe("working");
    expect(byName.get("worker-run")?.latestKind).toBe("blocked");
    expect(byName.get("worker-run")?.location).toEqual({ kind: "machine", label: "GPU Box" });
    expect(byName.get("worker-run")?.model).toBe("sonnet-4");

    expect(byName.get("worker-win")?.status).toBe("waiting");
    expect(byName.get("worker-win")?.latestKind).toBe("report");
    expect(byName.get("worker-win")?.validationFailed).toBe(true);
    expect(byName.get("worker-win")?.location).toEqual({ kind: "window", label: "SharedLib" });

    expect(byName.get("worker-queued")?.status).toBe("queued");
    expect(byName.get("worker-failed")?.status).toBe("failed");
    expect(byName.get("worker-done")?.status).toBe("done");
    expect(byName.get("worker-done")?.latestKind).toBe("done");
    expect(byName.get("worker-old")?.status).toBe("removed");

    // Removed member should be placed after active siblings.
    expect(byName.get("worker-old")!.x).toBeGreaterThan(byName.get("worker-done")!.x);
  });

  it("handles parent cycles safely and respects timeline replay postCount", () => {
    const swarm = makeSwarm([
      makeMember("coordinator"),
      makeMember("a", { parent: "b", briefSeq: 1 }),
      makeMember("b", { parent: "a", briefSeq: 2 }),
      makeMember("late", { briefSeq: 4 }),
    ]);
    const posts = [
      makePost(1, "coordinator", ["a"], "brief a"),
      makePost(2, "coordinator", ["b"], "brief b"),
      makePost(3, "a", ["coordinator"], "update"),
      makePost(4, "coordinator", ["late"], "brief late"),
    ];

    const replay = layoutSwarmFlow(swarm, posts, new Map(), { postCount: 2 });
    const names = replay.nodes.map((n) => n.name);
    expect(names).toContain("coordinator");
    expect(names).toContain("a");
    expect(names).toContain("b");
    expect(names).not.toContain("late");
    // Cyclic members detach safely back to depth 1 under coordinator.
    expect(replay.nodes.find((n) => n.name === "a")?.depth).toBe(1);
    expect(replay.nodes.find((n) => n.name === "b")?.depth).toBe(1);
  });

  it("applies manual nodeOffsets without shifting siblings and re-routes connected edges and bounds", () => {
    const swarm = makeSwarm([
      makeMember("coordinator"),
      makeMember("worker-a", { briefSeq: 1 }),
      makeMember("worker-b", { briefSeq: 2 }),
    ]);
    const posts = [
      makePost(1, "coordinator", ["worker-a"], "brief a"),
      makePost(2, "coordinator", ["worker-b"], "brief b"),
    ];

    const base = layoutSwarmFlow(swarm, posts);
    const baseCoord = base.nodes.find((n) => n.name === "coordinator")!;
    const baseA = base.nodes.find((n) => n.name === "worker-a")!;
    const baseB = base.nodes.find((n) => n.name === "worker-b")!;
    const baseEdgeA = base.hierarchyEdges.find((e) => e.to === "worker-a")!;

    // Drag worker-a far above and left of coordinator (into negative coordinates).
    const dragged = layoutSwarmFlow(swarm, posts, new Map(), {
      nodeOffsets: new Map([["worker-a", { dx: -300, dy: -400 }]]),
    });
    const dragCoord = dragged.nodes.find((n) => n.name === "coordinator")!;
    const dragA = dragged.nodes.find((n) => n.name === "worker-a")!;
    const dragB = dragged.nodes.find((n) => n.name === "worker-b")!;
    const dragEdgeA = dragged.hierarchyEdges.find((e) => e.to === "worker-a")!;

    expect(dragA.x).toBe(baseA.x - 300);
    expect(dragA.y).toBe(baseA.y - 400);
    // Un-dragged nodes stay fixed in place.
    expect(dragCoord.x).toBe(baseCoord.x);
    expect(dragCoord.y).toBe(baseCoord.y);
    expect(dragB.x).toBe(baseB.x);
    expect(dragB.y).toBe(baseB.y);
    // Connected edge path updates and bounds expand to include dragged node.
    expect(dragEdgeA.path).not.toBe(baseEdgeA.path);
    expect(dragged.bounds.x).toBeLessThan(dragA.x);
    expect(dragged.bounds.y).toBeLessThan(dragA.y);
  });
});
