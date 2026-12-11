import { Menu, type MenuItem, type PopupAnchor } from "dishui/host";
import { searchHistory } from "@/platform/search";

interface SearchHistoryMenuProps {
  kind: "find" | "replace" | null;
  anchor: PopupAnchor;
  onSelect: (value: string) => void;
  onClose: () => void;
}

export function SearchHistoryMenu({ kind, anchor, onSelect, onClose }: SearchHistoryMenuProps) {
  if (kind === null) return null;

  const replace = kind === "replace";
  const title = replace ? "Recent Replacements" : "Recent Searches";
  const entries = searchHistory(kind);
  const items: MenuItem[] = [
    { kind: "header", label: title },
    ...(entries.length
      ? entries.map((value) => ({
          label: value.replace(/\r\n?|\n/g, " ⏎ "),
          verbatim: true,
          run: () => onSelect(value),
        }))
      : [{ label: replace ? "No recent replacements" : "No recent searches", disabled: true }]),
  ];

  return (
    <Menu
      open
      anchor={anchor}
      aria-label={title}
      items={items}
      iconColumn={false}
      onClose={onClose}
    />
  );
}
