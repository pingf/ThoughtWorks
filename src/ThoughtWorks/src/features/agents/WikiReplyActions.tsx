import { useState } from "react";
import { IconButton } from "dishui/host";
import type { AgentTask } from "@/bindings";
import { notifications } from "@/workbench/contributions";
import { pickItems, promptInput } from "@/workbench/inputDialogs";
import { useProject } from "@/platform/project";
import { applyWikiSuggestion, lintSuggestions, saveWikiAnswer, workflowFromEntries } from "../knowledge/agentWorkflows";
import { isBusy, type ReplyTurn } from "./model";
import { useAgents } from "./store";

/** Available on completed replies; each lint selection starts its own reversible operation. */
export function WikiReplyActions({
  task,
  reply,
  text,
}: {
  task: Pick<AgentTask, "id" | "status"> & { title?: string };
  reply?: ReplyTurn;
  text: string;
}) {
  const entries = useAgents((state) => state.entries.get(task.id));
  const project = useProject((state) => state.project);
  const trusted = !!project?.trusted;
  const workflow = workflowFromEntries(reply ? [reply.prompt] : entries ?? []);
  const [pending, setPending] = useState(false);
  const [savedText, setSavedText] = useState<string | null>(null);
  if (!workflow || isBusy(task.status) || !text.trim()) return null;
  const suggestions = workflow.operation === "lint" ? lintSuggestions(text) : [];
  const report = (error: unknown) => notifications().notify({ level: "error", title: "Wiki workflow failed", body: String(error) });
  const save = async () => {
    if (pending) return;
    setPending(true);
    try {
      const taskTitle = task.title ?? useAgents.getState().tasks.get(task.id)?.title ?? "";
      const title = await promptInput({ title: "Save as Wiki Answer", label: "Title", initial: workflow.query || taskTitle });
      if (!title) return;
      if (useProject.getState().project !== project) throw new Error("The project changed. Open the answer again.");
      await saveWikiAnswer(workflow, text, title);
      setSavedText(text);
    } catch (error) { report(error); }
    finally { setPending(false); }
  };
  const apply = async () => {
    if (pending) return;
    setPending(true);
    try {
      const selected = await pickItems({
        title: "Apply Wiki Suggestion", multiple: false,
        items: suggestions.map((item) => ({ key: item.id, label: item.title, description: item.description })),
      });
      const suggestion = suggestions.find((item) => item.id === selected?.[0]);
      if (!suggestion) return;
      if (useProject.getState().project !== project) throw new Error("The project changed. Open the suggestions again.");
      await applyWikiSuggestion(workflow, suggestion);
    } catch (error) { report(error); }
    finally { setPending(false); }
  };
  return <>
    {workflow.operation === "query" && <IconButton
      icon={savedText === text ? "check" : "save"}
      title={!trusted ? "Trust the project to save a Wiki answer" : savedText === text ? "Saved as Wiki Answer" : "Save as Wiki Answer"}
      size="small" disabled={!trusted || pending || savedText === text} onClick={() => void save()}
    />}
    {suggestions.length > 0 && <IconButton
      icon="check" title={!trusted ? "Trust the project to apply a Wiki suggestion" : "Apply Wiki Suggestion"}
      size="small" disabled={!trusted || pending} onClick={() => void apply()}
    />}
  </>;
}
