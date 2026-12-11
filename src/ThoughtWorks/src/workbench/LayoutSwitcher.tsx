/**
 * Main toolbar "Layout ▾": the saved layouts to switch to (the active one checked,
 * "modified" once its tool windows changed), Save Current Layout as…, Update, and
 * the default layout. Can be hidden or moved in Customize Main Toolbar.
 */
import { useRef, useState } from "react";
import { BarButton, Icon, Menu, type MenuItem } from "dishui/host";
import { tx } from "@/platform/i18n";
import { T } from "@/platform/i18n/T";
import { validateLayouts } from "@/platform/layoutSettings";
import { useProject } from "@/platform/project";
import {
  AGENTIC_LAYOUT_ID,
  OFFICIAL_LAYOUTS,
  officialLayoutById,
  restoreLayout,
  useActiveLayout,
  useLayoutModified,
} from "./layouts";
import styles from "./TitleBar.module.css";

export const LAYOUT_WIDGET = "workbench.layout";

export function LayoutSwitcher() {
  const [open, setOpen] = useState(false);
  const ref = useRef<HTMLButtonElement>(null);
  const raw = useProject((s) => s.settings?.layouts);
  const activeId = useActiveLayout((s) => s.id);
  const modified = useLayoutModified();
  const { saved, defaultLayout } = validateLayouts(raw);
  const activeOfficial = officialLayoutById(activeId);
  const activeSaved = saved.find((l) => l.id === activeId);
  const activeName = activeOfficial ? tx(activeOfficial.name) : (activeSaved?.name ?? null);

  const items: MenuItem[] = [
    ...(OFFICIAL_LAYOUTS.length ? [{ kind: "header" as const, label: tx("Official Layouts") }] : []),
    ...OFFICIAL_LAYOUTS.map((l): MenuItem => {
      const isDefault = l.id === defaultLayout || (!defaultLayout && l.id === AGENTIC_LAYOUT_ID);
      return {
        id: l.id,
        label: isDefault ? `${tx(l.name)} · ${tx("default")}` : tx(l.name),
        verbatim: true,
        checked: l.id === activeId,
        run: () => void restoreLayout(l.id),
      };
    }),
    ...(saved.length ? [{ kind: "separator" as const }, { kind: "header" as const, label: "Switch Layout" }] : []),
    ...saved.map((l): MenuItem => ({
      id: l.id,
      label: l.id === defaultLayout ? `${l.name} · ${tx("default")}` : l.name,
      verbatim: true,
      checked: l.id === activeId,
      run: () => void restoreLayout(l.id),
    })),
    { kind: "separator" },
    { kind: "action", action: "layout.save" },
    ...(activeSaved ? [{ kind: "action" as const, action: "layout.update", label: tx`Update '${activeSaved.name}'` }] : []),
    { kind: "action", action: "layout.restoreDefault" },
    { kind: "separator" },
    { kind: "action", action: "layout.manage" },
  ];

  return (
    <>
      <BarButton
        ref={ref}
        variant="title"
        className={styles.widget}
        tooltip={tx("Layout")}
        aria-label={tx("Layout")}
        aria-haspopup="menu"
        aria-expanded={open}
        onClick={() => setOpen((v) => !v)}
      >
        <Icon name="layout" size={16} />
        <span className={styles.widgetText}>{activeName ?? <T>Layout</T>}</span>
        {activeName && modified && (
          <span className={styles.layoutModified} aria-label={tx("modified")} title={tx("modified")}>
            •
          </span>
        )}
        <Icon name="chevron-down" size={12} className={styles.chevron} />
      </BarButton>
      <Menu open={open} onClose={() => setOpen(false)} anchor={ref} items={items} aria-label="Layout" />
    </>
  );
}
