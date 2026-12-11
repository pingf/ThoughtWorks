import { beforeEach, expect, it, vi } from "vitest";
import { act, fireEvent, render, screen, waitFor } from "@testing-library/react";
import type * as Ipc from "@/platform/ipc";
import { SourcesPanel } from "./WorkflowPanels";

const backend = vi.hoisted(() => ({ add: vi.fn(), ingest: vi.fn(), sources: vi.fn(), text: vi.fn() }));
vi.mock("./agentWorkflows", () => ({ startWikiWorkflow: backend.ingest }));
vi.mock("@/platform/ipc", async (original) => ({
  ...(await original<typeof Ipc>()),
  onIdeEvent: () => () => {},
  commands: {
    wikiSources: backend.sources,
    wikiAddSource: backend.add,
    wikiSourceText: backend.text,
  },
}));
const source = { id: "source-1", kind: "clip", title: "Reference", uri: null, hash: "hash", bytes: 38 };
beforeEach(() => {
  backend.add.mockReset();
  backend.ingest.mockReset();
  backend.sources.mockReset();
  backend.text.mockReset();
  backend.sources.mockResolvedValue({ status: "ok", data: [source] });
  backend.text.mockResolvedValue({ status: "ok", data: "<script>sourceIsData()</script>" });
});

it("keeps untrusted source content as text and starts a real workflow with the chosen space and source", async () => {
  render(<SourcesPanel space="project:one" writable canRun />);
  fireEvent.click(await screen.findByRole("button", { name: "Reference" }));
  expect(await screen.findByText("<script>sourceIsData()</script>")).toBeTruthy();
  expect(document.querySelector("script")).toBeNull();
  fireEvent.click(screen.getByRole("button", { name: "Wiki: Ingest" }));
  await waitFor(() => expect(backend.ingest).toHaveBeenCalledWith("ingest", "project:one", "source-1"));
});

it("preserves a clipping when persistence fails and explains trust restrictions", async () => {
  backend.add.mockResolvedValue({ status: "error", error: { kind: "io", message: "Disk is full", data: null } });
  render(<SourcesPanel space="global" writable canRun={false} />);
  const input = screen.getByLabelText("Source text");
  fireEvent.change(input, { target: { value: "Keep my source" } });
  fireEvent.click(screen.getByRole("button", { name: "Add Source" }));
  await screen.findByRole("alert");
  expect((input as HTMLTextAreaElement).value).toBe("Keep my source");
  expect((screen.getByRole("button", { name: "Wiki: Ingest" }) as HTMLButtonElement).disabled).toBe(true);
  expect(screen.getByText(/Open and trust a project/)).toBeTruthy();
});

it("hides the previous source while loading and renders empty content as a completed response", async () => {
  let complete!: (value: { status: "ok"; data: string }) => void;
  backend.sources.mockResolvedValueOnce({
    status: "ok",
    data: [source, { ...source, id: "source-2", title: "Empty source" }],
  });
  backend.text.mockResolvedValueOnce({ status: "ok", data: "First source content" }).mockImplementationOnce(
    () =>
      new Promise((resolve) => {
        complete = resolve;
      }),
  );
  render(<SourcesPanel space="project:one" writable canRun />);
  fireEvent.click(await screen.findByRole("button", { name: "Reference" }));
  await screen.findByText("First source content");
  fireEvent.click(screen.getByRole("button", { name: "Empty source" }));
  expect(screen.queryByText("First source content")).toBeNull();
  expect(screen.getByText("Loading source…")).toBeTruthy();
  await act(async () => complete({ status: "ok", data: "" }));
  expect(screen.queryByText("Loading source…")).toBeNull();
  expect(screen.getByText("Extracted source text").parentElement?.querySelector("pre")?.textContent).toBe("");
});
