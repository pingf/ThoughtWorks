/**
 * ANSI SGR & terminal control-sequence parser for Pro Studio build log consoles.
 *
 * - Converts standard 16-color, 256-color (38;5;n / 48;5;n), 24-bit RGB (38;2;r;g;b / 48;2;r;g;b),
 *   and text-attribute SGR codes into styled React spans.
 * - Preserves SGR state across consecutive lines of the same stream (e.g. multi-line yellow
 *   Rolldown/Vite warning blocks).
 * - Strips non-SGR control sequences (CSI cursor/erase, OSC hyperlinks/titles, DCS/APC, stray ESC,
 *   and non-printable C0 controls) so raw escape fragments like `[32m` or `[38;5;246m` never appear.
 */
import type { CSSProperties } from "react";
import type { BuildLogEvent } from "../types";

export interface AnsiStyleState {
  fg: string | null;
  bg: string | null;
  bold: boolean;
  dim: boolean;
  italic: boolean;
  underline: boolean;
  strikethrough: boolean;
  inverse: boolean;
}

export interface AnsiSegment {
  text: string;
  style?: CSSProperties;
}

// High-contrast dark-terminal palette tuned for `.studio-terminal` (#111318).
const ANSI_16_PALETTE: readonly string[] = [
  "#4c566a", // 0 black (readable gray on dark bg)
  "#f38ba8", // 1 red
  "#a6e3a1", // 2 green
  "#f9e2af", // 3 yellow
  "#89b4fa", // 4 blue
  "#cba6f7", // 5 magenta
  "#94e2d5", // 6 cyan
  "#d8dee9", // 7 white
  "#6c7a96", // 8 bright black (gray)
  "#ff9eb5", // 9 bright red
  "#b8f3b2", // 10 bright green
  "#fff0b8", // 11 bright yellow
  "#a6c8ff", // 12 bright blue
  "#dec2ff", // 13 bright magenta
  "#aaf0e4", // 14 bright cyan
  "#f8fafc", // 15 bright white
];

const CUBE_LEVELS = [0, 95, 135, 175, 215, 255] as const;

function xterm256Color(index: number): string | null {
  if (!Number.isInteger(index) || index < 0 || index > 255) return null;
  if (index < 16) return ANSI_16_PALETTE[index] ?? null;
  if (index < 232) {
    const offset = index - 16;
    const r = CUBE_LEVELS[Math.floor(offset / 36) % 6];
    const g = CUBE_LEVELS[Math.floor(offset / 6) % 6];
    const b = CUBE_LEVELS[offset % 6];
    return `rgb(${r}, ${g}, ${b})`;
  }
  const gray = 8 + (index - 232) * 10;
  return `rgb(${gray}, ${gray}, ${gray})`;
}

function clampByte(n: number): number {
  return Math.max(0, Math.min(255, Math.round(n)));
}

export function createAnsiStyleState(): AnsiStyleState {
  return {
    fg: null,
    bg: null,
    bold: false,
    dim: false,
    italic: false,
    underline: false,
    strikethrough: false,
    inverse: false,
  };
}

function resetState(state: AnsiStyleState): void {
  state.fg = null;
  state.bg = null;
  state.bold = false;
  state.dim = false;
  state.italic = false;
  state.underline = false;
  state.strikethrough = false;
  state.inverse = false;
}

function toCssStyle(state: AnsiStyleState): CSSProperties | undefined {
  let fg = state.fg;
  let bg = state.bg;
  if (state.inverse) {
    const nextFg = bg ?? "#111318";
    const nextBg = fg ?? "#e2e6ee";
    fg = nextFg;
    bg = nextBg;
  }

  const decorations: string[] = [];
  if (state.underline) decorations.push("underline");
  if (state.strikethrough) decorations.push("line-through");

  if (
    !fg &&
    !bg &&
    !state.bold &&
    !state.dim &&
    !state.italic &&
    decorations.length === 0
  ) {
    return undefined;
  }

  const css: CSSProperties = {};
  if (fg) css.color = fg;
  if (bg) css.backgroundColor = bg;
  if (state.bold) css.fontWeight = 600;
  if (state.dim) css.opacity = 0.72;
  if (state.italic) css.fontStyle = "italic";
  if (decorations.length > 0) css.textDecoration = decorations.join(" ");
  return css;
}

function applyExtendedColor(
  parts: number[],
  startIndex: number,
  isForeground: boolean,
  state: AnsiStyleState,
): number {
  const mode = parts[startIndex + 1];
  if (mode === 5 && startIndex + 2 < parts.length) {
    const color = xterm256Color(parts[startIndex + 2]);
    if (isForeground) state.fg = color;
    else state.bg = color;
    return startIndex + 2;
  }
  if (mode === 2 && startIndex + 4 < parts.length) {
    const r = clampByte(parts[startIndex + 2]);
    const g = clampByte(parts[startIndex + 3]);
    const b = clampByte(parts[startIndex + 4]);
    const color = `rgb(${r}, ${g}, ${b})`;
    if (isForeground) state.fg = color;
    else state.bg = color;
    return startIndex + 4;
  }
  return startIndex;
}

