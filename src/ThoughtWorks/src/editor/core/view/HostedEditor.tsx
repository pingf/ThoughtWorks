/**
 * Embedded (non-tab) editors on top of DishUI's CodeEditor in host mode: diff panes, merge
 * sides, notebook cells, code previews. The caller still builds its own EditorState and
 * extensions and drives the view through the ref; CodeEditor provides the editor surface.
 */
import { useLayoutEffect, useRef, useState, type CSSProperties, type RefObject } from "react";
import type { EditorState } from "@codemirror/state";
import type { EditorView } from "@codemirror/view";
import { CodeEditor, type CodeEditorHost } from "dishui/code-editor";

export interface HostedEditorProps {
  /** Initial state; read when the view is created (mount, or when `generation` changes). */
  state: () => EditorState;
  /** Receives the view after creation and `null` before it is destroyed. */
  viewRef?: RefObject<EditorView | null>;
  /** Called after creation; the returned function runs before destruction (e.g. to save `view.state`). */
  onView?: (view: EditorView) => void | (() => void);
  /** Changing it destroys the view and creates a new one from `state()`. */
  generation?: unknown;
  /** `auto`: grow with the content (cells, previews with their own max height). Default fills the parent. */
  height?: string;
  /** Receives the outer container element (e.g. to anchor popups at an embedded field). */
  containerRef?: RefObject<HTMLDivElement | null>;
  className?: string;
  style?: CSSProperties;
}

export function HostedEditor({ generation, ...props }: HostedEditorProps) {
  // A new key per generation remounts CodeEditor, which creates a fresh view from the host.
  const [keys] = useState(() => new Map<unknown, number>());
  if (!keys.has(generation)) keys.set(generation, keys.size);
  return <HostedEditorView key={keys.get(generation)} {...props} />;
}

function HostedEditorView({
  state,
  viewRef,
  onView,
  height = "100%",
  containerRef,
  className,
  style,
}: Omit<HostedEditorProps, "generation">) {
  const latest = useRef({ viewRef, onView });
  useLayoutEffect(() => {
    latest.current = { viewRef, onView };
  });
  // Built once per mount: the parent remounts this view when generation changes.
  const [host] = useState<CodeEditorHost>(() => ({
    state: state(),
    onViewCreated: (view) => {
      const { viewRef: ref, onView: created } = latest.current;
      if (ref) ref.current = view;
      const release = created?.(view);
      return () => {
        if (typeof release === "function") release();
        if (ref && ref.current === view) ref.current = null;
      };
    },
  }));
  return (
    <div ref={containerRef} className={className} style={{ display: "flex", flexDirection: "column", minHeight: 0, ...style }}>
      <CodeEditor host={host} height={height} bordered={false} className="tw-hosted-editor" />
    </div>
  );
}
