import { act, fireEvent, render, screen, within } from "@testing-library/react";
import { beforeEach, describe, expect, it, vi } from "vitest";
import type { RepoCommit } from "../multiRoot";

vi.mock("@/platform/ipc", async (original) => {
  const real = await original<typeof import("@/platform/ipc")>();
  return {
    ...real,
    commands: {
      ...real.commands,
      vcsLogDetails: () =>
        Promise.resolve({
          status: "ok",
          data: {
            message: "Commit details",
            containingBranches: [],
            signature: "G",
            signer: "Author",
            key: "key",
            fingerprint: "fingerprint",
          },
        }),
      vcsLogDetailsBatch: (_repo: string, ids: string[]) =>
        Promise.resolve({
          status: "ok",
          data: ids.map(() => ({
            message: "Commit details",
            containingBranches: [],
            signature: "G",
            signer: "Author",
            key: "key",
            fingerprint: "fingerprint",
          })),
        }),
    },
  };
});

import { CommitList } from "../GitLog";
import { useVcs } from "../store";
import { emptyFilters, useGitLog } from "../logStore";
import { DEFAULT_LOG_OPTIONS, useLogOptions } from "../logOptions";
import { commitKey } from "../multiRoot";

const commit = (id: string, repo = "/repo", parents: string[] = []): RepoCommit => ({
  id,
  repo,
  parents,
  shortId: id,
  author: "Author",
  email: "author@example.com",
  timeMs: 0,
  summary: id,
  message: id,
  refs: [],
});

beforeEach(() => {
  useVcs.setState({ root: "/repo", repo: "/repo", roots: ["/repo", "/other"], branches: [], heads: {}, branch: null });
  useLogOptions.setState({ ...DEFAULT_LOG_OPTIONS, showBranches: false, showDetails: false });
  useGitLog.setState({
    shownLog: "log",
    tab: "log",
    logTabs: [],
    commits: [commit("tip", "/repo", ["middle"]), commit("middle", "/repo", ["base"]), commit("base")],
    filters: emptyFilters(),
    selected: null,
    selection: [],
    loading: false,
    done: true,
    error: null,
    bookmarks: {},
    fragments: { expanded: new Set(), collapsed: new Set(), merges: new Set() },
  });
});

describe("GitLog DishUI adapter", () => {
  it("uses DishUI rows while keeping projection interactions and bookmarked commits visible", () => {
    useLogOptions.setState({ collapseLinear: true });
    const { container } = render(<CommitList />);
    const list = screen.getByRole("listbox", { name: "Commits" });
    expect(container.querySelector(".dishui-commit-log")).not.toBeNull();
    expect(within(list).getAllByRole("option")).toHaveLength(2);
    const tip = within(list).getAllByRole("option")[0]!;
    fireEvent.keyDown(within(tip).getByRole("button", { name: "Collapse or expand this branch" }), { key: "Enter" });
    expect(within(list).getAllByRole("option")).toHaveLength(3);
    expect(useLogOptions.getState().collapseLinear).toBe(true);
    expect(useGitLog.getState().selection).toEqual([]);
    act(() =>
      useGitLog.setState({
        bookmarks: { "/repo\0middle": "Saved commit" },
        fragments: { expanded: new Set(), collapsed: new Set(), merges: new Set() },
      }),
    );
    expect(within(list).getAllByRole("option")).toHaveLength(3);
    expect(within(list).getByLabelText("Bookmarked commit")).toBeInTheDocument();
  });

  it("retains repo-qualified selection, the explicit lead and both clipboard formats", () => {
    const commits = [commit("same"), commit("same", "/other")];
    const keys = commits.map(commitKey);
    useGitLog.setState({ commits, selection: keys, selected: keys[0]! });
    render(<CommitList />);
    const list = screen.getByRole("listbox", { name: "Commits" });
    const rows = within(list).getAllByRole("option");
    expect(list.getAttribute("aria-activedescendant")).toBe(rows[0]!.id);
    act(() => useGitLog.setState({ selected: keys[1]! }));
    expect(list.getAttribute("aria-activedescendant")).toBe(rows[1]!.id);
    const setData = vi.fn();
    fireEvent.copy(list, { clipboardData: { setData } });
    expect(setData).toHaveBeenCalledWith("text/plain", expect.stringContaining("same"));
    expect(setData).toHaveBeenCalledWith(
      "application/x-thoughtworks-vcs-commits",
      JSON.stringify({
        version: 1,
        commits: [
          { root: "/repo", hash: "same" },
          { root: "/other", hash: "same" },
        ],
      }),
    );
    fireEvent.mouseDown(rows[0]!, { button: 0 });
    expect(useGitLog.getState().selection).toEqual([keys[0]]);
    fireEvent.mouseDown(rows[1]!, { button: 0, metaKey: true });
    expect(useGitLog.getState().selection).toEqual(keys);
  });

  it("uses the latest committed projection for range selection and stable graph callbacks", () => {
    render(<CommitList />);
    const list = screen.getByRole("listbox", { name: "Commits" });
    const commits = [
      commit("new-tip", "/repo", ["new-middle"]),
      commit("new-middle", "/repo", ["new-base"]),
      commit("new-base"),
    ];
    act(() => useGitLog.setState({ commits }));
    const rows = within(list).getAllByRole("option");
    fireEvent.mouseDown(rows[0]!, { button: 0 });
    fireEvent.mouseDown(rows[2]!, { button: 0, shiftKey: true });
    expect(useGitLog.getState().selection).toEqual(commits.map(commitKey));

    act(() => {
      useGitLog.setState({ selected: null, selection: [] });
      useLogOptions.setState({ collapseLinear: true });
    });
    expect(within(list).getAllByRole("option")).toHaveLength(2);
    const tip = within(list).getAllByRole("option")[0]!;
    fireEvent.keyDown(within(tip).getByRole("button", { name: "Collapse or expand this branch" }), { key: "Enter" });
    expect(within(list).getAllByRole("option")).toHaveLength(3);
    expect(useGitLog.getState().fragments.expanded).toContain("/repo\u0000new-middle");
    expect(useGitLog.getState().selection).toEqual([]);
  });

  it("keeps signature columns, keyboard resizing/reordering and speed search together", async () => {
    useLogOptions.setState({ showColumnHeaders: true, showSignature: true, showHash: true });
    render(<CommitList />);
    const list = screen.getByRole("listbox", { name: "Commits" });
    const author = screen.getByRole("separator", { name: "Resize Author column" });
    fireEvent.keyDown(author, { key: "ArrowRight" });
    expect(useLogOptions.getState().columnWidths.author).toBe(140);
    fireEvent.keyDown(author, { key: "ArrowRight", altKey: true });
    expect(useLogOptions.getState().columnOrder).toEqual(["subject", "date", "author", "hash", "signature"]);
    expect((await within(list).findAllByText("Verified")).length).toBeGreaterThan(0);
    fireEvent.keyDown(list, { key: "b" });
    expect(useGitLog.getState().selected).toBe("/repo\0base");
    expect(screen.getByRole("status")).toHaveTextContent("b");
    fireEvent.keyDown(list, { key: "Escape" });
    expect(screen.queryByRole("status")).toBeNull();
  });
});
