/**
 * Settings › Appearance & Behavior › Layouts: the saved layouts (rename, reorder,
 * delete, whether each switches the window chrome too) and the default layout new
 * projects open with. Global only. Saving the current arrangement stays a workbench
 * action (the title bar's Layout menu, Window › Layouts), since only the main window
 * knows it.
 */
import { useState } from "react";
import clsx from "clsx";
import { Checkbox, IconButton, Input } from "dishui/host";
import { tx } from "@/platform/i18n";
import { T } from "@/platform/i18n/T";
import {
  newLayoutId,
  parseFileTypeExtensions,
  uniqueLayoutName,
  type LayoutFileTypeRule,
  type SavedLayoutValid,
} from "@/platform/layoutSettings";
import { useContributions } from "@/workbench/contributions";
import { LAYOUTS_PAGE } from "@/workbench/layoutActions";
import { FLOW_CANVAS_LAYOUT_ID, OFFICIAL_LAYOUTS } from "@/workbench/layouts";
import { Row, Section, Select } from "../components/Form";
import { useSetting } from "../components/context";
import { APPEARANCE_GROUP } from "./behavior";
import type { PageSpec } from "./spec";
import styles from "./Workflow.module.css";

const NAV_BAR_OPTIONS = [
  { value: "top", label: "Top" },
  { value: "statusBar", label: "In Status Bar" },
  { value: "hidden", label: "Don't Show" },
] as const;

