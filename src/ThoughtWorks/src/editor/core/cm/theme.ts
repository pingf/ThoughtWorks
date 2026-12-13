/**
 * Editor look & feel after PyCharm's new UI (Islands): white editor island,
 * right-aligned muted line numbers (caret row darker), a hairline between the
 * gutter and the text, thin VCS bars, fold chevrons on gutter hover, caret
 * row tint across gutter and text. Colours only via tokens; editor-specific
 * ones are read through `--editor-*` locals with fallbacks to the base tokens.
 */
import { EditorView } from "@codemirror/view";
import type { Extension } from "@codemirror/state";
import { BRACKET_COLORS } from "./rainbowBrackets";
import { LINE_INSET, LINE_INSET_VAR } from "./lineInset";
import { GUIDE_COLORS } from "./indentGuides";
import { inlineBackground, inlineFramedFallback, inlineFramedModern } from "./inlineBg";

/** How much of its palette colour a rainbow indent guide takes. */
const RAINBOW_GUIDE_STRENGTH = "55%";

/** How much of its colour a filled indent step (Fill indent levels) takes: faint, under the text. */
const RAINBOW_FILL_STRENGTH = "15%";

/** How much of its colour the filled caret / matched-brace step takes: still a highlight. */
const RAINBOW_FILL_HIGHLIGHT_STRENGTH = "35%";

/**
 * The editor's own I-beam, for Windows: WebView2's GPU compositing drops the inverted (Aero)
 * system pointer once the editor scrolls, leaving a bar that shows on dark text only. This one
 * is drawn rather than inverted — a white bar inside a dark outline — so it reads on either
 * background and does not depend on the compositor (#8458).
 */
const I_BEAM =
  "url(\"data:image/svg+xml,%3Csvg xmlns='http://www.w3.org/2000/svg' width='24' height='32' viewBox='0 0 24 32'%3E%3Cpath d='M12 4v24M7 4h10M7 28h10' fill='none' stroke='%23000' stroke-width='5' stroke-linecap='round'/%3E%3Cpath d='M12 4v24M7 4h10M7 28h10' fill='none' stroke='%23fff' stroke-width='2' stroke-linecap='round'/%3E%3C/svg%3E\") 12 16, text";

/** The CSS `cursor` the editor uses on Windows ([`I_BEAM`] with `text` as its fallback). */
export const WINDOWS_TEXT_CURSOR = I_BEAM;

const windowsTextCursor = EditorView.theme({ ".cm-content": { cursor: I_BEAM } });

/** On Windows the editor draws its I-beam ([`I_BEAM`]); elsewhere the system pointer is kept. */
export function textCursorFor(os: string): Extension {
  return os === "windows" ? windowsTextCursor : [];
}

/** The `--editor-*` locals of `findStyles`, for the `&` rule. */
export const findLocals = {
  "--editor-search": "var(--bg-search-match, color-mix(in srgb, var(--warning) 30%, transparent))",
  "--editor-search-current": "var(--bg-search-match-current, color-mix(in srgb, var(--warning) 48%, transparent))",
};

const FIND_CURRENT_FRAME = "color-mix(in srgb, var(--editor-search-current) 60%, var(--fg-strong))";

/** Find in file highlights (cm/find.ts), also for viewers with their own theme (diff). */
export const findStyles = {
  ".cm-thoughtworks-findMatch": {
    ...inlineBackground("var(--editor-search)"),
    color: "var(--fg-search-match, inherit)",
    // Its own colour, over the text fill of an identifier highlight around the match.
    WebkitTextFillColor: "currentcolor",
    borderRadius: "2px",
  },
  ".cm-thoughtworks-findExcluded": {
    textDecoration: "line-through",
    textDecorationColor: "var(--fg-muted)",
  },
  ".cm-thoughtworks-findScope": inlineBackground(
    "var(--editor-selection-inactive, var(--bg-editor-selection-inactive))",
  ),
  ".cm-thoughtworks-findMatch-current": {
    ...inlineFramedFallback("var(--editor-search-current)", FIND_CURRENT_FRAME),
    color: "var(--fg-search-match, inherit)",
  },
  "@supports (height: 1lh)": {
    ".cm-thoughtworks-findMatch-current": inlineFramedModern("var(--editor-search-current)", FIND_CURRENT_FRAME),
  },
};

