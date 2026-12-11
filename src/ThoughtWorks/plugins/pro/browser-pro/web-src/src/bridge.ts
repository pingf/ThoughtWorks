export interface Theme {
  dark: boolean;
  vars?: Record<string, string>;
  dishuiVars?: Record<string, string>;
}

export interface Bridge {
  postMessage(text: string): void;
  onMessage(listener: (text: string) => void): void | (() => void);
  sidecar?: { postMessage(data: object): void | Promise<void> };
  media?: {
    subscribe(
      channel: string,
      listener: (bitmap: ImageBitmap, meta: { seq: number; width: number; height: number }) => void,
    ): (() => void) | Promise<() => void> | void;
  };
  theme?: Theme | null;
  onThemeChange?(listener: (theme: Theme) => void): void | (() => void);
}

declare global {
  interface Window {
    tw?: Bridge;
    thoughtworks?: Bridge;
  }
}

export const bridge = window.tw ?? window.thoughtworks;

export function postControl(data: object) {
  if ("event" in data && bridge?.sidecar) return bridge.sidecar.postMessage(data);
  bridge?.postMessage(JSON.stringify(data));
}

const CSS_LENGTH_RE = /^\d+(?:\.\d+)?(?:px|rem|em|pt)$/;

export function setTheme(theme: Theme | null | undefined) {
  if (!theme) return;
  const html = document.documentElement;
  html.dataset.theme = theme.dark ? "dark" : "light";
  html.style.colorScheme = theme.dark ? "dark" : "light";
  for (const [name, value] of Object.entries({ ...theme.vars, ...theme.dishuiVars })) {
    if (!name.startsWith("--")) continue;
    // Never let a host border-color token overwrite daisyUI's `--border` border-width length.
    if (name === "--border" && !CSS_LENGTH_RE.test(value.trim())) continue;
    html.style.setProperty(name, value);
  }
}
