import { afterEach, expect, it, vi } from "vitest";
import { commands } from "@/platform/ipc";
import type { WikiPage } from "@/bindings";
import { confirm } from "@/workbench/messages";
import {
  editKnowledge,
  openKnowledgePage,
  refreshKnowledge,
  resetKnowledge,
  saveKnowledge,
  showKnowledgeGraph,
  useKnowledge,
} from "./store";

vi.mock("@/workbench/messages", () => ({ confirm: vi.fn(async () => true) }));
const page: WikiPage = {
  id: "alpha",
  spaceId: "global",
  slug: "alpha",
  title: "Alpha",
  body: "Original",
  kind: "concept",
  summary: "",
  tags: [],
  aliases: [],
  sources: [],
  rev: 3,
  updatedAt: "2026-11-12",
  updatedBy: "user",
};
const ok = <T>(data: T) => ({ status: "ok" as const, data });

// The application's TypeScript library target predates Promise.withResolvers.
function deferred<T>() {
  let resolve!: (value: T) => void;
  const promise = new Promise<T>((done) => {
    resolve = done;
  });
  return { promise, resolve };
}
afterEach(() => {
  resetKnowledge();
  vi.restoreAllMocks();
});

it("preserves the draft and its base revision when a concurrent write rejects the save", async () => {
  useKnowledge.setState({ page, draft: { id: page.id, title: page.title, body: "My edit", baseRev: 3 }, dirty: true });
  vi.spyOn(commands, "wikiSave").mockResolvedValue({
    status: "error",
    error: { kind: "outOfSync", message: "Page changed", data: null },
  });
  await saveKnowledge();
  expect(useKnowledge.getState()).toMatchObject({
    dirty: true,
    saving: false,
    error: "Page changed",
    draft: { body: "My edit", baseRev: 3 },
  });
});

it("does not put a page from the previous project into the new project", async () => {
  const pending = deferred<{ status: "ok"; data: WikiPage }>();
  vi.spyOn(commands, "wikiPage").mockReturnValue(pending.promise);
  const opening = openKnowledgePage("alpha");
  await Promise.resolve();
  resetKnowledge();
  pending.resolve(ok(page));
  await opening;
  expect(useKnowledge.getState().page).toBeNull();
  expect(useKnowledge.getState().draft).toBeNull();
});

it("keeps edits made while an older page request is in flight", async () => {
  useKnowledge.setState({ page, draft: { id: page.id, title: page.title, body: page.body, baseRev: 3 } });
  const pending = deferred<{ status: "ok"; data: WikiPage }>();
  vi.spyOn(commands, "wikiPage").mockReturnValue(pending.promise);
  const opening = openKnowledgePage("other");
  await Promise.resolve();
  editKnowledge({ body: "Keep typing" });
  pending.resolve(ok({ ...page, id: "other", title: "Other" }));
  await opening;
  expect(useKnowledge.getState().draft?.body).toBe("Keep typing");
  expect(useKnowledge.getState().page?.id).toBe("alpha");
});

it("keeps the latest search results when earlier requests finish later", async () => {
  const pending = deferred<{ status: "ok"; data: [] }>();
  vi.spyOn(commands, "wikiIndex").mockResolvedValue(ok([]));
  vi.spyOn(commands, "wikiSearch")
    .mockReturnValueOnce(pending.promise)
    .mockResolvedValueOnce(
      ok([
        {
          pageId: "beta",
          chunkId: 1,
          title: "Beta",
          kind: "concept",
          heading: "Beta",
          snippet: "Second",
          startLine: 1,
          endLine: 1,
          highlights: [],
          score: 1,
          via: { bm25: true, vector: false, fuzzy: false },
        },
      ]),
    );
  useKnowledge.setState({ query: "first" });
  const earlier = refreshKnowledge();
  useKnowledge.setState({ query: "second" });
  await refreshKnowledge();
  pending.resolve(ok([]));
  await earlier;
  expect(useKnowledge.getState().hits?.map((hit) => hit.pageId)).toEqual(["beta"]);
});

it("keeps an unsaved page visible when navigation to a graph result is cancelled", async () => {
  vi.mocked(confirm).mockResolvedValueOnce(false);
  const draft = { title: page.title, body: "Unsaved notes", baseRev: page.rev };
  useKnowledge.setState({ page, draft, dirty: true, tab: "pages" });
  await showKnowledgeGraph("another-page", "global");
  expect(useKnowledge.getState()).toMatchObject({ page, draft, dirty: true, tab: "pages" });
});
