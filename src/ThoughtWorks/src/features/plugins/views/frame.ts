/**
 * The document of a view's `html` body. It runs in an `<iframe sandbox=
 * "allow-scripts">` (an opaque origin: no cookies, storage, IDE API or parent
 * access) under a CSP that allows only its own inline scripts and styles and
 * `data:` images — no network. `thoughtworks.postMessage` / `thoughtworks.onMessage`
 * are its only way to the plugin (`openidea` remains an alias for upstream pages).
 *
 * The IDE theme reaches the frame as `data-theme="light|dark"` on its root and
 * the `--thoughtworks-*` variables of {@link FRAME_THEME_TOKENS} and their
 * `--openidea-*` aliases, kept current
 * without reloading the frame; `thoughtworks.theme` / `thoughtworks.onThemeChange` give
 * the same to scripts (canvas drawing, say).
 */
import { resolveTokenColor, toRgb } from "@/platform/cssColor";
import { SANDBOX_FRAME_TAG } from "@/platform/sandboxFrame";
import BRIDGE_SOURCE from "./frame-bridge.js?raw";

export const FRAME_CSP =
  "default-src 'none'; script-src 'unsafe-inline'; style-src 'unsafe-inline'; img-src data:; font-src data:; media-src data:";

/** Marks frame ↔ workbench messages. */
export const FRAME_TAG = SANDBOX_FRAME_TAG;

/**
 * The page of the `thoughtworks-plugin` scheme that a rendered document is written into
 * (src-tauri/src/plugin_web.rs). A `srcdoc` frame would inherit the workbench's CSP,
 * which blocks inline scripts; this page has only {@link FRAME_CSP}.
 */
export const FRAME_HOST_PATH = ".frame";

/**
 * The theme variables a frame gets: public name → IDE token. Part of the
 * plugin API: names are only ever added, so the IDE's own tokens can change.
 */
export const FRAME_THEME_TOKENS = {
  "--thoughtworks-bg": "--bg-island",
  "--thoughtworks-bg-elevated": "--bg-elev",
  "--thoughtworks-bg-hover": "--bg-hover",
  "--thoughtworks-bg-selected": "--bg-tree-selected",
  "--thoughtworks-bg-input": "--bg-input",
  "--thoughtworks-fg": "--fg",
  "--thoughtworks-fg-strong": "--fg-strong",
  "--thoughtworks-fg-muted": "--fg-muted",
  "--thoughtworks-border": "--border",
  "--thoughtworks-accent": "--accent",
  "--thoughtworks-fg-on-accent": "--fg-on-accent",
  "--thoughtworks-link": "--link",
  "--thoughtworks-focus-ring": "--focus-ring",
  "--thoughtworks-danger": "--danger",
  "--thoughtworks-warning": "--warning",
  "--thoughtworks-success": "--success",
  "--thoughtworks-info": "--info",
  "--thoughtworks-change-added": "--gutter-added",
  "--thoughtworks-change-modified": "--gutter-modified",
  "--thoughtworks-change-deleted": "--gutter-deleted",
} as const;

/** Non-colour variables: public name → IDE token. */
const FRAME_FONT_TOKENS = {
  "--thoughtworks-font-ui": "--font-ui",
  "--thoughtworks-font-mono": "--font-mono",
  "--thoughtworks-font-size": "--fs-ui",
} as const;

/** DishUI palette & surface tokens forwarded so DishUI-based plugins inherit the active IDE theme. */
const DISHUI_THEME_TOKENS = [
  "--color-base-100",
  "--color-base-200",
  "--color-base-300",
  "--color-base-content",
  "--color-primary",
  "--color-primary-content",
  "--color-secondary",
  "--color-secondary-content",
  "--color-accent",
  "--color-accent-content",
  "--color-neutral",
  "--color-neutral-content",
  "--color-info",
  "--color-info-content",
  "--color-success",
  "--color-success-content",
  "--color-warning",
  "--color-warning-content",
  "--color-error",
  "--color-error-content",
  "--radius-selector",
  "--radius-field",
  "--radius-box",
  "--border",
  "--depth",
  "--noise",
] as const;

