import { persistentState } from "@/platform/persistentState";
import { beforeEach, describe, expect, it } from "vitest";
import { addWatch, loadWatches, removeAllWatches, useDebug } from "../state";

const SHARED = "thoughtworks.debugger.watches";
const of = (root: string) => `${SHARED}:${root}`;
const watches = () => useDebug.getState().watches;

beforeEach(() => {
  persistentState.clear();
  loadWatches(null);
});

describe("watch storage", () => {
  it("loads a project's own watches", () => {
    persistentState.setItem(of("/a"), '["x"]');
    loadWatches("/a");
    expect(watches()).toEqual(["x"]);
  });

  it("starts a project from the shared list once", () => {
    persistentState.setItem(SHARED, '["legacy"]');
    loadWatches("/b");
    expect(watches()).toEqual(["legacy"]);
    expect(persistentState.getItem(of("/b"))).toBe('["legacy"]');
    expect(persistentState.getItem(SHARED)).toBe('["legacy"]');
  });

  it("keeps projects apart", () => {
    loadWatches("/a");
    addWatch("y");
    loadWatches("/b");
    expect(watches()).not.toContain("y");
    loadWatches("/a");
    expect(watches()).toContain("y");
  });

  it("an emptied list stays empty", () => {
    persistentState.setItem(SHARED, '["legacy"]');
    persistentState.setItem(of("/a"), "[]");
    loadWatches("/a");
    expect(watches()).toEqual([]);
  });

  it("Remove All Watches empties the project's stored list", () => {
    localStorage.setItem(SHARED, '["legacy"]');
    loadWatches("/a");
    addWatch("x");
    addWatch("y");
    loadWatches("/b");
    addWatch("z");
    loadWatches("/a");
    removeAllWatches();
    expect(watches()).toEqual([]);
    expect(localStorage.getItem(of("/a"))).toBe("[]");
    loadWatches("/a");
    expect(watches()).toEqual([]);
    loadWatches("/b");
    expect(watches()).toEqual(["legacy", "z"]);
  });

  it("without a project nothing is stored", () => {
    loadWatches(null);
    addWatch("z");
    expect(persistentState.length).toBe(0);
  });
});
