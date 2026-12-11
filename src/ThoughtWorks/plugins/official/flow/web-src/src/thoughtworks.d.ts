/// <reference types="vite/client" />

/** The IDE's frame bridge (`window.thoughtworks`), injected before the page's scripts. */
interface ThoughtWorksDocumentState {
  version: number;
  text: string;
}

interface ThoughtWorksTextEdit {
  from: number;
  to: number;
  insert: string;
}

interface ThoughtWorksFileFilter {
  name: string;
  extensions: string[];
}

interface ThoughtWorksTheme {
  dark: boolean;
  colorTheme?: string | null;
  contrast?: string | null;
  vars: Readonly<Record<string, string>>;
  dishuiVars?: Readonly<Record<string, string>>;
}

interface ThoughtWorksBridge {
  postMessage(text: string): void;
  onMessage(fn: (text: string) => void): void;
  readonly theme: ThoughtWorksTheme | null;
  onThemeChange(fn: (theme: ThoughtWorksTheme) => void): void;
  document: {
    /** `name`: the file's name, without its directory. */
    get(): Promise<ThoughtWorksDocumentState & { readOnly: boolean; name: string }>;
    onChange(fn: (state: ThoughtWorksDocumentState) => void): void;
    edit(version: number, edits: ThoughtWorksTextEdit[]): Promise<{ version: number }>;
    replace(version: number, text: string): Promise<{ version: number }>;
  };
  saveFile(options: {
    name: string;
    data: string | Uint8Array | ArrayBuffer | Blob;
    filters?: ThoughtWorksFileFilter[];
  }): Promise<string | null>;
  openFile(options?: { filters?: ThoughtWorksFileFilter[] }): Promise<{ name: string; data: Uint8Array } | null>;
}

interface Window {
  thoughtworks?: ThoughtWorksBridge;
  openidea?: ThoughtWorksBridge;
}
