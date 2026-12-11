import { persistentState } from "@/platform/persistentState";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { forgetFilters, loadFilters, rememberFilter } from "./history";

const KEY = "thoughtworks.logcat.filters";

beforeEach(() => {
  persistentState.clear();
  forgetFilters();
});

afterEach(() => vi.restoreAllMocks());

describe("filter history", () => {
  it("keeps the newest first without duplicates", () => {
    rememberFilter("tag:aa");
    rememberFilter("tag:bb");
    expect(loadFilters()).toEqual(["tag:bb", "tag:aa"]);
    expect(rememberFilter("  tag:aa ")).toEqual(["tag:aa", "tag:bb"]);
  });

  it("takes ↑/↓ order from the list and ignores an empty filter", () => {
    expect(rememberFilter("   ")).toEqual([]);
    for (let i = 0; i < 30; i++) rememberFilter(`tag:${i}`);
    const list = loadFilters();
    expect(list).toHaveLength(20);
    expect(list[0]).toBe("tag:29");
    expect(list.at(-1)).toBe("tag:10");
  });

  it("survives storage content that is not a list", () => {
    persistentState.setItem(KEY, "{not json");
    expect(loadFilters()).toEqual([]);
    persistentState.setItem(KEY, JSON.stringify([1, "", "tag:x"]));
    expect(loadFilters()).toEqual(["tag:x"]);
  });

  it("works when storage is unavailable", () => {
    vi.spyOn(persistentState, "getItem").mockImplementation(() => {
      throw new Error("unavailable");
    });
    vi.spyOn(persistentState, "setItem").mockImplementation(() => {
      throw new Error("unavailable");
    });
    expect(loadFilters()).toEqual([]);
    expect(rememberFilter("tag:aa")).toEqual(["tag:aa"]);
  });
});
