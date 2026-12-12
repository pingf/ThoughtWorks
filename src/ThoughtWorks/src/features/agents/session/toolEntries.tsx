import type { AgentEntry, AgentPlanItem } from "@/bindings";
import { useTx } from "@/platform/i18n";
import { basename } from "@/platform/project";
import { Icon, IconButton, Spinner } from "dishui/host";
import { T, copyText, fileIconName } from "@/ui";
import { AnsiStream, spanStyle } from "@/ui/ansi";
import clsx from "clsx";
import { TaskRows, Thinking } from "dishui/ai";
import { memo, useContext, useEffect, useLayoutEffect, useMemo, useRef, useState } from "react";
import { AgentReply } from "../AgentReply";
import styles from "../Session.module.css";
import { useAgentSettings } from "@/platform/agentSettings";
import { formatDuration } from "../conversation";
import { planStatus, thoughtSteps } from "../dishuiModel";
import { Markdown, openPathLink } from "../Markdown";
import { subagentTitle, subagentWorking, type SubagentEntry } from "../model";
import { referenceHover } from "../ReferenceChip";
import { useRevealedText } from "../reveal";
import { toolDuration, toolRun } from "../timeline";
import { cancelTask, useAgents } from "../store";
import { acceptTaskFile, openChangeDiff, rollbackTaskFile } from "./ChangesTab";
import { Fold, FoldedContent, useFoldReveal } from "./Folds";
import { liveTool } from "./conversationRows";
import { ToolKnowledgeTag } from "./AgentKnowledgeChain";
import type { ToolKnowledgeSummary } from "./knowledgeTrace";
import { commandTitle, type RowTask, shortTitle, useNow } from "./shared";

/** A location as the agent reported it: absolute on any platform, or relative to the task's folder. */
const isAbsolute = (path: string) => path.startsWith("/") || /^[A-Za-z]:[\\/]/.test(path) || path.startsWith("\\\\");

const TOOL_ICONS: Record<string, string> = {
  read: "file",
  edit: "edit",
  delete: "minus",
  move: "edit",
  search: "search",
  execute: "terminal",
  fetch: "web",
  think: "todo",
};

