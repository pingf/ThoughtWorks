import { describe, expect, it } from "vitest";
import type { ReturnValidationResult, SwarmMember, SwarmPost } from "@/bindings";
import { filterPosts, isSystemAuthor, mentionGraph, postKindOf, postValidationOf, type SwarmPostKind } from "./swarmBoard";

const member = (name: string, briefSeq: number): SwarmMember => ({ name, task: name, provider: "codex", briefSeq });
const roster = [member("coordinator", 0), { ...member("review-2", 2), removed: true }, member("review-3", 3)];
const post = (seq: number, author: string, mentions: string[], text: string): SwarmPost => ({
  seq,
  author,
  mentions,
  text,
  timeMs: seq,
});
const posts = [
  post(1, "coordinator", ["all"], "Starting"),
  post(2, "coordinator", ["review-2", "review"], "Check the parser"),
  post(3, "coordinator", ["review-3"], "Check the lexer"),
  post(4, "review-2", ["coordinator"], "Parser verified"),
  post(5, "openidea", [], "review-2 was removed from the swarm."),
  post(6, "coordinator", ["all"], "Final review"),
];

describe("swarm board", () => {
  it("recognizes both thoughtworks and legacy openidea as system authors", () => {
    expect(isSystemAuthor("thoughtworks")).toBe(true);
    expect(isSystemAuthor("ThoughtWorks")).toBe(true);
    expect(isSystemAuthor("openidea")).toBe(true);
    expect(isSystemAuthor("coordinator")).toBe(false);
    expect(isSystemAuthor("worker-1")).toBe(false);
  });

  it("handles departure notices authored by thoughtworks identically to legacy openidea", () => {
    const migrated = posts.map((p) => (p.seq === 5 ? { ...p, author: "thoughtworks" } : p));
    expect(filterPosts(migrated, "", "coordinator", roster[1]).map((p) => p.seq)).toEqual([2]);
    const graph = mentionGraph(roster, migrated, migrated.length, true);
    expect(graph.active.has("thoughtworks")).toBe(false);
    expect(graph.edges).toContainEqual({ from: "coordinator", to: "review-2", count: 1 });
  });

  it("reads structured post kind and validation with fallback tag parsing", () => {
    const validation: ReturnValidationResult = {
      valid: false,
      format: "json",
      missingFields: ["status"],
    };
    const structured: SwarmPost & { kind?: SwarmPostKind; validation?: ReturnValidationResult } = {
      ...post(7, "api", ["coordinator"], "@coordinator finished"),
      kind: "done",
      validation,
    };
    expect(postKindOf(structured)).toBe("done");
    expect(postValidationOf(structured)).toEqual(validation);
    expect(postKindOf(post(8, "api", ["coordinator"], "@coordinator [blocked] waiting"))).toBe("blocked");
    expect(postKindOf(post(9, "api", [], "ordinary update"))).toBeNull();
  });

  it("combines search, sender and recipient and resolves group and broadcast membership at the post", () => {
    expect(filterPosts(posts, "", "coordinator", roster[1]).map((p) => p.seq)).toEqual([2]);
    expect(filterPosts(posts, "LEXER", "coordinator", roster[2]).map((p) => p.seq)).toEqual([3]);
    expect(filterPosts(posts, "#6", "", roster[2]).map((p) => p.seq)).toEqual([6]);
  });

  it("replays only the selected history and counts one edge per post", () => {
    expect(mentionGraph(roster, posts, 2, true).edges).toEqual([{ from: "coordinator", to: "review-2", count: 1 }]);
    const graph = mentionGraph(roster, posts, posts.length, true);
    expect(graph.edges).toContainEqual({ from: "coordinator", to: "review-3", count: 2 });
    expect(graph.edges).toContainEqual({ from: "coordinator", to: "review-2", count: 1 });
    expect(mentionGraph(roster, posts, posts.length, false).edges).toContainEqual({
      from: "coordinator",
      to: "@all",
      count: 2,
    });
  });
});
