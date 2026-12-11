import { List, type ListProps } from "dishui/host";
import type { KeyboardEvent, MouseEvent } from "react";
import { rowSelectionMode } from "./rowSelection";

/** Keep modifier selection in the search model while DishUI owns the list and its layout. */
export function SelectionList<T>({
  onSelect,
  ...props
}: ListProps<T> & { onSelect?: (index: number, event: KeyboardEvent | MouseEvent) => void }) {
  return (
    <div
      style={{ display: "contents" }}
      onMouseDownCapture={(event) => {
        if (onSelect && (event.shiftKey || event.metaKey || event.ctrlKey)) event.stopPropagation();
      }}
      onClickCapture={(event) => {
        if (!onSelect || !(event.target instanceof Element)) return;
        const row = event.target.closest<HTMLElement>('[role="option"][data-index]');
        if (!row || !event.currentTarget.contains(row)) return;
        const index = Number(row.dataset.index);
        if (!Number.isInteger(index) || !props.items[index] || props.isSection?.(props.items[index]!)) return;
        onSelect(index, event);
        if (rowSelectionMode(event) !== "single") event.stopPropagation();
      }}
    >
      <List {...props} />
    </div>
  );
}