/** Marks colour text with an inherited text fill; widgets inside them keep their own colours. */
export const markWidgetStyles = {
  '.cm-content [contenteditable="false"]': { WebkitTextFillColor: "currentcolor" },
};

/** The caret and Settings › Editor › General › Appearance caret options (`caretExtension`), also for viewers. */
export const caretStyles = {
  ".cm-cursor, .cm-dropCursor": {
    borderLeft: "2px solid var(--caret, var(--fg-strong))",
    marginLeft: "-1px",
  },
  // Use block caret (Settings › Editor › General › Appearance)
  "&.cm-thoughtworks-blockCaret .cm-cursor": {
    borderLeft: "none",
    width: "1ch",
    marginLeft: "0",
    background: "color-mix(in srgb, var(--caret, var(--fg-strong)) 55%, transparent)",
  },
  // Use smooth caret blinking: fade through CodeMirror's blink keyframes instead of stepping; rounded caret.
  "&.cm-thoughtworks-smoothCaretBlink.cm-focused > .cm-scroller > .cm-cursorLayer": {
    animationTimingFunction: "cubic-bezier(0.7, 0, 0.3, 1)",
  },
  "&.cm-thoughtworks-smoothCaretBlink .cm-cursor": { borderRadius: "1px" },
  "&.cm-thoughtworks-smoothCaretBlink.cm-thoughtworks-blockCaret .cm-cursor": { borderRadius: "2px" },
  // Use smooth caret movement: Snappy lands at once and settles, Gliding travels visibly.
  "&.cm-thoughtworks-caretMotion-snappy": { "--thoughtworks-caret-motion": "110ms cubic-bezier(0.16, 1, 0.3, 1)" },
  "&.cm-thoughtworks-caretMotion-gliding": { "--thoughtworks-caret-motion": "180ms cubic-bezier(0.45, 0, 0.25, 1)" },
  ".cm-cursorLayer.cm-thoughtworks-caretGlide > .cm-cursor": {
    transition:
      "left var(--thoughtworks-caret-motion), top var(--thoughtworks-caret-motion), width var(--thoughtworks-caret-motion), height var(--thoughtworks-caret-motion)",
  },
  "@media (prefers-reduced-motion: reduce)": {
    ".cm-cursorLayer.cm-thoughtworks-caretGlide > .cm-cursor": { transition: "none" },
  },
};

export const EDITOR_BRACE = "var(--bg-matched-brace, color-mix(in srgb, var(--accent) 22%, transparent))";

/** Matching-bracket marks (cm/setup.ts `braceMatching`), also for the VCS viewers. */
export const bracketStyles = {
  // IDEA's MATCHED_BRACE_ATTRIBUTES (bold in dark schemes only) and MATCHED_TAG_NAME (never bold).
  ".cm-matchingBracket, &.cm-focused .cm-matchingBracket": {
    ...inlineBackground("var(--editor-brace)"),
    color: "inherit",
    fontWeight: "var(--matched-brace-weight, var(--fw-code-bold, 700))",
    borderRadius: "1px",
  },
  ".cm-matchingTag, &.cm-focused .cm-matchingTag": {
    ...inlineBackground("var(--bg-matched-tag, var(--editor-brace))"),
    fontWeight: "inherit",
  },
  ".cm-nonmatchingBracket, &.cm-focused .cm-nonmatchingBracket": {
    color: "var(--danger)",
    ...inlineBackground("color-mix(in srgb, var(--danger) 14%, transparent)"),
  },
};

