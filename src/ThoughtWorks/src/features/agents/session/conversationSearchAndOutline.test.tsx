import type { AgentEntry, AgentTask } from "@/bindings";
import { act, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { buildConversationOutline, filterOutlineItems } from "./outlineModel";
import { conversationRows } from "./conversationRows";
import { Stream } from "./Stream";
import { buildConversationVectorItems, scoreConversationLocally } from "./vectorSearch";

function makeTask(): AgentTask {
  return {
    id: "task-1",
    provider: "claude-acp",
    title: "Search and outline test",
    status: "ready",
    cwd: "/ws/app",
    isolation: "local",
    branch: "main",
    createdMs: 1_700_000_000_000,
    updatedMs: 1_700_000_120_000,
    model: "claude-sonnet",
    mode: null,
    error: null,
    externalId: null,
    worktreeBranch: null,
    baseCommit: null,
    cost: null,
    context: null,
    draft: null,
    archived: false,
    pinned: false,
    unread: false,
    queued: [],
    subagents: [],
    hasChanges: false,
  } as unknown as AgentTask;
}

const SAMPLE_ENTRIES: AgentEntry[] = [
  {
    type: "user",
    text: "Fix WebKit dream highlight rendering in FindBar",
    attachments: ["/ws/app/src/FindBar.tsx"],
    sentMs: 1_700_000_000_000,
    doneMs: 1_700_000_030_000,
  },
  {
    type: "thought",
    text: "Inspecting FindBar and CSS highlights",
    startedMs: 1_700_000_002_000,
  },
  {
    type: "tool",
    id: "tool-read-1",
    title: "Read FindBar.tsx",
    kind: "read",
    status: "completed",
    locations: ["/ws/app/src/FindBar.tsx"],
    output: "CSS.highlights",
    diffs: [],
    startedMs: 1_700_000_004_000,
    endedMs: 1_700_000_005_000,
  },
  {
    type: "tool",
    id: "tool-edit-1",
    title: "Edit FindBar.tsx",
    kind: "edit",
    status: "completed",
    locations: ["/ws/app/src/FindBar.tsx"],
    output: null,
    diffs: [{ path: "/ws/app/src/FindBar.tsx", added: 12, removed: 4 }],
    startedMs: 1_700_000_008_000,
    endedMs: 1_700_000_010_000,
  },
  {
    type: "tool",
    id: "tool-search-1",
    title: "Search Session.module.css",
    kind: "search",
    status: "completed",
    locations: ["/ws/app/src/Session.module.css"],
    output: "::highlight(agent-find)",
    diffs: [],
    startedMs: 1_700_000_011_000,
    endedMs: 1_700_000_012_000,
  },
  {
    type: "agent",
    text: "Updated the dream highlight overlay and refreshed CSS.highlights on every fold toggle.",
  },
  {
    type: "user",
    text: "实现跨项目多窗口向量搜索与浮窗匹配率提示",
    attachments: [],
    sentMs: 1_700_000_060_000,
    doneMs: 1_700_000_090_000,
  },
  {
    type: "agent",
    text: "已经完成向量匹配模式，高亮命中的对话并在右上角展示匹配率浮窗提示。",
  },
];

describe("conversationOutline model", () => {
  it("extracts user & agent turns with initiation times, summaries, and edited/searched files", () => {
    const rows = conversationRows(SAMPLE_ENTRIES, 0, true);
    const items = buildConversationOutline(SAMPLE_ENTRIES, rows, "/ws/app");

    expect(items).toHaveLength(4);
    expect(items[0]).toMatchObject({
      kind: "user",
      turnNumber: 1,
      timestampMs: 1_700_000_000_000,
    });
    expect(items[0]!.summary).toContain("Fix WebKit dream highlight");
    expect(items[0]!.referencedFiles.map((f) => f.name)).toEqual(["FindBar.tsx"]);

    expect(items[1]).toMatchObject({
      kind: "agent",
      turnNumber: 1,
      timestampMs: 1_700_000_002_000,
      searchCalls: 1,
    });
    expect(items[1]!.editedFiles.map((f) => f.path)).toEqual(["src/FindBar.tsx"]);
    // FindBar.tsx was both read and edited, so it stays in editedFiles without duplicating in referencedFiles.
    expect(items[1]!.referencedFiles.map((f) => f.path)).toEqual(["src/Session.module.css"]);

    expect(filterOutlineItems(items, "Session.module.css")).toHaveLength(1);
    expect(filterOutlineItems(items, "向量匹配")).toHaveLength(1);
    expect(filterOutlineItems(items, "FindBar dream")).toHaveLength(2);
    expect(filterOutlineItems(items, "Fix WebKit")).toHaveLength(1);
  });
});

describe("vectorSearch local fallback", () => {
  it("ranks semantic CJK and English conversation rows with calibrated match scores", () => {
    const rows = conversationRows(SAMPLE_ENTRIES, 0, true);
    const items = buildConversationVectorItems(rows);

    const cjk = scoreConversationLocally("向量搜索 匹配率浮窗", items);
    expect(cjk.hits.length).toBeGreaterThan(0);
    expect(cjk.hits[0]!.score).toBeGreaterThan(0.45);
    expect([6, 7]).toContain(cjk.hits[0]!.rowIndex);

    const en = scoreConversationLocally("WebKit highlight overlay FindBar", items);
    expect(en.hits.length).toBeGreaterThan(0);
    expect(en.hits[0]!.score).toBeGreaterThan(0.45);
  });
});

describe("Stream search modes & floating outline UI", () => {
  let rectSpy: ReturnType<typeof vi.spyOn>;
  let boundingSpy: ReturnType<typeof vi.spyOn>;

  beforeEach(() => {
    globalThis.localStorage?.removeItem("tw.agent.outline.v1");
    rectSpy = vi
      .spyOn(Range.prototype, "getClientRects")
      .mockImplementation(() => [new DOMRect(40, 80, 48, 16)] as unknown as DOMRectList);
    boundingSpy = vi.spyOn(HTMLElement.prototype, "getBoundingClientRect").mockImplementation(function (this: HTMLElement) {
      if (this.tagName === "BUTTON" && this.getAttribute("aria-label") === "Show conversation outline") {
        const left = Number.parseFloat(this.style.left) || 10;
        const top = Number.parseFloat(this.style.top) || 10;
        return new DOMRect(left, top, 96, 28);
      }
      if (this.tagName === "ASIDE" && this.getAttribute("aria-label") === "Conversation Outline") {
        const left = Number.parseFloat(this.style.left) || 10;
        const top = Number.parseFloat(this.style.top) || 10;
        return new DOMRect(left, top, 272, 260);
      }
      return new DOMRect(0, 0, 800, 600);
    });
  });

  afterEach(() => {
    rectSpy.mockRestore();
    boundingSpy.mockRestore();
    globalThis.localStorage?.removeItem("tw.agent.outline.v1");
  });

  it("renders visual exact highlight overlay rects for all matches and switches cleanly to vector mode with floating match-rate popovers", async () => {
    const { container } = render(
      <Stream
        task={makeTask()}
        entries={SAMPLE_ENTRIES}
        revision={0}
        subagent={null}
        onOpenSubagent={() => {}}
        finding={true}
        findFocus={1}
        fontZoom={1}
        onCloseFind={() => {}}
        drafts={{ current: new Map() }}
      />,
    );

    const findInput = screen.getByLabelText("Find in Conversation");
    fireEvent.change(findInput, { target: { value: "dream" } });

    await waitFor(() => expect(screen.getByText("1/2")).toBeInTheDocument());
    await waitFor(() => {
      const overlay = container.querySelector('[data-find-overlay="true"]');
      expect(overlay?.children.length).toBe(2);
    });

    // Switch to Vector match mode.
    const vectorBtn = screen.getByRole("button", { name: "Vector" });
    fireEvent.click(vectorBtn);
    fireEvent.change(findInput, { target: { value: "向量搜索 匹配率浮窗" } });

    await waitFor(() => {
      const matchedRows = container.querySelectorAll("[data-vector-match]");
      expect(matchedRows.length).toBeGreaterThan(0);
    });

    // Floating match-rate badge & tooltip popover appear on highlighted conversation rows.
    const badges = container.querySelectorAll('[data-vector-badge="true"]');
    expect(badges.length).toBeGreaterThan(0);
    expect(badges[0]!.textContent).toMatch(/Match \d+%/);
    expect(container.querySelectorAll("[data-vector-active]").length).toBe(1);
  });

  it("shows, hides, filters, drags, and jumps via the floating conversation outline menu", async () => {
    const { container } = render(
      <Stream
        task={makeTask()}
        entries={SAMPLE_ENTRIES}
        revision={0}
        subagent={null}
        onOpenSubagent={() => {}}
        finding={false}
        findFocus={0}
        fontZoom={1}
        onCloseFind={() => {}}
        drafts={{ current: new Map() }}
      />,
    );

    // Starts collapsed as toggle pill docked at top-left.
    const openBtn = screen.getByRole("button", { name: "Show conversation outline" });
    expect(openBtn).toHaveTextContent("4");
    expect(openBtn.style.left).toBe("10px");
    expect(openBtn.style.top).toBe("10px");

    // Dragging the collapsed pill moves it freely without opening the panel.
    act(() => {
      fireEvent.pointerDown(openBtn, { button: 0, pointerId: 7, clientX: 20, clientY: 20 });
      fireEvent.pointerMove(openBtn, { button: 0, pointerId: 7, clientX: 160, clientY: 140 });
      fireEvent.pointerUp(openBtn, { button: 0, pointerId: 7, clientX: 160, clientY: 140 });
    });
    fireEvent.click(openBtn);
    expect(screen.queryByRole("complementary", { name: "Conversation Outline" })).toBeNull();
    expect(openBtn.style.left).toBe("150px");
    expect(openBtn.style.top).toBe("130px");

    // A plain click opens the outline panel at the dragged position.
    fireEvent.click(openBtn);

    const outline = screen.getByRole("complementary", { name: "Conversation Outline" });
    expect(outline).toBeInTheDocument();
    expect(outline.style.left).toBe("150px");
    expect(outline.style.top).toBe("130px");
    expect(screen.getAllByRole("listitem")).toHaveLength(4);
    expect(outline).toHaveTextContent("FindBar.tsx");
    expect(outline).toHaveTextContent("Session.module.css");

    // Built-in simple search filter.
    const filterInput = screen.getByLabelText("Filter conversation outline");
    fireEvent.change(filterInput, { target: { value: "Session.module.css" } });
    expect(screen.getAllByRole("listitem")).toHaveLength(1);

    // Quick jump flashes the target conversation row.
    fireEvent.click(screen.getAllByRole("listitem")[0]!);
    await waitFor(() => {
      expect(container.querySelector("[data-jump-flash]")).not.toBeNull();
    });

    // Drag header updates floating position.
    const header = outline.firstElementChild as HTMLElement;
    act(() => {
      fireEvent.pointerDown(header, { button: 0, pointerId: 1, clientX: 500, clientY: 40 });
      fireEvent.pointerMove(header, { button: 0, pointerId: 1, clientX: 380, clientY: 160 });
      fireEvent.pointerUp(header, { button: 0, pointerId: 1, clientX: 380, clientY: 160 });
    });
    expect(outline.style.left).not.toBe("");
    expect(outline.style.top).not.toBe("");

    // Hide outline returns to toggle pill.
    fireEvent.click(screen.getByRole("button", { name: "Hide conversation outline" }));
    expect(screen.queryByRole("complementary", { name: "Conversation Outline" })).toBeNull();
    expect(screen.getByRole("button", { name: "Show conversation outline" })).toBeInTheDocument();
  });
});
