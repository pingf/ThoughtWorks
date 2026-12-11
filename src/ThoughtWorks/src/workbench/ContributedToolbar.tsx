/** Plugin action slots in existing editor and main toolbars. */
import { useShallow } from "zustand/react/shallow";
import { useActions } from "@/platform/actions";
import { useContextKeys, evaluateWhen, type ContextValue } from "@/platform/context";
import { VerbatimTextContext } from "@/platform/i18n";
import { IconButton } from "dishui/host";
import { useMenuSlotItems } from "./contributions";
import { keepFocusOnPress } from "./focus";
export function ContributedToolbar({
  slot,
  whenContext,
  defaultArg,
}: {
  slot: string;
  whenContext?: Record<string, ContextValue>;
  defaultArg?: string;
}) {
  const actions = useActions((s) => s.actions);
  const items = useMenuSlotItems((s) => s.slots[slot]);
  const visibleItems = useContextKeys(
    useShallow((ctx) => (items ?? []).filter((i) => evaluateWhen(i.when ?? undefined, whenContext ?? ctx))),
  );
  return (
    <>
      {visibleItems.map((i) => (
          <VerbatimTextContext.Provider key={i.action} value={!!i.verbatim}>
          <IconButton
            icon={actions.get(i.action)?.icon ?? i.icon ?? "plugin"}
            action={i.action}
            actionArg={i.arg ?? defaultArg}
            title={i.label}
            size="small"
            onMouseDown={keepFocusOnPress}
          />
          </VerbatimTextContext.Provider>
        ))}
    </>
  );
}
