/** Window › Layouts actions: save, switch, update, rename, delete, default, manage. */
import { registerActions, executeAction, type Action } from "@/platform/actions";
import { setContext } from "@/platform/context";
import { tx } from "@/platform/i18n";
import { useProject } from "@/platform/project";
import { isDistractionFree, setDistractionFree } from "./distractionFree";
import { chooseItem, promptInput } from "./inputDialogs";
import {
  deleteLayout,
  installLayoutTracking,
  layoutSettings,
  migrateLegacyLayouts,
  renameLayout,
  restoreCurrentLayout,
  restoreDefaultLayout,
  restoreLayout,
  saveCurrentLayout,
  saveLayout,
  setDefaultLayout,
  suggestedLayoutName,
  updateLayout,
  useActiveLayout,
} from "./layouts";
import { confirm } from "./messages";

/** Settings › Appearance & Behavior › Layouts. */
export const LAYOUTS_PAGE = "layouts";

/** The saved layout named by the user in a picker; null when cancelled. */
async function pick(title: string) {
  const { saved } = layoutSettings();
  const name = await chooseItem({
    title,
    items: saved.map((l) => l.name),
    empty: "No saved layouts. Use Save Current Layout as… first.",
  });
  return saved.find((l) => l.name === name) ?? null;
}

/** A layout id passed as the action's argument, else the one the user picks. */
async function target(arg: unknown, title: string) {
  if (typeof arg === "string") {
    const { saved } = layoutSettings();
    return saved.find((l) => l.id === arg) ?? saved.find((l) => l.name === arg) ?? null;
  }
  return pick(title);
}

function layoutActions(): Action[] {
  const exitDistractionFree = () => {
    if (isDistractionFree()) setDistractionFree(false);
  };
  return [
    {
      id: "layout.save",
      title: "Save Current Layout as…",
      description: "Saves the tool windows, toolbar, status bar and navigation bar as a named layout",
      category: "Window",
      icon: "layout",
      keywords: ["tool window layout", "store layout", "workspace layout", "perspective"],
      when: "projectOpen",
      run: async () => {
        const name = await promptInput({
          title: "Save Current Layout as",
          label: "Layout name:",
          initial: suggestedLayoutName(),
          okLabel: "Save",
          hint: tx("A layout with the same name is replaced."),
          validate: (v) => (v.trim() ? null : "Enter a layout name"),
        });
        if (name) await saveLayout(name);
      },
    },
    {
      id: "layout.update",
      title: "Update Current Layout",
      description: "Saves the current arrangement into the layout last switched to",
      category: "Window",
      keywords: ["tool window layout", "overwrite layout"],
      when: "projectOpen && layoutActive",
      run: async () => {
        const id = useActiveLayout.getState().id;
        if (id) await updateLayout(id);
      },
    },
    {
      id: "layout.restoreCurrent",
      title: "Restore Current Layout",
      description: "Restores the active saved layout, or the default layout when none is active.",
      category: "Window",
      keywords: ["tool window layout", "reset"],
      when: "projectOpen",
      run: async () => {
        exitDistractionFree();
        await restoreCurrentLayout();
      },
    },
    {
      id: "layout.saveCurrent",
      title: "Save Changes in Current Layout",
      category: "Window",
      keywords: ["tool window layout", "store layout"],
      when: "projectOpen && layoutActive",
      run: async () => {
        await saveCurrentLayout();
      },
    },
    {
      id: "layout.restore",
      title: "Switch Layout",
      description: "Switches to the saved layout with the id or name `arg`, or asks which one.",
      category: "Window",
      icon: "layout",
      keywords: ["tool window layout", "restore layout", "apply layout"],
      when: "projectOpen",
      run: async ({ arg }) => {
        const layout = await target(arg, "Switch Layout");
        if (!layout) return;
        exitDistractionFree();
        await restoreLayout(layout.id);
      },
    },
    {
      id: "layout.restoreDefault",
      title: "Restore Default Layout",
      description: "Switches to the default layout set in Settings › Layouts, else the built-in one",
      category: "Window",
      keywords: ["tool window layout", "reset"],
      when: "projectOpen",
      run: async () => {
        exitDistractionFree();
        await restoreDefaultLayout();
      },
    },
    {
      id: "layout.setDefault",
      title: "Set Default Layout…",
      description: "Makes the layout with the id `arg` (or one you pick) the one new projects open with",
      category: "Window",
      keywords: ["default layout", "new projects layout"],
      when: "layoutsSaved",
      run: async ({ arg }) => {
        const layout = await target(arg, "Set Default Layout");
        if (layout) await setDefaultLayout(layout.id);
      },
    },
    {
      id: "layout.rename",
      title: "Rename Layout…",
      category: "Window",
      when: "layoutsSaved",
      run: async ({ arg }) => {
        const layout = await target(arg, "Rename Layout");
        if (!layout) return;
        const to = await promptInput({
          title: "Rename Layout",
          label: "New name:",
          initial: layout.name,
          okLabel: "Rename",
          validate: (v) =>
            !v.trim()
              ? "Enter a layout name"
              : layoutSettings().saved.some((l) => l.id !== layout.id && l.name === v.trim())
                ? "A layout with this name exists"
                : null,
        });
        if (to) await renameLayout(layout.id, to);
      },
    },
    {
      id: "layout.delete",
      title: "Delete Layout…",
      category: "Window",
      when: "layoutsSaved",
      run: async ({ arg }) => {
        const layout = await target(arg, "Delete Layout");
        if (
          layout &&
          (await confirm({
            title: "Delete Layout",
            message: tx`Delete the layout '${layout.name}'?`,
            ok: "Delete",
            icon: "warning",
          }))
        )
          await deleteLayout(layout.id);
      },
    },
    {
      id: "layout.manage",
      title: "Manage Layouts…",
      description: "Opens Settings › Layouts: rename, reorder, delete and choose the default layout",
      category: "Window",
      icon: "settings",
      keywords: ["layouts settings", "default layout"],
      run: () => void executeAction("file.settings", LAYOUTS_PAGE),
    },
  ];
}

/** Registers the layout actions and publishes `layoutsSaved` / `layoutActive`; moves imported legacy layouts once. */
export function installLayoutActions(): () => void {
  const publish = () => {
    setContext("layoutsSaved", layoutSettings().saved.length > 0);
    setContext("layoutActive", useActiveLayout.getState().id !== null);
  };
  publish();
  let migrated = false;
  // Only once the user's settings are loaded: names already saved there win.
  const migrate = () => {
    if (migrated || !useProject.getState().settings) return;
    migrated = true;
    void migrateLegacyLayouts().catch((e) => console.warn("cannot move the saved layouts", e));
  };
  migrate();
  const unsubs = [
    useProject.subscribe((s, prev) => {
      if (s.settings?.layouts !== prev.settings?.layouts) publish();
      migrate();
    }),
    useActiveLayout.subscribe(publish),
    installLayoutTracking(),
    registerActions(layoutActions()),
  ];
  return () => unsubs.forEach((u) => u());
}