/** The error stripe and scrollbar lane (cm/lanes.ts), also for the VCS viewers. */
export const overviewStyles = {
  ".cm-thoughtworks-overview": {
    position: "absolute",
    top: "0",
    right: "0",
    bottom: "0",
    width: "12px",
    cursor: "default",
    zIndex: "3",
  },
  ".cm-thoughtworks-overviewMark": {
    position: "absolute",
    left: "3px",
    width: "6px",
    minHeight: "3px",
    borderRadius: "1px",
    pointerEvents: "auto",
    cursor: "pointer",
  },
  ".cm-thoughtworks-overviewMark-thin": { left: "4px", width: "4px", minHeight: "2px" },
  ".cm-thoughtworks-overviewMark-full": { left: "0", width: "100%", minHeight: "2px", borderRadius: "0" },
  // The scrollbar thumb wins over the marks under it (cm/lanes.ts, #752).
  ".cm-thoughtworks-overview-onThumb .cm-thoughtworks-overviewMark": { pointerEvents: "none" },
  // The lane owns the scrollbar and its thumb (cm/lanes.ts): the native one is hidden so a press
  // on the scrollbar can never reach the text layer and start a text selection.
  "&.cm-thoughtworks-withOverview .cm-scroller::-webkit-scrollbar:vertical": { width: "0" },
  ".cm-thoughtworks-overviewThumb": {
    position: "absolute",
    top: "0",
    right: "2px",
    width: "6px",
    borderRadius: "3px",
    background: "var(--scrollbar-thumb)",
    pointerEvents: "auto",
    cursor: "default",
    willChange: "transform",
  },
  ".cm-thoughtworks-overview-onThumb .cm-thoughtworks-overviewThumb": { background: "var(--scrollbar-thumb-hover)" },
  ".cm-thoughtworks-overviewCaret": {
    position: "absolute",
    left: "2px",
    right: "2px",
    height: "2px",
    pointerEvents: "none",
    background: "color-mix(in srgb, var(--fg) 30%, transparent)",
  },
};

