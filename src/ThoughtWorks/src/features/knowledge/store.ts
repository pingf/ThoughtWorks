import { create } from "zustand";
import type { WikiPage, WikiPageInput, WikiPageSummary, WikiSpace, SearchHit } from "@/bindings";
import { tx } from "@/platform/i18n";
import { call, commands } from "@/platform/ipc";
import { confirm } from "@/workbench/messages";

interface KnowledgeState {
  spaces: WikiSpace[];
  space: string;
  pages: WikiPageSummary[];
  hits: SearchHit[] | null;
  query: string;
  page: WikiPage | null;
  draft: WikiPageInput | null;
  dirty: boolean;
  stale: boolean;
  loading: boolean;
  saving: boolean;
  error: string | null;
  tab: "pages" | "graph" | "sources" | "operations" | "lint" | "log";
  graphFocus: string | null;
}

const initial: KnowledgeState = {
  spaces: [], space: "global", pages: [], hits: null, query: "", page: null,
  draft: null, dirty: false, stale: false, loading: false, saving: false, error: null, tab: "pages",
  graphFocus: null,
};
export const useKnowledge = create<KnowledgeState>(() => ({ ...initial }));
let generation = 0;
let listing = 0;
let opening = 0;

const message = (error: unknown) => error instanceof Error ? error.message : String(error);
export function knowledgeError(error: unknown) {
  useKnowledge.setState({ error: message(error) });
}

function draftOf(page: WikiPage): WikiPageInput {
  return {
    id: page.id, title: page.title, kind: page.kind, body: page.body,
    tags: page.tags, aliases: page.aliases, sources: page.sources,
    summary: page.summary, baseRev: page.rev,
  };
}

export function resetKnowledge() {
  generation++;
  listing++;
  opening++;
  useKnowledge.setState({ ...initial });
}

export async function loadKnowledge() {
  const epoch = generation;
  useKnowledge.setState({ loading: true, error: null });
  try {
    const spaces = await call(commands.wikiSpaces());
    if (epoch !== generation) return;
    const current = useKnowledge.getState().space;
    const space = spaces.some((s) => s.id === current) ? current : (spaces[0]?.id ?? "global");
    useKnowledge.setState({ spaces, space });
    await refreshKnowledge();
  } catch (error) {
    if (epoch === generation) useKnowledge.setState({ loading: false, error: message(error) });
  }
}

export async function refreshKnowledge() {
  const epoch = generation;
  const request = ++listing;
  const { space, query } = useKnowledge.getState();
  useKnowledge.setState({ loading: true, error: null });
  try {
    const [pages, hits] = await Promise.all([
      call(commands.wikiIndex(space)),
      query.trim() ? call(commands.wikiSearch(space, query, 100)) : Promise.resolve(null),
    ]);
    if (epoch !== generation || request !== listing) return;
    useKnowledge.setState({ pages, hits, loading: false });
  } catch (error) {
    if (epoch === generation && request === listing) useKnowledge.setState({ loading: false, error: message(error) });
  }
}

export async function mayLeaveKnowledge() {
  if (useKnowledge.getState().saving) return false;
  if (!useKnowledge.getState().dirty) return true;
  return confirm({
    title: "Discard Wiki changes?",
    message: "The current Wiki page has unsaved changes. Discard them and continue?",
    ok: "Discard Changes",
    icon: "warning",
  });
}

export async function chooseKnowledgeSpace(space: string) {
  if (space === useKnowledge.getState().space || !(await mayLeaveKnowledge())) return;
  generation++;
  opening++;
  useKnowledge.setState({ space, page: null, draft: null, pages: [], hits: null, dirty: false, stale: false, graphFocus: null });
  await refreshKnowledge();
}

export async function openKnowledgePage(name: string, space = useKnowledge.getState().space): Promise<boolean> {
  if (!(await mayLeaveKnowledge())) return false;
  const epoch = generation;
  const request = ++opening;
  useKnowledge.setState({ error: null });
  try {
    const page = await call(commands.wikiPage(space, name));
    if (epoch !== generation || request !== opening) return false;
    if (space !== useKnowledge.getState().space) {
      generation++;
      useKnowledge.setState({ space, pages: [], hits: null, query: "" });
      void refreshKnowledge();
    }
    useKnowledge.setState({
      page,
      draft: page ? draftOf(page) : { title: name, body: "", kind: "concept", tags: [], aliases: [], sources: [] },
      dirty: false, stale: false, tab: "pages",
      graphFocus: page?.id ?? null,
    });
    return true;
  } catch (error) {
    if (epoch === generation && request === opening) knowledgeError(error);
    return false;
  }
}

export async function showKnowledgeGraph(pageId: string, space = useKnowledge.getState().space) {
  const state = useKnowledge.getState();
  if (state.space === space && state.page?.id === pageId) {
    useKnowledge.setState({ tab: "graph", graphFocus: pageId });
    return;
  }
  if (!(await openKnowledgePage(pageId, space))) return;
  const current = useKnowledge.getState();
  if (current.space === space && current.page?.id === pageId) useKnowledge.setState({ tab: "graph" });
}
export async function newKnowledgePage() {
  if (!(await mayLeaveKnowledge())) return;
  opening++;
  useKnowledge.setState({
    page: null, draft: { title: "", body: "", kind: "concept", tags: [], aliases: [], sources: [] },
    dirty: false, stale: false, error: null, tab: "pages", graphFocus: null,
  });
}

export function editKnowledge(patch: Partial<WikiPageInput>) {
  const { draft, saving } = useKnowledge.getState();
  if (draft && !saving) {
    opening++;
    useKnowledge.setState({ draft: { ...draft, ...patch }, dirty: true });
  }
}

export async function saveKnowledge() {
  const { space, draft, saving } = useKnowledge.getState();
  if (!draft?.title.trim() || saving) return;
  const epoch = generation;
  opening++;
  useKnowledge.setState({ saving: true, error: null });
  try {
    const page = await call(commands.wikiSave(space, draft));
    if (epoch !== generation) return;
    useKnowledge.setState({ page, draft: draftOf(page), saving: false, dirty: false, stale: false, graphFocus: page.id });
    await refreshKnowledge();
  } catch (error) {
    if (epoch === generation) useKnowledge.setState({ saving: false, error: message(error) });
  }
}

export async function deleteKnowledgePage() {
  const { page, saving } = useKnowledge.getState();
  if (!page || saving) return;
  if (!(await confirm({ title: "Delete Wiki page?", message: tx`Delete “${page.title}”? Incoming links will become unresolved.`, ok: "Delete", icon: "warning" }))) return;
  if (useKnowledge.getState().page?.id !== page.id) return;
  const epoch = generation;
  useKnowledge.setState({ saving: true, error: null });
  try {
    await call(commands.wikiDelete(page.id));
    if (epoch !== generation) return;
    opening++;
    useKnowledge.setState({ page: null, draft: null, dirty: false, stale: false, saving: false, graphFocus: null });
    await refreshKnowledge();
  } catch (error) {
    if (epoch === generation) useKnowledge.setState({ saving: false, error: message(error) });
  }
}

export function knowledgeChanged(space: string) {
  const state = useKnowledge.getState();
  if (state.space !== space) return;
  if (state.draft && !state.saving) useKnowledge.setState({ stale: true });
  void refreshKnowledge();
}
