import React, { useEffect, useMemo, useRef, useState } from "react";
import { Badge, Button, Switch } from "dishui/core";
import { Copy, Terminal, Trash2 } from "lucide-react";
import type { BuildLogEvent, BuildStateEvent } from "../types";
import { parseAnsiLogLines, stripAnsi } from "../utils/ansi";

export interface TerminalLogViewerProps {
  title: string;
  emptyMessage: string;
  copyLabel: string;
  heightClassName?: string;
  badgeKind: "app" | "plugin";
  runningLabel: string;
  succeededLabel: string;
  failedLabel: string;
  buildState: BuildStateEvent | null;
  running: boolean;
  logs: BuildLogEvent[];
  onCopyText: (text: string, label: string) => void;
  onClearLogs: () => void;
}

export const TerminalLogViewer: React.FC<TerminalLogViewerProps> = ({
  title,
  emptyMessage,
  copyLabel,
  heightClassName = "h-[280px]",
  badgeKind,
  runningLabel,
  succeededLabel,
  failedLabel,
  buildState,
  running,
  logs,
  onCopyText,
  onClearLogs,
}) => {
  const [autoScroll, setAutoScroll] = useState<boolean>(true);
  const [softWrap, setSoftWrap] = useState<boolean>(false);
  const logEndRef = useRef<HTMLDivElement | null>(null);

  const parsedLines = useMemo(() => parseAnsiLogLines(logs), [logs]);

  useEffect(() => {
    if (autoScroll) {
      logEndRef.current?.scrollIntoView({ behavior: "auto", block: "end" });
    }
  }, [logs.length, autoScroll]);

  return (
    <section className="space-y-2.5">
      <div className="flex flex-wrap items-center justify-between gap-2">
        <div className="flex items-center gap-2">
          <Terminal className="size-4 text-base-content/60" />
          <h2 className="text-sm font-semibold text-base-content">{title}</h2>
          {buildState?.kind === badgeKind && (
            <Badge
              size="xs"
              dot
              variant={
                buildState.status === "running"
                  ? "info"
                  : buildState.status === "succeeded"
                    ? "success"
                    : buildState.status === "cancelled"
                      ? "warning"
                      : "error"
              }
            >
              {buildState.status === "running"
                ? runningLabel
                : buildState.status === "succeeded"
                  ? succeededLabel
                  : buildState.status === "cancelled"
                    ? "已取消"
                    : failedLabel}
            </Badge>
          )}
        </div>
        <div className="flex flex-wrap items-center gap-2.5">
          <Switch
            size="xs"
            label="自动换行"
            checked={softWrap}
            onChange={setSoftWrap}
          />
          <Switch
            size="xs"
            label="自动滚底"
            checked={autoScroll}
            onChange={setAutoScroll}
          />
          <Button
            type="button"
            size="xs"
            variant="ghost"
            disabled={logs.length === 0}
            onClick={() =>
              onCopyText(
                logs.map((l) => `[${l.timestamp}] ${stripAnsi(l.line)}`).join("\n"),
                copyLabel,
              )
            }
            leftSection={<Copy className="size-3" />}
          >
            复制日志
          </Button>
          <Button
            type="button"
            size="xs"
            variant="ghost"
            disabled={logs.length === 0 || running}
            onClick={onClearLogs}
            leftSection={<Trash2 className="size-3" />}
          >
            清空
          </Button>
        </div>
      </div>

      <div className={`studio-terminal ${heightClassName} overflow-auto p-3.5 text-xs leading-5`}>
        {logs.length === 0 ? (
          <div className="flex h-full items-center justify-center text-neutral-400">
            {emptyMessage}
          </div>
        ) : (
          <div className={`space-y-0.5 ${softWrap ? "w-full" : "min-w-full w-max"}`}>
            {logs.map((entry, idx) => {
              const segments = parsedLines[idx] ?? [];
              return (
                <div
                  key={`${entry.timestamp}-${idx}`}
                  className={`flex min-h-5 gap-2.5 ${
                    softWrap
                      ? "whitespace-pre-wrap [overflow-wrap:anywhere]"
                      : "whitespace-pre"
                  } ${
                    entry.stream === "system"
                      ? "studio-terminal-line-system"
                      : entry.stream === "stderr"
                        ? "studio-terminal-line-stderr"
                        : "studio-terminal-line-stdout"
                  }`}
                >
                  <span className="shrink-0 select-none text-neutral-500">
                    {entry.timestamp}
                  </span>
                  <span className="min-w-0 flex-1">
                    {segments.length === 0 ? (
                      "\u00A0"
                    ) : (
                      segments.map((seg, segIdx) =>
                        seg.style ? (
                          <span key={segIdx} style={seg.style}>
                            {seg.text}
                          </span>
                        ) : (
                          <React.Fragment key={segIdx}>{seg.text}</React.Fragment>
                        ),
                      )
                    )}
                  </span>
                </div>
              );
            })}
            <div ref={logEndRef} />
          </div>
        )}
      </div>
    </section>
  );
};