export const thoughtworksTheme = EditorView.theme({
  // Not on "&": the tooltip container in `body` carries the theme classes too.
  "&.cm-editor": { height: "100%" },
  "&": {
    backgroundColor: "var(--bg-editor, var(--bg-island, var(--bg-app)))",
    color: "var(--fg-editor, var(--fg))",
    "--editor-line-number": "var(--fg-line-number, var(--fg-gutter))",
    "--editor-line-number-current": "var(--fg-line-number-current, var(--fg-muted))",
    "--editor-gutter-border": "var(--border-gutter, var(--border))",
    "--editor-caret-row": "var(--bg-current-line)",
    "--editor-selection": "var(--bg-editor-selection, color-mix(in srgb, var(--accent) 24%, transparent))",
    "--editor-selection-inactive":
      "var(--bg-editor-selection-inactive, color-mix(in srgb, var(--accent) 14%, transparent))",
    "--editor-indent-guide": "var(--border-indent-guide, var(--border))",
    "--thoughtworks-guide": "linear-gradient(var(--editor-indent-guide), var(--editor-indent-guide))",
    // The guide the caret is on (IDEA's Selected indent guide).
    "--editor-indent-guide-active": "var(--border-indent-guide-active, var(--editor-indent-guide))",
    "--thoughtworks-guide-active": "linear-gradient(var(--editor-indent-guide-active), var(--editor-indent-guide-active))",
    // The guide of the block whose braces match at the caret (IDEA's Matched braces indent guide).
    "--editor-indent-guide-brace":
      "var(--border-indent-guide-brace, var(--bg-matched-brace, var(--editor-indent-guide-active)))",
    "--thoughtworks-guide-brace": "linear-gradient(var(--editor-indent-guide-brace), var(--editor-indent-guide-brace))",
    // Rainbow indent guides: one image per depth, so they follow the colour scheme. The
    // palettes are text colours; guides take them at half strength so they stay chrome.
    ...Object.fromEntries(
      Array.from({ length: GUIDE_COLORS }, (_, i) => {
        const color = `color-mix(in srgb, var(--syn-rainbow-${i + 1}, var(--editor-indent-guide)) ${RAINBOW_GUIDE_STRENGTH}, transparent)`;
        return [`--thoughtworks-guide-${i + 1}`, `linear-gradient(${color}, ${color})`];
      }),
    ),
    // A rainbow guide of a bracket block takes its bracket's colour (rainbow brackets).
    ...Object.fromEntries(
      Array.from({ length: BRACKET_COLORS }, (_, i) => {
        const color = `color-mix(in srgb, var(--syn-bracket-${i + 1}, var(--editor-indent-guide)) ${RAINBOW_GUIDE_STRENGTH}, transparent)`;
        return [`--thoughtworks-guide-bracket-${i + 1}`, `linear-gradient(${color}, ${color})`];
      }),
    ),
    // Fill indent levels: the same tokens as wide, fainter stripes (indentGuides.ts sets the
    // stripe width via --thoughtworks-guide-sizes), so selection, search matches and the caret
    // row stay readable on top.
    ...Object.fromEntries(
      Array.from({ length: GUIDE_COLORS }, (_, i) => {
        const color = `color-mix(in srgb, var(--syn-rainbow-${i + 1}, var(--editor-indent-guide)) ${RAINBOW_FILL_STRENGTH}, transparent)`;
        return [`--thoughtworks-guide-fill-${i + 1}`, `linear-gradient(${color}, ${color})`];
      }),
    ),
    ...Object.fromEntries(
      Array.from({ length: BRACKET_COLORS }, (_, i) => {
        const color = `color-mix(in srgb, var(--syn-bracket-${i + 1}, var(--editor-indent-guide)) ${RAINBOW_FILL_STRENGTH}, transparent)`;
        return [`--thoughtworks-guide-fill-bracket-${i + 1}`, `linear-gradient(${color}, ${color})`];
      }),
    ),
    "--thoughtworks-guide-fill-active": `linear-gradient(color-mix(in srgb, var(--editor-indent-guide-active) ${RAINBOW_FILL_HIGHLIGHT_STRENGTH}, transparent), color-mix(in srgb, var(--editor-indent-guide-active) ${RAINBOW_FILL_HIGHLIGHT_STRENGTH}, transparent))`,
    "--thoughtworks-guide-fill-brace": `linear-gradient(color-mix(in srgb, var(--editor-indent-guide-brace) ${RAINBOW_FILL_HIGHLIGHT_STRENGTH}, transparent), color-mix(in srgb, var(--editor-indent-guide-brace) ${RAINBOW_FILL_HIGHLIGHT_STRENGTH}, transparent))`,
    ...findLocals,
    "--editor-brace": EDITOR_BRACE,
    "--editor-fold-chip": "var(--bg-fold-placeholder, color-mix(in srgb, var(--fg-muted) 14%, transparent))",
  },
  "&.cm-focused": { outline: "none" },
  ".cm-scroller, .cm-thoughtworks-sticky, .cm-openidea-scopeContext": {
    // The scroll container keeps the arrow cursor so its scrollbar does not turn into the I-beam.
    fontFamily: "var(--thoughtworks-editor-font, var(--openidea-editor-font, var(--font-mono)))",
    fontWeight: "var(--fw-code, 400)",
    fontSize: "var(--thoughtworks-editor-font-size, var(--openidea-editor-font-size, var(--fs-code)))",
    lineHeight: "var(--thoughtworks-editor-line-height, var(--openidea-editor-line-height, var(--lh-code)))",
  },
  // Paint the editor's opaque background onto the composited scroll layer so Chromium/WebView2 keeps LCD subpixel text.
  ".cm-scroller": { overscrollBehavior: "contain", backgroundColor: "inherit" },
  ".cm-content": {
    // no top padding: the first line starts at the top edge, as in IDEA, and so does its selection
    padding: "0 0 8px 0",
    caretColor: "var(--caret, var(--fg-strong))",
    cursor: "text",
  },
  // The right side also leaves room for the floating corner widgets (core/cm/cornerInset.ts).
  ".cm-line": {
    [LINE_INSET_VAR]: `${LINE_INSET}px`,
    padding: `0 calc(16px + var(--cm-corner-inset, 0px)) 0 var(${LINE_INSET_VAR})`,
  },
  ...caretStyles,
  "&.cm-thoughtworks-methodSeparators .cm-thoughtworks-methodSeparator": {
    boxShadow: "inset 0 1px 0 var(--border-method-separator, var(--border))",
  },
  "&.cm-thoughtworks-hideGutter-run .cm-thoughtworks-gutter-run, &.cm-thoughtworks-hideGutter-bookmarks .cm-thoughtworks-bookmarks, &.cm-thoughtworks-hideGutter-colors .cm-thoughtworks-gutter-colors":
    {
      display: "none !important",
    },
  // Inheritance markers share one gutter: each group hides its own icons.
  "&.cm-thoughtworks-hideGutter-inheritors :is(.cm-thoughtworks-lineMarker-implemented, .cm-thoughtworks-lineMarker-overridden), &.cm-thoughtworks-hideGutter-supers :is(.cm-thoughtworks-lineMarker-implementing, .cm-thoughtworks-lineMarker-overriding)":
    { display: "none" },
  // Distraction Free Mode: no gutter; the text column (n chars + line padding) is centred.
  "&.cm-thoughtworks-distractionFree": {
    "--thoughtworks-df-width": `calc(var(--thoughtworks-df-columns, 80) * 1ch + ${16 + LINE_INSET}px)`,
  },
  "&.cm-thoughtworks-distractionFree .cm-gutters": { display: "none" },
  "&.cm-thoughtworks-distractionFree .cm-content": {
    marginInlineStart: "max(0px, calc((100% - var(--thoughtworks-df-width)) / 2))",
  },
  "&.cm-thoughtworks-distractionFree .cm-content.cm-lineWrapping": { maxWidth: "var(--thoughtworks-df-width)" },
  ".cm-fat-cursor": { background: "color-mix(in srgb, var(--caret, var(--fg-strong)) 45%, transparent)" },
  ".cm-selectionBackground": { background: "var(--editor-selection-inactive)" },
  "&.cm-focused > .cm-scroller > .cm-selectionLayer .cm-selectionBackground": {
    background: "var(--editor-selection)",
  },
  // Row backgrounds go on a pseudo-element under the selection layer: on the line itself they would hide it.
  ".cm-activeLine": { backgroundColor: "transparent", "--thoughtworks-line-bg": "var(--editor-caret-row)" },
  ".cm-activeLine, .cm-thoughtworks-lineBg": { position: "relative" },
  ".cm-activeLine::before, .cm-thoughtworks-lineBg::before": {
    content: '""',
    position: "absolute",
    inset: "0",
    zIndex: "-1000",
    background: "var(--thoughtworks-line-bg)",
    pointerEvents: "none",
  },
  ".cm-selectionMatch": inlineBackground(
    "var(--bg-identifier-under-caret, color-mix(in srgb, var(--fg) 9%, transparent))",
  ),
  // IDEA paints these with IDENTIFIER_UNDER_CARET_ATTRIBUTES, except the selection itself.
  ".cm-selectionMatch:not(.cm-selectionMatch-main)": { WebkitTextFillColor: "var(--fg-identifier-under-caret)" },
  ...bracketStyles,
  ".cm-specialChar": { color: "var(--danger)" },

  // Gutter: numbers | VCS bar | fold chevrons | hairline
  ".cm-gutters, .cm-thoughtworks-stickyGutter, .cm-openidea-stickyGutter": {
    cursor: "default",
    backgroundColor: "var(--bg-editor-gutter, var(--bg-editor, var(--bg-island, var(--bg-app))))",
    color: "var(--editor-line-number)",
    border: "none",
    borderRight: "1px solid var(--editor-gutter-border)",
    WebkitUserSelect: "none",
    userSelect: "none",
  },
  ".cm-lineNumbers .cm-gutterElement, .cm-thoughtworks-stickyNumber, .cm-openidea-stickyNumber": {
    minWidth: "calc(max(16px, var(--thoughtworks-editor-font-size, var(--fs-code))) + var(--space-2))",
    paddingInline: "var(--space-1)",
    fontSize: "max(1px, calc(var(--thoughtworks-editor-font-size, var(--fs-code)) - 1px))",
    textAlign: "right",
    fontVariantNumeric: "tabular-nums",
  },
  ".cm-activeLineGutter": { backgroundColor: "var(--editor-caret-row)" },
  ".cm-lineNumbers .cm-activeLineGutter": { color: "var(--editor-line-number-current)" },
  ".cm-thoughtworks-lane": { width: "4px" },
  ".cm-thoughtworks-lane .cm-gutterElement": { padding: "0", position: "relative" },
  ".cm-thoughtworks-laneBar": {
    position: "absolute",
    top: "0",
    bottom: "0",
    left: "0",
    width: "3px",
    borderRadius: "0 1px 1px 0",
    background: "var(--lane-color)",
  },
  ".cm-thoughtworks-laneDeleted": {
    position: "absolute",
    left: "-4px",
    top: "-6px",
    width: "12px",
    height: "12px",
    cursor: "pointer",
    zIndex: "1",
  },
  ".cm-thoughtworks-laneDeleted::after": {
    content: '""',
    position: "absolute",
    left: "4px",
    top: "3px",
    width: "0",
    height: "0",
    borderTop: "3px solid transparent",
    borderBottom: "3px solid transparent",
    borderLeft: "6px solid var(--lane-color)",
  },
  ".cm-foldGutter": { width: "16px" },
  ".cm-foldGutter .cm-gutterElement": {
    display: "flex",
    alignItems: "center",
    justifyContent: "center",
    color: "var(--fg-fold-marker, var(--fg-gutter))",
    cursor: "pointer",
    transition: "opacity var(--dur-fast) var(--ease)",
  },
  ".cm-foldGutter .cm-thoughtworks-foldOpen, .cm-foldGutter .cm-thoughtworks-foldClosed": { display: "inline-flex" },
  ".cm-foldGutter .cm-thoughtworks-foldOnHover": { opacity: "0" },
  ".cm-foldGutter button": {
    display: "inline-flex",
    alignItems: "center",
    justifyContent: "center",
    height: "100%",
    flex: "1",
    minWidth: "0",
    padding: "0",
    border: "none",
    background: "none",
    color: "inherit",
    cursor: "pointer",
  },
  ".cm-foldGutter button svg": { maxWidth: "100%" },
  ".cm-thoughtworks-foldBottom svg": { transform: "rotate(180deg)" },
  ".cm-gutters:hover .cm-foldGutter .cm-thoughtworks-foldOnHover": { opacity: "1" },
  ".cm-foldGutter .cm-gutterElement:hover": { color: "var(--fg-secondary)" },
  ".cm-foldPlaceholder": {
    backgroundColor: "var(--editor-fold-chip)",
    border: "none",
    color: "var(--fg-muted)",
    borderRadius: "var(--radius-small)",
    padding: "0 5px",
    margin: "0 2px",
    cursor: "pointer",
  },
  ".cm-foldPlaceholder.cm-foldCompact": { color: "var(--fg-editor)", padding: "0", margin: "0" },
  ".cm-foldPlaceholder:hover": { backgroundColor: "color-mix(in srgb, var(--fg-muted) 24%, transparent)" },

  // Indent guides (cm/indentGuides.ts): one 1px strip per guide, positioned per guide.
  // Above the text so a selection, or a mark's background, never covers part of a guide.
  ".cm-thoughtworks-guides, .cm-thoughtworks-guidesOn .cm-thoughtworks-lens": { position: "relative" },
  ".cm-thoughtworks-guides::after, .cm-thoughtworks-guidesOn .cm-thoughtworks-lens::after": {
    content: '""',
    position: "absolute",
    inset: "0",
    pointerEvents: "none",
    backgroundImage: "var(--thoughtworks-guide-images, none)",
    backgroundPosition: "var(--thoughtworks-guide-positions, 0 0)",
    // 1px strips per guide; Fill indent levels widens them via --thoughtworks-guide-sizes.
    backgroundSize: "var(--thoughtworks-guide-sizes, 1px 100%)",
    backgroundRepeat: "no-repeat",
  },
  // Filled steps are wide, so they go with the row backgrounds, under the selection layer:
  // a selection, a search match and the caret row keep their own colours across the indentation.
  ".cm-thoughtworks-guidesFill .cm-thoughtworks-guides::after, .cm-thoughtworks-guidesFill .cm-thoughtworks-lens::after":
    {
      zIndex: "-1000",
    },

  // Rainbow brackets (cm/rainbowBrackets.ts); `*` too: the syntax highlighter's span sits inside and would win.
  ...Object.fromEntries(
    Array.from({ length: BRACKET_COLORS }, (_, i) => [
      `.cm-rainbow-bracket-${i + 1}, .cm-rainbow-bracket-${i + 1} *`,
      {
        color: `var(--syn-bracket-${i + 1})`,
        fontWeight: `var(--syn-bracket-${i + 1}-bold, inherit)`,
        fontStyle: `var(--syn-bracket-${i + 1}-italic, inherit)`,
      },
    ]),
  ),
  ".cm-rainbow-bracket-unmatched, .cm-rainbow-bracket-unmatched *": { color: "var(--syn-invalid)" },

  // Whitespace rendering
  ".cm-highlightSpace": {
    backgroundImage: "radial-gradient(circle at 50% 55%, var(--fg-whitespace, var(--fg-faint)) 11%, transparent 12%)",
    backgroundPosition: "center",
  },
  ".cm-highlightTab": { backgroundImage: "none", position: "relative" },
  ".cm-highlightTab::before": {
    content: '"→"',
    position: "absolute",
    left: "0",
    color: "var(--fg-whitespace, var(--fg-faint))",
    pointerEvents: "none",
  },

  // Find in file (cm/find.ts)
  ...findStyles,
  ...markWidgetStyles,
  // Find in Files preview matches (search/find/parts.tsx)
  ".cm-thoughtworks-searchResult": inlineBackground("var(--bg-search-result)"),

  // Overlays
  ".cm-tooltip": {
    // Natural width, so a measurement taken while squeezed is not fed back (#1188).
    width: "max-content",
    maxWidth: "100%",
    backgroundColor: "var(--bg-popup)",
    color: "var(--fg)",
    border: "1px solid var(--border-popup)",
    borderRadius: "var(--radius-popup)",
    boxShadow: "var(--shadow-popup)",
  },
  // Near the window edge CodeMirror caps the hover host's height; its sections then shrink and
  // scroll inside the popup instead of running past its border. Content tooltips still carry
  // their own `max-height` + `overflow` for the space they get when not squeezed.
  ".cm-tooltip.cm-tooltip-hover": { display: "flex", flexDirection: "column" },
  ".cm-tooltip-hover > .cm-tooltip-section": { minHeight: 0, flexShrink: 1 },
  ".cm-tooltip .cm-tooltip-arrow:before": {
    borderTopColor: "var(--border-popup)",
    borderBottomColor: "var(--border-popup)",
  },
  ".cm-tooltip .cm-tooltip-arrow:after": { borderTopColor: "var(--bg-popup)", borderBottomColor: "var(--bg-popup)" },
  ".cm-panels": { backgroundColor: "var(--bg-elev)", color: "var(--fg)" },
  ".cm-panels.cm-panels-top": { borderBottom: "1px solid var(--border)" },
  ".cm-panels.cm-panels-bottom": { borderTop: "1px solid var(--border)" },

  ...overviewStyles,

  // Sticky lines (cm/stickyScroll.ts)
  ".cm-thoughtworks-sticky": {
    position: "absolute",
    zIndex: "2",
    boxSizing: "border-box",
    backgroundColor: "var(--bg-editor, var(--bg-island, var(--bg-app)))",
    borderBottom: "1px solid var(--editor-gutter-border)",
    boxShadow: "0 3px 6px -2px color-mix(in srgb, var(--fg-strong) 12%, transparent)",
    overflow: "hidden",
    cursor: "pointer",
  },
  ".cm-thoughtworks-stickyLine": { display: "flex", whiteSpace: "pre" },
  ".cm-thoughtworks-stickyLine:hover": { backgroundColor: "var(--editor-caret-row)" },
  ".cm-thoughtworks-stickyGutter, .cm-openidea-stickyGutter": { flex: "none", boxSizing: "border-box" },
  ".cm-thoughtworks-stickyNumber, .cm-openidea-stickyNumber": {
    display: "block",
    boxSizing: "border-box",
  },
  ".cm-thoughtworks-stickyText": { flex: "1", overflow: "hidden", position: "relative" },
  ".cm-thoughtworks-stickyInner": { position: "relative" },
  ".cm-openidea-scopeContext": {
    position: "absolute",
    zIndex: "3",
    boxSizing: "border-box",
    width: "max-content",
    overflow: "hidden",
    pointerEvents: "none",
    backgroundColor: "var(--bg-popup)",
    border: "1px solid var(--border-popup)",
    borderRadius: "var(--radius-popup)",
    boxShadow: "var(--shadow-popup)",
    padding: "var(--space-0-5) var(--space-2) var(--space-0-5) 0",
  },
  ".cm-openidea-scopeLine": { display: "flex", whiteSpace: "pre" },
  ".cm-openidea-scopeCode": { minWidth: "0", overflow: "hidden", textOverflow: "ellipsis" },
  // The selection on a pinned line, under its text (as the selection layer in the editor).
  ".cm-thoughtworks-stickySelection": {
    position: "absolute",
    top: "0",
    bottom: "0",
    background: "var(--editor-selection-inactive)",
    pointerEvents: "none",
  },
  "&.cm-focused .cm-thoughtworks-stickySelection": { background: "var(--editor-selection)" },

  // Soft-wrap: continuation rows indent slightly, like IDEA's wrap sign column.
  "&.cm-lineWrapping .cm-line, .cm-lineWrapping .cm-line": {
    paddingRight: "calc(24px + var(--cm-corner-inset, 0px))",
  },
  // The wrapped-part indent is a negative `text-indent` on the line (prefs.ts). Widgets inherit
  // it, and a block-level box inside one (the inline blame, a line-end hint) would start its
  // text that many columns to the left, over the code.
  ".cm-line [contenteditable='false']": { textIndent: "0" },
});