function LayoutsEditor() {
  const toolWindows = useContributions((s) => s.toolWindows);
  const [saved, setSaved] = useSetting<SavedLayoutValid[]>("layouts.saved", "global");
  const [defaultLayout, setDefaultLayout] = useSetting<string>("layouts.defaultLayout", "global");
  const [autoSwitchByFileType, setAutoSwitchByFileType] = useSetting<boolean>("layouts.autoSwitchByFileType", "global");
  const [fileTypeRules, setFileTypeRules] = useSetting<LayoutFileTypeRule[]>("layouts.fileTypeRules", "global");
  const [extDrafts, setExtDrafts] = useState<Record<string, string>>({});
  const [selected, setSelected] = useState<string | null>(saved[0]?.id ?? null);
  const current = saved.find((l) => l.id === selected) ?? null;
  const index = current ? saved.indexOf(current) : -1;
  const [nameDraft, setNameDraft] = useState<{ id: string; text: string } | null>(null);
  const draft = current && nameDraft?.id === current.id ? nameDraft.text : (current?.name ?? "");
  const nameError =
    current && nameDraft?.id === current.id
      ? !draft.trim()
        ? tx("Enter a layout name")
        : saved.some((l) => l.id !== current.id && l.name === draft.trim())
          ? tx("A layout with this name exists")
          : null
      : null;

  const update = (patch: Partial<SavedLayoutValid>) => {
    if (current) setSaved(saved.map((l) => (l.id === current.id ? { ...l, ...patch } : l)));
  };
  const remove = () => {
    if (!current) return;
    const rest = saved.filter((l) => l.id !== current.id);
    setSaved(rest);
    if (defaultLayout === current.id) setDefaultLayout("");
    setSelected(rest[Math.min(index, rest.length - 1)]?.id ?? null);
  };
  const move = (d: -1 | 1) => {
    const j = index + d;
    if (index < 0 || j < 0 || j >= saved.length) return;
    const next = [...saved];
    [next[index], next[j]] = [next[j]!, next[index]!];
    setSaved(next);
  };
  const duplicate = () => {
    if (!current) return;
    const copy: SavedLayoutValid = {
      ...structuredClone(current),
      id: newLayoutId(),
      name: uniqueLayoutName(`${current.name} copy`, saved),
    };
    setSaved([...saved.slice(0, index + 1), copy, ...saved.slice(index + 1)]);
    setSelected(copy.id);
  };
  const commitName = () => {
    if (current && nameDraft?.id === current.id && !nameError) update({ name: draft.trim() });
    setNameDraft(null);
  };

  const defaultOptions = [
    { value: "", label: "Built-in layout" },
    ...OFFICIAL_LAYOUTS.map((l) => ({ value: l.id, label: l.name })),
    ...saved.map((l) => ({ value: l.id, label: l.name, verbatim: true })),
  ];
  const ruleLayoutOptions = [
    ...OFFICIAL_LAYOUTS.map((l) => ({ value: l.id, label: l.name })),
    ...saved.map((l) => ({ value: l.id, label: l.name, verbatim: true })),
  ];

  const updateRule = (id: string, patch: Partial<LayoutFileTypeRule>) => {
    setFileTypeRules(fileTypeRules.map((r) => (r.id === id ? { ...r, ...patch } : r)));
  };
  const removeRule = (id: string) => {
    setFileTypeRules(fileTypeRules.filter((r) => r.id !== id));
    setExtDrafts((prev) => {
      const next = { ...prev };
      delete next[id];
      return next;
    });
  };
  const addRule = () => {
    const id = newLayoutId();
    setFileTypeRules([
      ...fileTypeRules,
      { id, extensions: [".sql"], layoutId: FLOW_CANVAS_LAYOUT_ID, enabled: true },
    ]);
  };
  const commitRuleExtensions = (rule: LayoutFileTypeRule) => {
    const raw = extDrafts[rule.id];
    if (raw === undefined) return;
    updateRule(rule.id, { extensions: parseFileTypeExtensions(raw) });
    setExtDrafts((prev) => {
      const next = { ...prev };
      delete next[rule.id];
      return next;
    });
  };

  return (
    <div className={styles.toolsLayout}>
      <Row label="Default layout" hint={<T>New projects open with it; Restore Default Layout switches to it.</T>}>
        <Select<string>
          value={defaultLayout}
          options={defaultOptions}
          onChange={setDefaultLayout}
          aria-label={tx("Default layout")}
        />
      </Row>
      <div className={styles.tableBox}>
        <div className={styles.toolbar} role="toolbar" aria-label={tx("Layout actions")}>
          <IconButton icon="copy" title="Duplicate" size="small" disabled={!current} onClick={duplicate} />
          <IconButton icon="minus" title="Remove" size="small" disabled={!current} onClick={remove} />
          <IconButton icon="arrow-up" title="Move Up" size="small" disabled={index <= 0} onClick={() => move(-1)} />
          <IconButton
            icon="arrow-down"
            title="Move Down"
            size="small"
            disabled={index < 0 || index >= saved.length - 1}
            onClick={() => move(1)}
          />
        </div>
        <div className={styles.toolList} role="listbox" aria-label={tx("Saved layouts")}>
          {saved.length === 0 && (
            <div className={clsx(styles.toolRow, styles.empty)}>
              <T>No saved layouts. Arrange the window, then use Layout › Save Current Layout as… in the toolbar.</T>
            </div>
          )}
          {saved.map((l) => (
            <div
              key={l.id}
              role="option"
              aria-selected={l.id === selected}
              className={clsx(styles.toolRow, l.id === selected && styles.toolRowSelected)}
              onMouseDown={() => setSelected(l.id)}
            >
              <span className={styles.toolName} title={l.name}>
                {l.name}
              </span>
              {l.id === defaultLayout && (
                <span className={styles.toolGroup}>
                  <T>Default</T>
                </span>
              )}
            </div>
          ))}
        </div>
      </div>
      {current && (
        <Section title="Layout">
          <Row label="Name" hint={nameError ?? undefined}>
            <Input
              value={draft}
              aria-label={tx("Layout name")}
              aria-invalid={!!nameError || undefined}
              onChange={(e) => setNameDraft({ id: current.id, text: e.currentTarget.value })}
              onBlur={commitName}
              onKeyDown={(e) => {
                if (e.key === "Enter") commitName();
                if (e.key === "Escape") setNameDraft(null);
              }}
            />
          </Row>
          <Row label="Also switch window chrome">
            <Checkbox
              checked={!!current.chrome}
              aria-label={tx("Also switch window chrome")}
              onChange={(on) =>
                update({
                  chrome: on
                    ? {
                        showMainToolbar: true,
                        showStatusBar: true,
                        showToolWindowBars: true,
                        navigationBar: "statusBar",
                      }
                    : undefined,
                })
              }
            />
          </Row>
          {current.chrome && (
            <>
              {(
                [
                  ["showMainToolbar", "Main toolbar"],
                  ["showStatusBar", "Status bar"],
                  ["showToolWindowBars", "Tool window bars"],
                ] as const
              ).map(([key, label]) => (
                <Row key={key} label={label}>
                  <Checkbox
                    checked={current.chrome![key]}
                    aria-label={tx(label)}
                    onChange={(on) => update({ chrome: { ...current.chrome!, [key]: on } })}
                  />
                </Row>
              ))}
              <Row label="Navigation bar">
                <Select
                  value={current.chrome.navigationBar}
                  options={NAV_BAR_OPTIONS}
                  onChange={(navigationBar) => update({ chrome: { ...current.chrome!, navigationBar } })}
                  aria-label={tx("Navigation bar")}
                />
              </Row>
            </>
          )}
          <Row label="Tool windows">
            <span className={styles.toolGroup}>
              {Object.values(current.toolWindows.visible)
                .map((id) => {
                  const tw = toolWindows.get(id);
                  // The Settings window registers no tool windows: name them by id there.
                  return tw ? (tw.verbatim ? tw.title : tx(tw.title)) : id;
                })
                .join(", ") || tx("None shown")}
            </span>
          </Row>
        </Section>
      )}
      <Section title="Auto-switch layout by file type">
        <Row
          label="Auto-switch when opening matching files"
          hint={<T>Automatically switch to the configured layout when opening matching file extensions (e.g. .flow, .excalidraw).</T>}
        >
          <Checkbox
            checked={autoSwitchByFileType}
            aria-label={tx("Auto-switch when opening matching files")}
            onChange={setAutoSwitchByFileType}
          />
        </Row>
        <div className={styles.tableBox} style={{ opacity: autoSwitchByFileType ? 1 : 0.6 }}>
          <div className={styles.toolbar} role="toolbar" aria-label={tx("File type layout rules")}>
            <IconButton icon="plus" title="Add file type rule" size="small" onClick={addRule} />
          </div>
          <div className={styles.toolList} aria-label={tx("File type layout rules")}>
            {fileTypeRules.length === 0 && (
              <div className={clsx(styles.toolRow, styles.empty)}>
                <T>No file type rules configured.</T>
              </div>
            )}
            {fileTypeRules.map((rule) => {
              const extValue = extDrafts[rule.id] ?? rule.extensions.join(", ");
              return (
                <div
                  key={rule.id}
                  className={styles.toolRow}
                  style={{ display: "grid", gridTemplateColumns: "auto 1fr 180px auto", gap: 8, alignItems: "center" }}
                >
                  <Checkbox
                    checked={rule.enabled}
                    disabled={!autoSwitchByFileType}
                    aria-label={tx("Enable file type rule")}
                    onChange={(enabled) => updateRule(rule.id, { enabled })}
                  />
                  <Input
                    value={extValue}
                    disabled={!autoSwitchByFileType}
                    placeholder=".flow, .excalidraw"
                    aria-label={tx("File extensions")}
                    onChange={(e) => {
                      const value = e.currentTarget.value;
                      setExtDrafts((prev) => ({ ...prev, [rule.id]: value }));
                    }}
                    onBlur={() => commitRuleExtensions(rule)}
                    onKeyDown={(e) => {
                      if (e.key === "Enter") commitRuleExtensions(rule);
                      if (e.key === "Escape") {
                        setExtDrafts((prev) => {
                          const next = { ...prev };
                          delete next[rule.id];
                          return next;
                        });
                      }
                    }}
                  />
                  <Select<string>
                    value={rule.layoutId}
                    disabled={!autoSwitchByFileType}
                    options={ruleLayoutOptions}
                    onChange={(layoutId) => updateRule(rule.id, { layoutId })}
                    aria-label={tx("Target layout")}
                  />
                  <IconButton
                    icon="minus"
                    title="Remove"
                    size="small"
                    disabled={!autoSwitchByFileType}
                    onClick={() => removeRule(rule.id)}
                  />
                </div>
              );
            })}
          </div>
        </div>
      </Section>
    </div>
  );
}

export const LAYOUTS_PAGE_SPEC: PageSpec = {
  id: LAYOUTS_PAGE,
  title: "Layouts",
  group: APPEARANCE_GROUP,
  order: 3,
  keywords: ["tool window layout", "default layout", "perspective", "workspace", "save layout", "file type", ".flow", ".excalidraw"],
  sections: [
    {
      options: [
        {
          kind: "custom",
          label: "Saved layouts",
          keywords: [
            "Default layout",
            "Also switch window chrome",
            "Navigation bar",
            "Status bar",
            "Main toolbar",
            "Auto-switch layout by file type",
            "File extensions",
          ],
          component: LayoutsEditor,
        },
      ],
    },
  ],
};