export interface FrameTheme {
  dark: boolean;
  /** Active host palette id (e.g. `"dishui-retro"`, `"dishui-ghibli"`), if any. */
  colorTheme?: string;
  /** Active host contrast mode (e.g. `"high"`), if any. */
  contrast?: string;
  /** `--thoughtworks-*` and `--openidea-*` → concrete values (the frame has no IDE stylesheet). */
  vars: Record<string, string>;
  /** Resolved DishUI CSS variables (`--color-*`, `--radius-*`, etc.) from the host root. */
  dishuiVars?: Record<string, string>;
}

/** Font stacks and sizes only; anything that could leave its declaration is dropped. */
const safeValue = (v: string) => v.length <= 400 && !/[<>{};\\]/.test(v);

/** CSS border-width length (`1px`, `1.5px`, `0.125rem`, etc.) so the IDE's colour `--border` never overrides daisyUI's `--border` width inside plugin webviews. */
const CSS_LENGTH_RE = /^\d+(?:\.\d+)?(?:px|rem|em|pt)$/;

/** The IDE theme as a frame sees it, read from the root element's tokens. */
export function frameTheme(root: HTMLElement = document.documentElement): FrameTheme {
  const vars: Record<string, string> = {};
  for (const [name, token] of Object.entries(FRAME_THEME_TOKENS)) {
    const c = resolveTokenColor(token, root);
    if (c) vars[name] = toRgb(c);
  }
  const dishuiVars: Record<string, string> = {};
  if (typeof getComputedStyle !== "undefined") {
    const css = getComputedStyle(root);
    for (const [name, token] of Object.entries(FRAME_FONT_TOKENS)) {
      const v = css.getPropertyValue(token).trim();
      if (v && safeValue(v)) vars[name] = v;
    }
    for (const token of DISHUI_THEME_TOKENS) {
      const v = css.getPropertyValue(token).trim();
      if (!v || !safeValue(v)) continue;
      if (token === "--border" && !CSS_LENGTH_RE.test(v)) continue;
      dishuiVars[token] = v;
    }
  }
  for (const [name, value] of Object.entries(vars)) {
    vars[name.replace("--thoughtworks-", "--openidea-")] = value;
  }
  const colorTheme = root.dataset.colorTheme;
  const contrast = root.dataset.contrast;
  return {
    dark: root.dataset.theme !== "light",
    ...(colorTheme && safeValue(colorTheme) ? { colorTheme } : {}),
    ...(contrast && safeValue(contrast) ? { contrast } : {}),
    vars,
    ...(Object.keys(dishuiVars).length ? { dishuiVars } : {}),
  };
}

/** Top-right space reserved for `ToolWindowCornerActions` when a web view uses `header = "none"`. */
export const HEADERLESS_CORNER_INSET = { width: 64, height: 34 } as const;

/** The message that updates a loaded frame's theme. */
export const frameThemeMessage = (theme: FrameTheme) => ({ tag: FRAME_TAG, theme });

/** `window.thoughtworks`, a function expression taking the initial theme (shared with web view pages). */
const bridge = (initial: FrameTheme | null) =>
  `(${BRIDGE_SOURCE.trim().replace(/;$/, "")})(${JSON.stringify(initial).replace(/</g, "\\u003c")});`;

const BASE_STYLE =
  "html[data-theme=light]{color-scheme:light}html[data-theme=dark]{color-scheme:dark}" +
  "body{margin:8px;color:var(--thoughtworks-fg);font-family:var(--thoughtworks-font-ui,system-ui,sans-serif);" +
  "font-size:var(--thoughtworks-font-size,13px)}a{color:var(--thoughtworks-link)}";

/** `html` wrapped with the CSP, the message bridge, the theme and base styles. */
export function frameDocument(html: string, theme: FrameTheme): string {
  return [
    `<!doctype html><html data-theme="${theme.dark ? "dark" : "light"}"><head><meta charset="utf-8">`,
    `<meta http-equiv="Content-Security-Policy" content="${FRAME_CSP}">`,
    `<style>${BASE_STYLE}</style>`,
    `<script>${bridge(theme)}</script>`,
    "</head><body>",
    html,
    "</body></html>",
  ].join("");
}
