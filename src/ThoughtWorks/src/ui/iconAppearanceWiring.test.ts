import { readFileSync } from "node:fs";
import ts from "typescript";
import { describe, expect, it } from "vitest";

// This migration spans unrelated feature modules; inspect the wiring without mounting every tool window.
const files = `
agents/AgentsView.tsx
agents/SessionEditor.tsx
analysis/DuplicatesView.tsx
analysis/InspectionView.tsx
build/BuildView.tsx
build-tools/BuildToolView.tsx
build-tools/DependencyAnalyzer.tsx
code-insight/HierarchyView.tsx
code-insight/ProblemsView.tsx
code-insight/UsagesView.tsx
coverage/CoverageView.tsx
database/DatabaseView.tsx
database/ResultsView.tsx
debugger/ui/VariablesView.tsx
deployment/RemoteHostView.tsx
github/create/ChangesPanel.tsx
github/details/ChangesTree.tsx
graphql/GraphQLView.tsx
plugins/views/PluginView.tsx
profiler/ProfilerView.tsx
project-tree/ProjectView.tsx
run/TestTreeView.tsx
search/bookmarks/BookmarksView.tsx
search/find/FindToolWindow.tsx
search/structure/StructureView.tsx
services/ServicesTree.tsx
settings/dialog/SettingsDialog.tsx
settings/keymap/KeymapPage.tsx
settings/languages/ProjectStructurePage.tsx
settings/pages/editor/colorScheme.tsx
settings/pages/editor/inspections.tsx
todo/TodoView.tsx
vcs/CommitView.tsx
vcs/ComparisonTree.tsx
vcs/PathFilterDialog.tsx
vcs/RevisionBrowser.tsx
vcs/log/BranchesPanel.tsx
vcs/log/CommitDetails.tsx
vcs/remoteUi.tsx
vcs/shelf.tsx
`
  .trim()
  .split("\n");
const explicit = new Map([
  ["github/create/ChangesPanel.tsx:ChangesTree", "22"],
  ["search/structure/StructureView.tsx:FileStructureDialog", "POPUP_ROW"],

  ["vcs/remoteUi.tsx:MultiPushDialog", "22"],
]);

describe("iconAppearance → host Tree call sites", () => {
  it.each(files)("wires %s before conditional rendering, keeping explicit heights", (file) => {
    const text = readFileSync(new URL("../features/" + file, import.meta.url), "utf8");
    const source = ts.createSourceFile(file, text, ts.ScriptTarget.Latest, true, ts.ScriptKind.TSX);
    let trees = 0;
    const visit = (node: ts.Node) => {
      if (
        (ts.isJsxSelfClosingElement(node) || ts.isJsxOpeningElement(node)) &&
        node.tagName.getText(source) === "Tree"
      ) {
        trees++;
        let owner: ts.Node | undefined = node.parent;
        while (owner && !ts.isFunctionDeclaration(owner)) owner = owner.parent;
        if (!owner || !ts.isFunctionDeclaration(owner) || !owner.body) throw new Error("Tree owner missing");
        const height = node.attributes.properties.find(
          (attr) => ts.isJsxAttribute(attr) && attr.name.getText(source) === "rowHeight",
        );
        const expected = explicit.get(file + ":" + owner.name?.text);
        expect(height?.getText(source)).toBe("rowHeight={" + (expected ?? "iconRowHeight ?? 24") + "}");
        if (!expected) {
          expect(owner.body.statements[0]?.getText(source)).toBe("const iconRowHeight = useIconRowHeight();");
          expect(text).toContain('import { useIconRowHeight } from "@/ui/iconAppearance";');
        }
      }
      ts.forEachChild(node, visit);
    };
    visit(source);
    expect(trees).toBe(["search/structure/StructureView.tsx", "vcs/shelf.tsx"].includes(file) ? 2 : 1);
  });
});
