import { registerActions } from "@/platform/actions";
import { useProject } from "@/platform/project";
import { lazyComponent } from "@/ui";
import { registerToolWindow, toolWindowService } from "@/workbench/contributions";
import { resetKnowledge } from "./store";

export function activate() {
  const disposeWindow = registerToolWindow({
    id: "knowledge",
    title: "LLM Wiki",
    icon: "toolwindow-wiki",
    anchor: "right",
    defaultCenter: true,
    plainTitle: true,
    requiresProject: false,
    stripe: "shown",
    component: lazyComponent(() => import("./KnowledgeView").then((m) => m.KnowledgeView)),
  });
  const disposeActions = registerActions([
    {
      id: "knowledge.open",
      title: "Open LLM Wiki",
      category: "Knowledge",
      icon: "toolwindow-wiki",
      run: () => toolWindowService().show("knowledge", true),
    },
  ]);
  const disposeProject = useProject.subscribe((state, previous) => {
    if (state.project?.root !== previous.project?.root) resetKnowledge();
  });
  return () => {
    disposeProject();
    disposeActions();
    disposeWindow();
    resetKnowledge();
  };
}
