import styles from "./Knowledge.module.css";

/** Returns literal text segments; source markup is never interpreted as HTML. */
export function snippetSegments(text: string, query: string): { text: string; matched: boolean }[] {
  const terms = [...new Set(query.trim().split(/\s+/u).filter(Boolean))].slice(0, 32)
    .sort((a, b) => b.length - a.length).map((term) => term.replace(/[.*+?^${}()|[\]\\]/g, "\\$&"));
  if (!terms.length) return [{ text, matched: false }];
  const pattern = new RegExp(terms.join("|"), "giu");
  const parts: { text: string; matched: boolean }[] = [];
  let start = 0;
  for (const match of text.matchAll(pattern)) {
    const at = match.index ?? 0;
    if (at > start) parts.push({ text: text.slice(start, at), matched: false });
    parts.push({ text: match[0], matched: true });
    start = at + match[0].length;
  }
  if (start < text.length) parts.push({ text: text.slice(start), matched: false });
  return parts;
}

export function highlightedRanges(text: string, ranges: readonly [number, number][]) {
  const characters = Array.from(text);
  const parts: { text: string; matched: boolean }[] = [];
  let offset = 0;
  for (const [from, to] of ranges) {
    const start = Math.max(offset, Math.min(characters.length, from));
    const end = Math.max(start, Math.min(characters.length, to));
    if (start > offset) parts.push({ text: characters.slice(offset, start).join(""), matched: false });
    if (end > start) parts.push({ text: characters.slice(start, end).join(""), matched: true });
    offset = end;
  }
  if (offset < characters.length) parts.push({ text: characters.slice(offset).join(""), matched: false });
  return parts;
}

export function HighlightedSnippet({ text, query, ranges }: { text: string; query: string; ranges?: readonly [number, number][] }) {
  return <>{(ranges ? highlightedRanges(text, ranges) : snippetSegments(text, query)).map((part, index) => part.matched
    // oxlint-disable-next-line react/no-array-index-key -- items may repeat or are positional; index is the stable identity
    ? <mark className={styles.highlight} key={index}>{part.text}</mark> : part.text)}</>;
}
