/**
 * The team's project configuration: `.thoughtworks/project.export.json` holds the project
 * settings, shared run configurations and project data sources (no secrets), so they can be
 * committed. Export writes it; opening a trusted project whose file changed since it was last
 * exported or imported here offers to import it, never silently.
 */
import type { Action } from "@/platform/actions";
import { tx } from "@/platform/i18n";
import { call, commands } from "@/platform/ipc";
import { useProject } from "@/platform/project";
import { notifications } from "@/workbench/contributions";

const KEY = "app.projectConfig";

function errorText(e: unknown) {
  return e instanceof Error ? e.message : String(e);
}

async function exportConfig() {
  try {
    const path = await call(commands.projectConfigExport());
    notifications().notify({
      level: "info",
      title: "Project configuration exported",
      body: tx`${path} can be committed: it holds no passwords.`,
      key: KEY,
    });
  } catch (e) {
    notifications().notify({ level: "error", title: "Cannot export the project configuration", body: errorText(e), key: KEY });
  }
}

async function importConfig() {
  try {
    const settings = await call(commands.projectConfigImport());
    useProject.setState({ settings });
    notifications().notify({ level: "info", title: "Team configuration imported", key: KEY });
  } catch (e) {
    notifications().notify({ level: "error", title: "Cannot import the team configuration", body: errorText(e), key: KEY });
  }
}

/** Offers the import when the opened project's file changed since it was last exported or imported here. */
async function offerImport() {
  const status = await call(commands.projectConfigStatus()).catch(() => null);
  if (!status?.changed) return;
  notifications().notify({
    level: "info",
    title: "Import team configuration?",
    body: tx`${status.path} has project settings, run configurations and data sources shared by your team.`,
    key: KEY,
    sticky: true,
    actions: [
      { label: "Import", run: () => void importConfig() },
      { label: "Not now", run: () => void call(commands.projectConfigDismiss()).catch(() => undefined) },
    ],
  });
}

export function projectConfigActions(): Action[] {
  return [
    {
      id: "file.exportProjectConfig",
      title: "Export Project Configuration",
      category: "File",
      keywords: ["team settings", "share settings", "project.export.json", "run configurations", "data sources"],
      when: "projectOpen",
      run: exportConfig,
    },
    {
      id: "file.importProjectConfig",
      title: "Import Team Configuration",
      category: "File",
      keywords: ["team settings", "share settings", "project.export.json"],
      when: "projectOpen",
      run: importConfig,
    },
  ];
}

export function installProjectConfigOffer(): () => void {
  const check = () => {
    const project = useProject.getState().project;
    if (project?.trusted && !useProject.getState().lightEdit) void offerImport();
  };
  check();
  return useProject.subscribe((s, prev) => {
    if (s.project?.root !== prev.project?.root || s.project?.trusted !== prev.project?.trusted) check();
  });
}
