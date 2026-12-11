import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import type { AgentProvider } from "@/bindings";
import { commands } from "@/platform/ipc";
import { useProject } from "@/platform/project";
import { ThoughtMemoryExplorer } from "./ThoughtMemoryExplorer";
import { useAgents } from "./store";

type ListedMemoryItem = Extract<
  Awaited<ReturnType<typeof commands.thoughtAgentMemoryList>>,
  { status: "ok" }
>["data"][number];

function makeMemoryItem(
  overrides: Partial<ListedMemoryItem> & Pick<ListedMemoryItem, "key" | "content">,
): ListedMemoryItem {
  return {
    tags: [],
    updatedMs: 1_700_000_000_000,
    origin: "manual",
    author: "user",
    projectKey: "proj-fe",
    projectName: "frontend",
    projectRoot: "/workspace/frontend",
    tier: "l1",
    confidence: 0.85,
    evidenceCount: 1,
    generalizability: "",
    sourceRefs: [],
    parentRefs: [],
    distilledMs: null,
    relevanceScore: null,
    tierWeight: null,
    ...overrides,
  };
}

describe("ThoughtMemoryExplorer cross-window DuckDB shared memory & provenance", () => {
  const originalAgents = useAgents.getState();
  const originalProject = useProject.getState();

  beforeEach(() => {
    useProject.setState({ project: { root: "/workspace/frontend", name: "frontend", trusted: true } as never });
    useAgents.setState({
      providers: [
        { id: "claude", name: "Claude Code", installed: true } as unknown as AgentProvider,
        { id: "codex", name: "Codex", installed: true } as unknown as AgentProvider,
      ],
    });
  });

  afterEach(() => {
    cleanup();
    vi.restoreAllMocks();
    useAgents.setState(originalAgents);
    useProject.setState(originalProject);
  });

  it("shows cross-window project + origin + agent badges, filters by project and provenance, and saves/deletes cleanly", async () => {
    const initial: ListedMemoryItem[] = [
      makeMemoryItem({
        key: "ui_rule",
        content: "Always use DishUI",
        tags: ["ui"],
        updatedMs: 1_700_000_000_000,
        origin: "manual",
        author: "user",
        projectKey: "proj-fe",
        projectName: "frontend",
        projectRoot: "/workspace/frontend",
        tier: "l1",
      }),
      makeMemoryItem({
        key: "api_contract",
        content: "Endpoints use camelCase JSON",
        tags: ["api"],
        updatedMs: 1_700_000_005_000,
        origin: "auto",
        author: "claude",
        projectKey: "proj-be",
        projectName: "backend",
        projectRoot: "/workspace/backend",
        tier: "l2",
        confidence: 0.91,
        evidenceCount: 3,
      }),
    ];

    const listSpy = vi.spyOn(commands, "thoughtAgentMemoryList").mockResolvedValue({ status: "ok", data: initial });
    const saveSpy = vi.spyOn(commands, "thoughtAgentMemorySave").mockResolvedValue({
      status: "ok",
      data: makeMemoryItem({
        key: "deploy_note",
        content: "Run migrations first",
        tags: ["ops"],
        updatedMs: 1_700_000_010_000,
        origin: "manual",
        author: "user",
        projectKey: "proj-fe",
        projectName: "frontend",
        projectRoot: "/workspace/frontend",
      }),
    });
    const deleteSpy = vi.spyOn(commands, "thoughtAgentMemoryDelete").mockResolvedValue({ status: "ok", data: true });

    render(<ThoughtMemoryExplorer />);

    expect((await screen.findAllByText("ui_rule")).length).toBeGreaterThan(0);
    expect(screen.getAllByText("api_contract").length).toBeGreaterThan(0);
    expect(listSpy).toHaveBeenCalledWith(true);

    // Project filter row distinguishes frontend vs backend across windows
    const projectFilters = screen.getByTestId("memory-project-filters");
    expect(within(projectFilters).getByRole("button", { name: "All Projects (2)" })).toBeVisible();
    expect(within(projectFilters).getByRole("button", { name: "frontend (1)" })).toBeVisible();
    expect(within(projectFilters).getByRole("button", { name: "backend (1)" })).toBeVisible();

    fireEvent.click(within(projectFilters).getByRole("button", { name: "backend (1)" }));
    expect(screen.queryByText("ui_rule")).toBeNull();
    expect(screen.getAllByText("api_contract").length).toBeGreaterThan(0);

    // Deleting backend's memory passes its `projectKey`
    fireEvent.click(screen.getAllByText("api_contract")[0]!);
    fireEvent.click(screen.getByRole("button", { name: "Delete" }));
    await waitFor(() => {
      expect(deleteSpy).toHaveBeenCalledWith("api_contract", "proj-be");
    });

    // Reset project filter and filter by provenance/author
    fireEvent.click(within(projectFilters).getByRole("button", { name: "All Projects (2)" }));
    const provFilters = screen.getByTestId("memory-provenance-filters");
    expect(within(provFilters).getByRole("button", { name: "Manual (1)" })).toBeVisible();
    expect(within(provFilters).getByRole("button", { name: "Auto (1)" })).toBeVisible();
    expect(within(provFilters).getByRole("button", { name: "@Claude Code (1)" })).toBeVisible();

    // Create a manual memory in current project
    fireEvent.click(screen.getByRole("button", { name: "New Memory" }));
    fireEvent.change(screen.getByPlaceholderText("e.g. ui_framework"), { target: { value: "deploy_note" } });
    fireEvent.change(screen.getByPlaceholderText("architecture, preferences"), { target: { value: "ops" } });
    fireEvent.change(
      screen.getByPlaceholderText("Write a project fact, convention, or preference shared across all agents…"),
      { target: { value: "Run migrations first" } },
    );
    fireEvent.click(screen.getByRole("button", { name: "Save" }));

    await waitFor(() => {
      expect(saveSpy).toHaveBeenCalledWith(
        "deploy_note",
        "Run migrations first",
        ["ops"],
        null,
        "manual",
        "user",
        null,
        expect.objectContaining({ tier: "l1" }),
      );
    });
  });

  it("filters by L1/L2/L3 tier and switches to Cross-Tier Inference Chain view", async () => {
    const tiered: ListedMemoryItem[] = [
      makeMemoryItem({
        key: "l1_duckdb_lock",
        content: "Q: Why lock?\nA: Two writers opened same file.",
        tier: "l1",
        sourceRefs: [
          {
            kind: "session",
            id: "sess-1",
            title: "Debug DuckDB session",
            uri: null,
            excerpt: null,
            projectKey: "proj-fe",
            projectName: "frontend",
            recordedMs: 1_700_000_000_000,
          },
        ],
      }),
      makeMemoryItem({
        key: "l2_writer_pattern",
        content: "Q: Writer pattern?\nA: Serialize writes per Store.",
        tier: "l2",
        confidence: 0.9,
        evidenceCount: 2,
        generalizability: "Embedded DuckDB stores.",
        parentRefs: [
          {
            projectKey: "proj-fe",
            key: "l1_duckdb_lock",
            tier: "l1",
            relation: "distilled_from",
            weight: 0.85,
          },
        ],
      }),
      makeMemoryItem({
        key: "l3_storage_invariant",
        content: "Q: Core principle?\nA: Dedicated DB files isolate write contention.",
        tier: "l3",
        confidence: 0.94,
        evidenceCount: 4,
        generalizability: "Multi-window local-first desktop apps.",
        parentRefs: [
          {
            projectKey: "proj-fe",
            key: "l2_writer_pattern",
            tier: "l2",
            relation: "abstracted_from",
            weight: 0.9,
          },
        ],
      }),
    ];

    vi.spyOn(commands, "thoughtAgentMemoryList").mockResolvedValue({ status: "ok", data: tiered });
    render(<ThoughtMemoryExplorer />);

    expect((await screen.findAllByText("l1_duckdb_lock")).length).toBeGreaterThan(0);
    expect(screen.getAllByText("l3_storage_invariant").length).toBeGreaterThan(0);

    // Filter to L3 only
    const tierFilters = screen.getByTestId("memory-tier-filters");
    fireEvent.click(within(tierFilters).getByRole("button", { name: /L3 Principles/i }));
    expect(screen.queryByText("l1_duckdb_lock")).toBeNull();
    expect(screen.getAllByText("l3_storage_invariant").length).toBeGreaterThan(0);

    // Switch to Inference Chain cross-tier explorer
    fireEvent.click(screen.getByRole("button", { name: /Inference Chain/i }));
    expect((await screen.findAllByText("Debug DuckDB session")).length).toBeGreaterThan(0);
    expect(screen.getAllByText("l2_writer_pattern").length).toBeGreaterThan(0);
    expect(screen.getAllByText("l3_storage_invariant").length).toBeGreaterThan(0);
  });

  it("collapses overflowing tag pills into a searchable drawer and caps list card tags with +N overflow", async () => {
    const manyTags = [
      "duckdb",
      "reverie",
      "qa",
      "ide-store",
      "sessions",
      "concurrency",
      "settings",
      "macos",
      "gotcha",
      "security",
      "inspector",
      "debugging",
      "flexbox",
      "zebra-rare",
    ];
    const items: ListedMemoryItem[] = [
      makeMemoryItem({
        key: "heavy_tagged_note",
        content: "Memory with many tags attached",
        tags: manyTags.slice(0, 6),
        updatedMs: 1_700_000_020_000,
        origin: "auto",
        author: "thought-reverie",
        projectKey: "proj-fe",
        projectName: "frontend",
        projectRoot: "/workspace/frontend",
      }),
      makeMemoryItem({
        key: "rare_tagged_note",
        content: "Memory with the rest of the tags",
        tags: manyTags.slice(6),
        updatedMs: 1_700_000_010_000,
        origin: "auto",
        author: "thought-reverie",
        projectKey: "proj-fe",
        projectName: "frontend",
        projectRoot: "/workspace/frontend",
      }),
    ];

    vi.spyOn(commands, "thoughtAgentMemoryList").mockResolvedValue({ status: "ok", data: items });

    render(<ThoughtMemoryExplorer />);
    const heavyMatches = await screen.findAllByText("heavy_tagged_note");
    expect(heavyMatches.length).toBeGreaterThan(0);

    const tagSection = screen.getByTestId("memory-tag-filters");
    // Only top 6 tags + All + "+8 more" are shown while collapsed.
    expect(within(tagSection).getByRole("button", { name: "+8 more" })).toBeVisible();
    expect(within(tagSection).queryByRole("button", { name: /#zebra-rare/ })).toBeNull();

    // Card shows at most 3 tags + "+3" overflow chip instead of wrapping all 6 tags.
    const card = heavyMatches.find((el) => el.closest("[role='button']"))!.closest("[role='button']") as HTMLElement;
    expect(within(card).getByText("+3")).toBeVisible();

    // Expand tag drawer, search for the rare tag, select it, then collapse: active tag stays pinned.
    fireEvent.click(within(tagSection).getByRole("button", { name: "+8 more" }));
    const tagFilterInput = within(tagSection).getByLabelText("Filter tags");
    fireEvent.change(tagFilterInput, { target: { value: "zebra" } });
    const rareBtn = within(tagSection).getByRole("button", { name: /#zebra-rare/ });
    expect(rareBtn).toBeVisible();
    fireEvent.click(rareBtn);

    expect(screen.queryByText("heavy_tagged_note")).toBeNull();
    expect(screen.getAllByText("rare_tagged_note").length).toBeGreaterThan(0);

    fireEvent.click(within(tagSection).getByRole("button", { name: "Show less" }));
    expect(within(tagSection).getByRole("button", { name: /#zebra-rare/ })).toBeVisible();
  });

  it("opens a full read-only detail dialog for any memory with edit and delete actions", async () => {
    const detailed: ListedMemoryItem[] = [
      makeMemoryItem({
        key: "qa_sqlalchemy_session",
        content: "Q: How to manage SQLAlchemy sessions?\nA: Yield a scoped AsyncSession per request.",
        tags: ["fastapi", "sqlalchemy"],
        updatedMs: 1_700_000_050_000,
        distilledMs: 1_700_000_040_000,
        origin: "auto",
        author: "thought-reverie",
        projectKey: "__global__",
        projectName: "Global",
        projectRoot: "",
        tier: "l2",
        confidence: 0.92,
        evidenceCount: 4,
        generalizability: "FastAPI + SQLAlchemy 2.x services",
      }),
    ];

    vi.spyOn(commands, "thoughtAgentMemoryList").mockResolvedValue({ status: "ok", data: detailed });
    const deleteSpy = vi.spyOn(commands, "thoughtAgentMemoryDelete").mockResolvedValue({ status: "ok", data: true });

    render(<ThoughtMemoryExplorer />);
    const matches = await screen.findAllByText("qa_sqlalchemy_session");
    expect(matches.length).toBeGreaterThan(0);

    // Read-only inspector displays full metadata grid and Full Details action.
    const meta = screen.getByTestId("memory-readonly-meta");
    expect(within(meta).getByText(/92%/)).toBeVisible();

    fireEvent.click(screen.getByRole("button", { name: "Full Details" }));
    const dialog = await screen.findByTestId("memory-full-detail-dialog");
    expect(within(dialog).getByText(/FastAPI \+ SQLAlchemy 2\.x services/)).toBeVisible();
    expect(within(dialog).getByText(/Yield a scoped AsyncSession per request\./)).toBeVisible();

    // Edit action from dialog transitions into the editor form with the memory prefilled.
    const editButtons = screen.getAllByRole("button", { name: "Edit" });
    fireEvent.click(editButtons[editButtons.length - 1]!);
    expect(screen.getByText("Edit Memory")).toBeVisible();
    fireEvent.click(screen.getByRole("button", { name: "Cancel" }));

    // Re-open full detail dialog and trigger Delete.
    fireEvent.click(screen.getByRole("button", { name: "Full Details" }));
    expect(await screen.findByTestId("memory-full-detail-dialog")).toBeVisible();
    const deleteButtons = screen.getAllByRole("button", { name: "Delete" });
    fireEvent.click(deleteButtons[deleteButtons.length - 1]!);
    await waitFor(() => {
      expect(deleteSpy).toHaveBeenCalledWith("qa_sqlalchemy_session", "__global__");
    });
  });

  it("renders memory core content with Markdown renderer and shows floating full text on Lineage card click", async () => {
    const mdItem: ListedMemoryItem[] = [
      makeMemoryItem({
        key: "markdown_pattern",
        content: "## Guidelines\n\n- Use **Markdown** for `code_tokens`\n- Preserve structure",
        tier: "l2",
        projectKey: "__global__",
        projectName: "Global",
        projectRoot: "",
      }),
    ];
    vi.spyOn(commands, "thoughtAgentMemoryList").mockResolvedValue({ status: "ok", data: mdItem });

    render(<ThoughtMemoryExplorer />);
    const viewerContent = await screen.findByTestId("memory-markdown-content");
    expect(viewerContent.querySelector("h2")).toHaveTextContent("Guidelines");
    expect(viewerContent.querySelector("strong")).toHaveTextContent("Markdown");
    expect(viewerContent.querySelector("code")).toHaveTextContent("code_tokens");

    // Switch to Inference Chain (Lineage) and click the node card -> floating full-text card renders Markdown.
    fireEvent.click(screen.getByRole("button", { name: "Inference Chain" }));
    const nodeBtn = screen.getByRole("option", { name: /markdown_pattern/i });
    fireEvent.click(nodeBtn);
    const floating = screen.getByTestId("lineage-floating-fulltext");
    expect(floating.querySelector("h2")).toHaveTextContent("Guidelines");
    expect(floating.querySelector("strong")).toHaveTextContent("Markdown");
  });
});