/** The first line of reasoning, without its Markdown emphasis: what a folded thought was about. */
export function thoughtPreview(text: string): string {
  const line = text.split("\n").find((l) => l.trim()) ?? "";
  return line
    .replace(/^\s*(#+\s*|[-*]\s+)?/, "")
    .replace(/[*_`]+/g, "")
    .trim();
}

/** The agent's reasoning: open while it streams, folded after, as Settings › Agents › Chat says. */
export function ThoughtEntry({
  task,
  text,
  took,
  working,
  onDiagramDrawn,
}: {
  task: RowTask;
  text: string;
  /** How long the finished thought took, when its times are known. */
  took: number | null;
  working: boolean;
  onDiagramDrawn: () => void;
}) {
  const tx = useTx();
  const { thinking, smoothText } = useAgentSettings();
  const always = useContext(FoldedContent);
  const automatic = thinking === "expanded" || (thinking === "auto" && working);
  const [override, setOverride] = useState<{ automatic: boolean; expanded: boolean } | null>(null);
  const expanded = override?.automatic === automatic ? override.expanded : automatic;
  const { ref: foldRef, onExpandedChange } = useFoldReveal<HTMLDivElement>(expanded);
  const mountSteps = expanded || always || working;
  // Streaming reasoning in view is revealed at the reply's pace; folded, nothing is painted.
  const shown = useRevealedText(text, working && smoothText && expanded);
  useLayoutEffect(() => {
    if (working && expanded) onDiagramDrawn();
  }, [shown, working, expanded, onDiagramDrawn]);
  const steps = useMemo(
    () =>
      thoughtSteps(shown, working).map((step) => ({
        ...step,
        title: mountSteps ? (
          <Markdown text={String(step.title)} streaming={working} cwd={task.cwd} onDiagramDrawn={onDiagramDrawn} />
        ) : (
          ""
        ),
      })),
    [shown, working, mountSteps, task.cwd, onDiagramDrawn],
  );
  return (
    <Thinking
      ref={foldRef}
      className={clsx(styles.thinking, styles.thoughtEntry, thinking === "auto" && working && styles.thoughtLive)}
      mode="reasoning"
      keepMounted={always}
      steps={steps}
      status={working ? "thinking" : "done"}
      title={
        <>
          {working ? (
            <span className={styles.shimmer}>{tx("Thinking")}</span>
          ) : (
            <span className={styles.thoughtPreview}>{thoughtPreview(text) || tx("Reasoning")}</span>
          )}
          {!working && took != null && took >= 1000 && (
            <span className={styles.thoughtTook}>{formatDuration(took)}</span>
          )}
        </>
      }
      expanded={expanded}
      onExpandedChange={(expanded) => {
        onExpandedChange(expanded);
        setOverride({ automatic, expanded });
      }}
    />
  );
}

/**
 * Where the title names `path`: the whitespace-delimited word that ends with its file name
 * ("Read src/pom.xml:12" → `src/pom.xml:12`), or null when the title doesn't name it.
 */
export function pathInTitle(title: string, path: string): { from: number; to: number } | null {
  const name = basename(path);
  if (!name) return null;
  const at = title.lastIndexOf(name);
  if (at < 0) return null;
  const before = title.slice(0, at);
  const from = Math.max(before.lastIndexOf(" "), before.lastIndexOf("\t")) + 1;
  const rest = title.slice(at + name.length);
  const end = rest.search(/\s/);
  return { from, to: at + name.length + (end < 0 ? rest.length : end) };
}

const TOOL_OUTPUT_PREVIEW_LINES = 80;
const TOOL_OUTPUT_PREVIEW_CHARS = 8_000;
const INLINE_DIFF_PREVIEW_LINES = 80;

export function sliceOutputPreview(
  text: string,
  mode: "head" | "tail" = "head",
): {
  truncated: boolean;
  preview: string;
  totalLines: number;
  hiddenLines: number;
} {
  let lines = 1;
  let cutAt = -1;
  for (let i = 0; i < text.length; i++) {
    if (text.charCodeAt(i) === 10) {
      if (lines === TOOL_OUTPUT_PREVIEW_LINES && cutAt === -1) cutAt = i;
      lines++;
    }
    if (cutAt === -1 && i >= TOOL_OUTPUT_PREVIEW_CHARS) {
      cutAt = i;
    }
  }
  if (cutAt === -1 || cutAt >= text.length - 1) {
    return { truncated: false, preview: text, totalLines: lines, hiddenLines: 0 };
  }
  if (mode === "tail") {
    const charFloor = Math.max(0, text.length - TOOL_OUTPUT_PREVIEW_CHARS);
    let lineStart = 0;
    let seenLines = 1;
    for (let i = text.length - 1; i >= charFloor; i--) {
      if (text.charCodeAt(i) === 10) {
        if (seenLines === TOOL_OUTPUT_PREVIEW_LINES) {
          lineStart = i + 1;
          break;
        }
        seenLines++;
      }
    }
    let start = Math.max(charFloor, lineStart);
    if (start === charFloor && charFloor > 0 && text.charCodeAt(start - 1) !== 10) {
      const nextNl = text.indexOf("\n", start);
      if (nextNl !== -1 && nextNl < text.length - 1) {
        start = nextNl + 1;
      }
    }
    const preview = text.slice(start);
    const shownLines = countOutputLines(preview);
    return {
      truncated: true,
      preview,
      totalLines: lines,
      hiddenLines: Math.max(0, lines - shownLines),
    };
  }
  const preview = text.slice(0, cutAt);
  let shownLines = 1;
  for (let i = 0; i < preview.length; i++) {
    if (preview.charCodeAt(i) === 10) shownLines++;
  }
  return {
    truncated: true,
    preview,
    totalLines: lines,
    hiddenLines: Math.max(0, lines - shownLines),
  };
}

function ToolOutput({ text }: { text: string }) {
  if (!text.includes("\x1b")) return text;
  return new AnsiStream().parse(text).map((span, index) => (
    // oxlint-disable-next-line react/no-array-index-key -- ANSI spans follow their order in the output.
    <span key={index} style={spanStyle(span)}>
      {span.text}
    </span>
  ));
}

/** Progressively renders large tool outputs on demand so expanding a big read/command stays instant. */
function ExpandableToolOutput({
  text,
  className,
  tail = false,
  follow = false,
}: {
  text: string;
  className?: string;
  /** Preview the latest lines instead of the head (useful for live command logs). */
  tail?: boolean;
  /** Keep scrolled to the bottom as output streams in, pausing if the reader scrolls up. */
  follow?: boolean;
}) {
  const tx = useTx();
  const expandAll = useContext(FoldedContent);
  const [showFull, setShowFull] = useState(false);
  const preRef = useRef<HTMLPreElement>(null);
  const stickToBottom = useRef(true);
  const info = useMemo(() => sliceOutputPreview(text, tail ? "tail" : "head"), [text, tail]);
  const full = showFull || expandAll || !info.truncated;
  const shown = full ? text : info.preview;

  useLayoutEffect(() => {
    if (!follow || !stickToBottom.current) return;
    const el = preRef.current;
    if (el) el.scrollTop = el.scrollHeight;
  }, [follow, shown]);

  const toggleButton = info.truncated && !expandAll && (
    <button type="button" className={styles.outputExpand} onClick={() => setShowFull((v) => !v)}>
      {showFull
        ? tx("Show less")
        : info.hiddenLines > 0
          ? tx`Show all ${info.totalLines} lines (+${info.hiddenLines} more)`
          : tx`Show full output (${Math.ceil(text.length / 1024)} KB)`}
    </button>
  );

  return (
    <>
      {tail && toggleButton}
      <pre
        ref={preRef}
        className={className}
        onScroll={
          follow
            ? (e) => {
                const el = e.currentTarget;
                stickToBottom.current = el.scrollHeight - el.scrollTop - el.clientHeight <= 24;
              }
            : undefined
        }
      >
        <ToolOutput text={shown} />
      </pre>
      {!tail && toggleButton}
    </>
  );
}

/** Extracts the new-file starting line from a unified diff hunk header (`@@ -a,b +c,d @@`). */
function hunkNewLine(line: string): number | null {
  const m = /^@@\s+-\d+(?:,\d+)?\s+\+(\d+)(?:,\d+)?\s+@@/.exec(line);
  if (!m) return null;
  const n = Number(m[1]);
  return Number.isFinite(n) && n > 0 ? n : null;
}

/** Renders unified diff lines from tool output with theme diff tokens; falls back to plain output. */
function InlineDiffOutput({ text, onOpenLine }: { text: string; onOpenLine?: (line: number) => void }) {
  const tx = useTx();
  const expandAll = useContext(FoldedContent);
  const [showFull, setShowFull] = useState(false);
  const lines = useMemo(() => text.split("\n"), [text]);
  const looksLikeDiff = useMemo(
    () => lines.some((l) => l.startsWith("@@ ") || l.startsWith("+++ ") || l.startsWith("--- ")),
    [lines],
  );
  if (!looksLikeDiff) {
    return <ExpandableToolOutput text={text} className={styles.toolCardOutput} />;
  }
  const truncated = lines.length > INLINE_DIFF_PREVIEW_LINES;
  const visibleLines = showFull || expandAll || !truncated ? lines : lines.slice(0, INLINE_DIFF_PREVIEW_LINES);
  const hiddenLines = lines.length - visibleLines.length;
  return (
    <div className={styles.inlineDiff}>
      {visibleLines.map((line, i) => {
        const isAdd = line.startsWith("+") && !line.startsWith("+++");
        const isDel = line.startsWith("-") && !line.startsWith("---");
        const isHunk = line.startsWith("@@ ");
        const hunkLine = isHunk && onOpenLine ? hunkNewLine(line) : null;
        if (hunkLine !== null && onOpenLine) {
          return (
            <button
              // oxlint-disable-next-line react/no-array-index-key -- diff lines follow their order in output.
              key={i}
              type="button"
              className={clsx(styles.inlineDiffLine, styles.inlineDiffHunk, styles.inlineDiffHunkBtn)}
              title={tx`Open at line ${hunkLine}`}
              onClick={() => onOpenLine(hunkLine)}
            >
              {line}
            </button>
          );
        }
        return (
          <div
            // oxlint-disable-next-line react/no-array-index-key -- diff lines follow their order in output.
            key={i}
            className={clsx(
              styles.inlineDiffLine,
              isAdd && styles.inlineDiffAdd,
              isDel && styles.inlineDiffDel,
              isHunk && styles.inlineDiffHunk,
            )}
          >
            {line || " "}
          </div>
        );
      })}
      {truncated && !expandAll && (
        <button type="button" className={styles.outputExpand} onClick={() => setShowFull((v) => !v)}>
          {showFull ? tx("Show less") : tx`Show all ${lines.length} lines (+${hiddenLines} more)`}
        </button>
      )}
    </div>
  );
}

/** Parses `path:line:snippet` search output lines into clickable IDE jump rows when structured. */
function SearchOutput({ text, cwd }: { text: string; cwd: string }) {
  const rawLines = text.split("\n").filter((l) => l.trim().length > 0);
  const parsed: Array<{ path: string; line: number; snippet: string }> = [];
  for (const raw of rawLines.slice(0, 200)) {
    const m = /^([^\s:][^:\n]*):(\d+):(.*)$/.exec(raw);
    if (!m) break;
    parsed.push({ path: m[1]!, line: Number(m[2]), snippet: m[3]!.trim() });
  }
  // Lines past the parsed matches (a summary, a cap, an unparsable tail) stay as plain output.
  const rest = rawLines.slice(parsed.length).join("\n");
  if (parsed.length === 0 || parsed.length < Math.min(rawLines.length, 3)) {
    return (
      <pre className={styles.output}>
        <ToolOutput text={text} />
      </pre>
    );
  }
  return (
    <div className={styles.searchMatches}>
      {parsed.map((item, i) => {
        const full = isAbsolute(item.path) ? item.path : `${cwd}/${item.path}`;
        return (
          <button
            // oxlint-disable-next-line react/no-array-index-key -- search results follow output order.
            key={`${item.path}:${item.line}:${i}`}
            type="button"
            className={styles.searchMatchRow}
            title={`${item.path}:${item.line}`}
            onClick={() => openPathLink({ path: full, line: item.line })}
          >
            <span className={styles.searchMatchLoc}>
              {basename(item.path)}:{item.line}
            </span>
            <span className={styles.searchMatchText}>{item.snippet}</span>
          </button>
        );
      })}
      {rest && (
        <pre className={styles.searchMatchRest}>
          <ToolOutput text={rest} />
        </pre>
      )}
    </div>
  );
}

export function countOutputLines(text: string): number {
  if (!text) return 0;
  let lines = 1;
  for (let i = 0; i < text.length; i++) {
    if (text.charCodeAt(i) === 10) lines++;
  }
  return lines;
}

/** Synthesizes edit diff metadata for edit/delete/move tools whose agent omitted structured `diffs`. */
export function resolveEditDiffs(
  entry: Pick<Extract<AgentEntry, { type: "tool" }>, "kind" | "diffs" | "locations" | "output">,
): Array<{ path: string; added: number; removed: number }> {
  if (entry.diffs.length > 0) return entry.diffs;
  if (entry.kind !== "edit" && entry.kind !== "delete" && entry.kind !== "move") return [];
  let paths = entry.locations.filter(Boolean);
  if (!paths.length && entry.output) {
    const m = /\bin\s+((?:\/|[A-Za-z]:[\\/])[^\s)]+)/.exec(entry.output);
    if (m?.[1]) paths = [m[1].replace(/[.,;:]+$/, "")];
  }
  if (!paths.length) return [];
  let added = 0;
  let removed = 0;
  if (entry.output) {
    const stat = /\(\+(\d+)\s*\/\s*-(\d+)(?:\s+lines?)?\)/.exec(entry.output);
    if (stat) {
      added = Number(stat[1]) || 0;
      removed = Number(stat[2]) || 0;
    }
  }
  return paths.map((path, index) => ({
    path,
    added: index === 0 ? added : 0,
    removed: index === 0 ? removed : 0,
  }));
}

export const ToolEntry = memo(function ToolEntry({
  task,
  entry,
  knowledge,
  onInspectKnowledge,
}: {
  task: RowTask;
  entry: Extract<AgentEntry, { type: "tool" }>;
  knowledge?: ToolKnowledgeSummary | null;
  onInspectKnowledge?: (nodeId?: string | null) => void;
}) {
  const tx = useTx();
  const { expandToolOutput } = useAgentSettings();
  const live = liveTool(entry);
  const took = toolDuration(entry);
  const run = entry.kind === "execute" ? toolRun(entry) : null;
  // Commands lose the `cd <dir> &&` agents start them with; another folder shows as a tag.
  const commandText = entry.command?.trim() || run?.command || null;
  const fullTitle = (entry.kind === "execute" && commandText) || entry.title || entry.kind;
  const { title, dir } =
    entry.kind === "execute"
      ? commandTitle(task, commandText, fullTitle)
      : { title: shortTitle(task, entry.title || entry.kind), dir: null };
  const isExecuteCard = entry.kind === "execute";
  const editDiffs = useMemo(() => resolveEditDiffs(entry), [entry]);
  const isEditCard = editDiffs.length > 0;
  const isCard = isExecuteCard || isEditCard;
  const isFailed = entry.status === "failed" || (run?.exitCode != null && run.exitCode !== 0);
  const liveChanges = useAgents((s) => (isEditCard ? s.changes.get(task.id) : undefined));
  const quietRef = useRef<HTMLDivElement>(null);
  const hasQuietLocations = !isCard && entry.locations.length > 0;
  useEffect(
    () => (hasQuietLocations && quietRef.current ? referenceHover(quietRef.current) : undefined),
    [hasQuietLocations],
  );
  const openLocation = (path: string, line?: number) =>
    openPathLink({
      path: isAbsolute(path) ? path : `${task.cwd}/${path}`,
      line,
    });
  // Weight 2A: Edit card (rounded bordered card, file icon, diffstat, hover actions, inline diff body).
  if (isEditCard) {
    const primary = editDiffs[0]!;
    const primaryName = basename(primary.path);
    const primaryFull = isAbsolute(primary.path) ? primary.path : `${task.cwd}/${primary.path}`;
    const relFull = shortTitle(task, primary.path);
    const slash = relFull.lastIndexOf("/");
    const relDir = slash > 0 ? relFull.slice(0, slash) : "";
    const liveChange = liveChanges?.find(
      (c) => c.path === primary.path || c.path === primaryFull || c.relPath === relFull,
    );
    const canQuickReview = editDiffs.length === 1 && !live && !isFailed && !!liveChange;
    const editBadgeLabel =
      entry.kind === "delete" ? tx("Deleted") : entry.kind === "move" ? tx("Moved") : tx("Edited");
    const cardHead = (
      <>
        <Icon name={fileIconName(primaryName, primary.path)} size={14} className={styles.toolKindIcon} />
        <button
          type="button"
          className={styles.toolCardFile}
          title={primary.path}
          onClick={(e) => {
            e.preventDefault();
            openLocation(primary.path);
          }}
        >
          {primaryName}
        </button>
        {relDir && <span className={styles.toolCardDir}>{relDir}</span>}
        {editDiffs.map((d) => (
          <button
            key={d.path}
            type="button"
            className={styles.toolDiff}
            title={d.path}
            onClick={(e) => {
              e.preventDefault();
              void openChangeDiff(task, d.path);
            }}
          >
            {editDiffs.length > 1 && <span className={styles.toolCardMultiName}>{basename(d.path)} </span>}
            {d.added > 0 && <span className={styles.added}>+{d.added}</span>}{" "}
            {d.removed > 0 && <span className={styles.removed}>−{d.removed}</span>}
            {d.added === 0 && d.removed === 0 && <span className={styles.muted}>{editBadgeLabel}</span>}
          </button>
        ))}
        {knowledge && <ToolKnowledgeTag summary={knowledge} onInspect={onInspectKnowledge} />}
        <span className={styles.toolEnd}>
          {live && <Spinner size={10} className={styles.toolSpinner} label={tx("Running")} />}
          {!live && isFailed && <Icon name="error" size={12} className={styles.toolFailedIcon} />}
          <span className={styles.toolCardAction}>
            {canQuickReview && task.isolation === "worktree" && (
              <IconButton
                size="small"
                icon="check"
                title="Accept Changes"
                onClick={(e) => {
                  e.preventDefault();
                  e.stopPropagation();
                  void acceptTaskFile(task, liveChange.relPath);
                }}
              />
            )}
            {canQuickReview && (
              <IconButton
                size="small"
                icon="revert"
                title={
                  task.expiredCheckpoints?.baseline
                    ? "File rollback is unavailable because this checkpoint expired."
                    : "Rollback Changes"
                }
                disabled={task.expiredCheckpoints?.baseline}
                onClick={(e) => {
                  e.preventDefault();
                  e.stopPropagation();
                  void rollbackTaskFile(task, liveChange.relPath);
                }}
              />
            )}
            <IconButton
              size="small"
              icon="external-link"
              title="Open Diff"
              onClick={(e) => {
                e.preventDefault();
                e.stopPropagation();
                void openChangeDiff(task, primary.path);
              }}
            />
          </span>
        </span>
      </>
    );
    const cardClass = clsx(styles.process, styles.toolEntry, styles.toolCard, isFailed && styles.toolCardFailed);
    if (!entry.output) {
      return (
        <div className={cardClass}>
          <div className={styles.toolCardHeader}>{cardHead}</div>
        </div>
      );
    }
    return (
      <div className={cardClass}>
        <Fold
          className={styles.toolDetails}
          open={live || expandToolOutput}
          summary={
            <summary className={styles.toolCardHeader}>
              <Icon name="chevron-right" size={12} className={styles.toolChevron} />
              {cardHead}
            </summary>
          }
        >
          <InlineDiffOutput
            text={entry.output}
            onOpenLine={editDiffs.length === 1 ? (line) => openLocation(primary.path, line) : undefined}
          />
        </Fold>
      </div>
    );
  }

  // Weight 2B: Execute / Terminal card (command header, exit code, duration, Copy Command action).
  if (isExecuteCard) {
    const termHead = (
      <>
        <Icon name="terminal" size={14} className={styles.toolKindIcon} />
        {dir && !entry.description && (
          <span className={styles.toolDir} title={dir}>
            <Icon name="folder" size={11} className={styles.toolDirIcon} />
            <span className={styles.toolDirName}>{basename(dir)}</span>
          </span>
        )}
        <span
          className={clsx(styles.toolTitle, !entry.description && styles.toolCardCommand)}
          title={entry.description || fullTitle}
        >
          {entry.description || title}
        </span>
        {run?.exitCode != null && run.exitCode !== 0 && (
          <span className={styles.exitCode} title={tx("Exit code")}>
            {run.exitCode}
          </span>
        )}
        {knowledge && <ToolKnowledgeTag summary={knowledge} onInspect={onInspectKnowledge} />}
        <span className={styles.toolEnd}>
          {took != null && took >= 1000 && <span className={styles.muted}>{formatDuration(took)}</span>}
          {live && <Spinner size={10} className={styles.toolSpinner} label={tx("Running")} />}
          {!live && isFailed && <Icon name="error" size={12} className={styles.toolFailedIcon} />}
          {(!entry.description || commandText) && (
            <span className={styles.toolCardAction}>
              <IconButton
                size="small"
                icon="copy"
                title="Copy Command"
                onClick={(e) => {
                  e.preventDefault();
                  e.stopPropagation();
                  void copyText(fullTitle);
                }}
              />
            </span>
          )}
        </span>
      </>
    );
    const cardClass = clsx(
      styles.process,
      styles.toolEntry,
      styles.toolCard,
      styles.commandCard,
      isFailed && styles.toolCardFailed,
    );
    if (!commandText && !entry.output) {
      return (
        <div className={cardClass}>
          <div className={styles.toolCardHeader}>{termHead}</div>
        </div>
      );
    }
    return (
      <div className={cardClass}>
        <Fold
          className={styles.toolDetails}
          id={`command:${entry.id}`}
          open={expandToolOutput}
          // A `!` command the user ran from the composer: its output is what they asked for.
          defaultOpen={entry.id.startsWith("shell-")}
          summary={
            <summary className={styles.toolCardHeader}>
              <Icon name="chevron-right" size={12} className={styles.toolChevron} />
              {termHead}
            </summary>
          }
        >
          <div className={styles.terminalBlock}>
            {commandText && (
              <pre className={styles.terminalCommand}>
                <span className={styles.prompt}>$</span> {commandText}
              </pre>
            )}
            {run?.output && (
              <ExpandableToolOutput
                text={run.output}
                className={styles.terminalOutput}
                tail={live}
                follow={live}
              />
            )}
          </div>
        </Fold>
      </div>
    );
  }

  // Weight 1: Quiet single-line tool (read, search, fetch, think, other).
  // No completed checkmark, duration tucked into tooltip, hover-only chevron.
  const locations = entry.locations.slice(0, 3);
  const named = locations.map((path) => ({ path, span: pathInTitle(title, path) }));
  const inTitle = named.find((n) => n.span);
  const links = named.filter((n) => !n.span).map((n) => n.path);
  const rowTooltip = took != null ? `${fullTitle} (${formatDuration(took)})` : fullTitle;
  const resolveAbs = (path: string) => (isAbsolute(path) ? path : `${task.cwd}/${path}`);
  const resolveRel = (path: string) => {
    const abs = resolveAbs(path);
    const normCwd = task.cwd.replace(/[\\/]+$/, "");
    if (normCwd && (abs.startsWith(`${normCwd}/`) || abs.startsWith(`${normCwd}\\`))) {
      return abs.slice(normCwd.length + 1);
    }
    return basename(path.replace(/[\\/]+$/, "")) || path;
  };
  const quietIcon = (() => {
    const primaryLoc = locations[0];
    if (
      primaryLoc &&
      (entry.kind === "read" || entry.kind === "edit" || entry.kind === "delete" || entry.kind === "move")
    ) {
      const isDir = primaryLoc.endsWith("/") || primaryLoc.endsWith("\\");
      const clean = primaryLoc.replace(/[\\/]+$/, "");
      return isDir ? "folder" : fileIconName(basename(clean), clean);
    }
    return TOOL_ICONS[entry.kind] ?? "run";
  })();
  const head = (
    <>
      <Icon name={quietIcon} size={13} className={styles.toolKindIcon} />
      <span className={styles.toolTitle} title={rowTooltip}>
        {inTitle?.span ? (
          <>
            {title.slice(0, inTitle.span.from)}
            <button
              type="button"
              className={styles.toolTitlePath}
              title={inTitle.path}
              data-ref-path={resolveAbs(inTitle.path)}
              data-ref-rel={resolveRel(inTitle.path)}
              onClick={(e) => {
                e.preventDefault();
                openLocation(inTitle.path);
              }}
            >
              {title.slice(inTitle.span.from, inTitle.span.to)}
            </button>
            {title.slice(inTitle.span.to)}
          </>
        ) : (
          title
        )}
      </span>
      {links.map((path) => (
        <button
          key={path}
          type="button"
          className={styles.toolPath}
          title={path}
          data-ref-path={resolveAbs(path)}
          data-ref-rel={resolveRel(path)}
          onClick={(e) => {
            e.preventDefault();
            e.stopPropagation();
            openLocation(path);
          }}
        >
          {basename(path)}
        </button>
      ))}
      {knowledge && <ToolKnowledgeTag summary={knowledge} onInspect={onInspectKnowledge} />}
      <span className={styles.toolEnd}>
        {!live && entry.output && (() => {
          const lineCount = countOutputLines(entry.output);
          return lineCount > 1 ? <span className={styles.toolOutputHint}>{tx`${lineCount} lines`}</span> : null;
        })()}
        {live && <Spinner size={10} className={styles.toolSpinner} label={tx("Running")} />}
        {!live && isFailed && <Icon name="error" size={12} className={styles.toolFailedIcon} />}
      </span>
    </>
  );
  const className = clsx(styles.process, styles.toolEntry, !isCard && styles.toolQuiet);
  if (!entry.output)
    return (
      <div ref={quietRef} className={className}>
        <div className={styles.tool}>
          <span className={styles.toolChevronSpacer} aria-hidden="true" />
          {head}
        </div>
      </div>
    );
  return (
    <div ref={quietRef} className={className}>
      <Fold
        className={styles.toolDetails}
        open={live || expandToolOutput}
        summary={
          <summary className={styles.tool}>
            <Icon name="chevron-right" size={12} className={clsx(styles.toolChevron, styles.toolChevronHover)} />
            {head}
          </summary>
        }
      >
        {entry.kind === "search" ? (
          <SearchOutput text={entry.output} cwd={task.cwd} />
        ) : (
          <ExpandableToolOutput text={entry.output} className={styles.output} />
        )}
      </Fold>
    </div>
  );
});

function SubagentStatusIcon({ status }: { status: SubagentEntry["status"] }) {
  switch (status) {
    case "running":
      return <Spinner size={11} />;
    case "needsInput":
      return <Icon name="warning" size={13} label="Needs input" />;
    case "done":
      return <Icon name="check" size={13} className={styles.done} label="Done" />;
    case "cancelled":
      return <Icon name="minus" size={13} className={styles.muted} label="Stopped" />;
    case "failed":
      return <Icon name="close" size={13} className={styles.removed} label="Failed" />;
  }
}

/** A subagent in its parent's conversation: what it does, its latest step, what it was asked and answered. */
export function SubagentCard({
  task,
  entry,
  onOpen,
  onDiagramDrawn,
}: {
  task: RowTask;
  entry: SubagentEntry;
  onOpen: () => void;
  onDiagramDrawn: () => void;
}) {
  const tx = useTx();
  const working = subagentWorking(entry.status);
  const now = useNow(working ? 1000 : 60_000);
  const time = entry.startedMs == null ? null : (entry.endedMs ?? now) - entry.startedMs;
  const title = subagentTitle(entry);
  return (
    <div className={styles.subagent}>
      <div className={styles.subagentHead}>
        <button
          type="button"
          className={styles.subagentOpen}
          onClick={onOpen}
          title={tx("Open the subagent's conversation")}
        >
          <SubagentStatusIcon status={entry.status} />
          <Icon name="toolwindow-agents" size={14} className={styles.muted} />
          <span className={styles.subagentTitle}>{title}</span>
          {entry.description && entry.description !== title && (
            <span className={styles.subagentDescription}>{entry.description}</span>
          )}
          <span className={styles.subagentMeta}>
            {[
              entry.tools > 0 && `${entry.tools} ${tx(entry.tools === 1 ? "tool call" : "tool calls")}`,
              time != null && formatDuration(Math.max(0, time)),
            ]
              .filter(Boolean)
              .join(" · ")}
          </span>
          <Icon name="chevron-right" size={12} className={styles.muted} />
        </button>
        {working && entry.cancellable && (
          <IconButton
            icon="stop"
            title="Stop Subagent"
            size="small"
            onClick={() => void cancelTask(task.id, entry.id)}
          />
        )}
      </div>
      {working && entry.activity && (
        <div className={styles.subagentActivity} title={entry.activity}>
          {shortTitle(task, entry.activity)}
        </div>
      )}
      {entry.error && (
        <div className={styles.error} role="alert">
          <Icon name="error" size={14} />
          <span>{entry.error}</span>
        </div>
      )}
      {entry.prompt && (
        <Fold
          className={styles.subagentSection}
          summary={
            <summary>
              <T>Task</T>
            </summary>
          }
        >
          <div className={styles.thoughtText}>{entry.prompt}</div>
        </Fold>
      )}
      {entry.reply && (
        <Fold
          className={styles.subagentSection}
          summary={
            <summary>
              <T>Result</T>
            </summary>
          }
        >
          <div className={styles.subagentReply}>
            <AgentReply
              text={entry.reply}
              streaming={working}
              cwd={task.cwd}
              task={task}
              onDiagramDrawn={onDiagramDrawn}
            />
          </div>
        </Fold>
      )}
    </div>
  );
}

/**
 * Steps of an agent plan, shared between the inline fold and the composer activity drawer:
 * DishUI task rows in their list view, at IDE row height.
 */
export function PlanList({ items }: { items: readonly AgentPlanItem[] }) {
  const tx = useTx();
  const tasks = useMemo(
    () => items.map((item, i) => ({ id: String(i), title: item.content, status: planStatus(item.status) })),
    [items],
  );
  return (
    <TaskRows
      className={styles.planRows}
      view="list"
      tasks={tasks}
      labels={{
        status: {
          pending: tx("Pending"),
          running: tx("Running"),
          completed: tx("Done"),
          failed: tx("Failed"),
        },
      }}
    />
  );
}

/** A quiet collapsible row for an agent's plan update, expandable to inspect every step. */
export const PlanEntry = memo(function PlanEntry({
  items,
  foldId,
}: {
  items: readonly AgentPlanItem[];
  foldId?: string;
}) {
  const tx = useTx();
  if (!items.length) return null;
  const done = items.filter((item) => item.status === "completed").length;
  const current =
    items.find((item) => item.status === "in_progress") ?? items.find((item) => item.status !== "completed") ?? null;
  const label = tx`Plan ${done}/${items.length}`;
  const fullSummary = current ? `${label} · ${current.content}` : label;
  return (
    <div className={styles.toolEntry}>
      <Fold
        id={foldId}
        className={styles.toolDetails}
        summary={
          <summary className={styles.tool}>
            <Icon name="chevron-right" size={12} className={styles.toolChevron} />
            <Icon name="todo" size={13} className={styles.toolKindIcon} />
            <span className={styles.planSummaryLabel}>{label}</span>
            {current && (
              <>
                <span className={styles.planSummarySep} aria-hidden="true">
                  ·
                </span>
                <span className={styles.planSummaryCurrent} title={fullSummary}>
                  {current.content}
                </span>
              </>
            )}
          </summary>
        }
      >
        <div className={styles.planBody}>
          <PlanList items={items} />
        </div>
      </Fold>
    </div>
  );
});

/** The subagents of the conversation still at work, to look in on. */
export function WorkingSubagents({ entries, onOpen }: { entries: AgentEntry[] | null; onOpen: (id: string) => void }) {
  const tx = useTx();
  const working = (entries ?? []).filter((e): e is SubagentEntry => e.type === "subagent" && subagentWorking(e.status));
  if (!working.length) return null;
  return (
    <div className={styles.subagentStrip} aria-label={tx("Subagents at work")}>
      {working.map((e) => (
        <button
          key={e.id}
          type="button"
          className={styles.subagentChip}
          onClick={() => onOpen(e.id)}
          title={e.activity ?? undefined}
        >
          <SubagentStatusIcon status={e.status} />
          <span className={styles.subagentChipTitle}>{subagentTitle(e)}</span>
        </button>
      ))}
    </div>
  );
}