function applyColonExtendedColor(
  rawToken: string,
  isForeground: boolean,
  state: AnsiStyleState,
): void {
  const sub = rawToken.split(":").map((s) => (s === "" ? 0 : Number.parseInt(s, 10)));
  const mode = sub[1];
  if (mode === 5 && sub.length >= 3) {
    const color = xterm256Color(sub[2]);
    if (isForeground) state.fg = color;
    else state.bg = color;
  } else if (mode === 2) {
    // Supports both `38:2:r:g:b` and ITU T.416 `38:2::r:g:b`.
    const offset = sub.length >= 6 ? 3 : 2;
    if (sub.length >= offset + 3) {
      const color = `rgb(${clampByte(sub[offset])}, ${clampByte(sub[offset + 1])}, ${clampByte(sub[offset + 2])})`;
      if (isForeground) state.fg = color;
      else state.bg = color;
    }
  }
}

function applySgrParams(rawParams: string, state: AnsiStyleState): void {
  if (!rawParams) {
    resetState(state);
    return;
  }

  const tokens = rawParams.split(";");
  const numericParts = tokens.map((t) =>
    t === "" ? 0 : t.includes(":") ? Number.NaN : Number.parseInt(t, 10),
  );

  for (let i = 0; i < tokens.length; i++) {
    const token = tokens[i];
    if (token.includes(":")) {
      const lead = Number.parseInt(token.split(":")[0] || "0", 10);
      if (lead === 38 || lead === 48) {
        applyColonExtendedColor(token, lead === 38, state);
      }
      continue;
    }

    const code = numericParts[i];
    if (Number.isNaN(code)) continue;

    if (code === 0) {
      resetState(state);
    } else if (code === 1) {
      state.bold = true;
    } else if (code === 2) {
      state.dim = true;
    } else if (code === 3) {
      state.italic = true;
    } else if (code === 4) {
      state.underline = true;
    } else if (code === 7) {
      state.inverse = true;
    } else if (code === 9) {
      state.strikethrough = true;
    } else if (code === 22) {
      state.bold = false;
      state.dim = false;
    } else if (code === 23) {
      state.italic = false;
    } else if (code === 24) {
      state.underline = false;
    } else if (code === 27) {
      state.inverse = false;
    } else if (code === 29) {
      state.strikethrough = false;
    } else if (code >= 30 && code <= 37) {
      state.fg = ANSI_16_PALETTE[code - 30] ?? null;
    } else if (code === 38) {
      i = applyExtendedColor(numericParts, i, true, state);
    } else if (code === 39) {
      state.fg = null;
    } else if (code >= 40 && code <= 47) {
      state.bg = ANSI_16_PALETTE[code - 40] ?? null;
    } else if (code === 48) {
      i = applyExtendedColor(numericParts, i, false, state);
    } else if (code === 49) {
      state.bg = null;
    } else if (code >= 90 && code <= 97) {
      state.fg = ANSI_16_PALETTE[8 + (code - 90)] ?? null;
    } else if (code >= 100 && code <= 107) {
      state.bg = ANSI_16_PALETTE[8 + (code - 100)] ?? null;
    }
  }
}

// Matches:
// 1. CSI sequences: ESC [ <params> <intermediates> <final>
// 2. OSC sequences: ESC ] ... (BEL | ESC \)
// 3. DCS/SOS/PM/APC strings: ESC (P|X|^|_) ... ESC \
// 4. Charset / 2-byte ESC sequences
// 5. Stray ESC or non-printable C0 controls (excluding \t)
// eslint-disable-next-line no-control-regex
const ANSI_TOKEN_RE =
  /\x1b\[([0-9:;<=>?]*)([ -/]*)([@-~])|\x1b\][^\x07\x1b]*(?:\x07|\x1b\\)?|\x1b[PX^_][\s\S]*?(?:\x1b\\|$)|\x1b[()*+][0-9A-Za-z]|\x1b[@-Z\\-_]|[\x00-\x08\x0b-\x1f\x7f]/g;

/** Parses a single log line into styled segments while mutating `state` for multi-line SGR continuity. */
export function parseAnsiLine(line: string, state: AnsiStyleState): AnsiSegment[] {
  const segments: AnsiSegment[] = [];
  let cursor = 0;

  ANSI_TOKEN_RE.lastIndex = 0;
  let match: RegExpExecArray | null;
  while ((match = ANSI_TOKEN_RE.exec(line)) !== null) {
    if (match.index > cursor) {
      segments.push({
        text: line.slice(cursor, match.index),
        style: toCssStyle(state),
      });
    }
    const csiParams = match[1];
    const csiIntermediates = match[2];
    const csiFinal = match[3];
    if (csiFinal === "m" && csiIntermediates === "") {
      applySgrParams(csiParams ?? "", state);
    }
    cursor = match.index + match[0].length;
  }

  if (cursor < line.length) {
    segments.push({
      text: line.slice(cursor),
      style: toCssStyle(state),
    });
  }

  return segments;
}

/** Parses an ordered list of build log entries, tracking SGR state independently per stream. */
export function parseAnsiLogLines(entries: readonly BuildLogEvent[]): AnsiSegment[][] {
  const streamStates: Record<string, AnsiStyleState> = {
    stdout: createAnsiStyleState(),
    stderr: createAnsiStyleState(),
    system: createAnsiStyleState(),
  };

  return entries.map((entry) => {
    const state =
      streamStates[entry.stream] ?? (streamStates[entry.stream] = createAnsiStyleState());
    return parseAnsiLine(entry.line, state);
  });
}

/** Strips all ANSI escape sequences and non-printable control characters for plain-text copy/export. */
export function stripAnsi(input: string): string {
  ANSI_TOKEN_RE.lastIndex = 0;
  return input.replace(ANSI_TOKEN_RE, "");
}
