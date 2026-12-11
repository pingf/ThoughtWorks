import type { RichTextEditorProps } from "dishui";

export type NoteCommentThread = NonNullable<RichTextEditorProps["commentThreads"]>[number];

export interface NoteAiSettings {
  enabled: boolean;
  providerId: string;
  model: string;
  systemPrompt: string;
}

export const DEFAULT_NOTE_AI_SETTINGS: NoteAiSettings = {
  enabled: true,
  providerId: "",
  model: "",
  systemPrompt: "",
};

export interface NoteDocument {
  version: 1;
  title: string;
  content: string;
  comments: NoteCommentThread[];
  ai?: NoteAiSettings;
}

export type ParseNoteResult =
  | { ok: true; document: NoteDocument }
  | { ok: false; error: string };

export interface NoteStats {
  words: number;
  chars: number;
  minutes: number;
}

export function stemFileName(fileName: string | undefined): string {
  const trimmed = (fileName ?? "").trim();
  if (!trimmed) return "Untitled Note";
  const withoutExt = trimmed.replace(/\.note$/i, "");
  return withoutExt || "Untitled Note";
}

export function createEmptyNote(fileName?: string): NoteDocument {
  return {
    version: 1,
    title: stemFileName(fileName),
    content: "<p></p>",
    comments: [],
  };
}

function escapeHtml(text: string): string {
  return text
    .replaceAll("&", "&amp;")
    .replaceAll("<", "&lt;")
    .replaceAll(">", "&gt;")
    .replaceAll('"', "&quot;");
}

function plainTextToHtml(text: string): string {
  const blocks = text.replace(/\r\n?/g, "\n").split(/\n{2,}/);
  const html = blocks
    .map((block) => block.trim())
    .filter((block) => block.length > 0)
    .map((block) => `<p>${escapeHtml(block).replaceAll("\n", "<br>")}</p>`)
    .join("");
  return html || "<p></p>";
}

function sanitizeComments(raw: unknown): NoteCommentThread[] {
  if (!Array.isArray(raw)) return [];
  return raw.filter((item): item is NoteCommentThread => {
    if (!item || typeof item !== "object") return false;
    const rec = item as Record<string, unknown>;
    return typeof rec.id === "string" && Array.isArray(rec.comments);
  });
}

function sanitizeAiSettings(raw: unknown): NoteAiSettings | undefined {
  if (!raw || typeof raw !== "object" || Array.isArray(raw)) return undefined;
  const rec = raw as Record<string, unknown>;
  return {
    enabled: typeof rec.enabled === "boolean" ? rec.enabled : true,
    providerId: typeof rec.providerId === "string" ? rec.providerId : "",
    model: typeof rec.model === "string" ? rec.model : "",
    systemPrompt: typeof rec.systemPrompt === "string" ? rec.systemPrompt : "",
  };
}

export function resolveNoteAiSettings(doc: NoteDocument): NoteAiSettings {
  return doc.ai ? { ...DEFAULT_NOTE_AI_SETTINGS, ...doc.ai } : { ...DEFAULT_NOTE_AI_SETTINGS };
}

export function parseNoteText(text: string, fileName?: string): ParseNoteResult {
  const trimmed = text.trim();
  if (!trimmed) {
    return { ok: true, document: createEmptyNote(fileName) };
  }

  // Try structured JSON format first when the file looks like a JSON object.
  if (trimmed.startsWith("{")) {
    try {
      const parsed: unknown = JSON.parse(trimmed);
      if (!parsed || typeof parsed !== "object" || Array.isArray(parsed)) {
        return { ok: false, error: "Expected a JSON object at top level." };
      }
      const obj = parsed as Record<string, unknown>;
      const title =
        typeof obj.title === "string" && obj.title.trim().length > 0
          ? obj.title
          : stemFileName(fileName);
      const content = typeof obj.content === "string" ? obj.content : "<p></p>";
      const comments = sanitizeComments(obj.comments);
      const ai = sanitizeAiSettings(obj.ai);
      return {
        ok: true,
        document: {
          version: 1,
          title,
          content: content || "<p></p>",
          comments,
          ...(ai ? { ai } : {}),
        },
      };
    } catch (err) {
      return {
        ok: false,
        error: err instanceof Error ? err.message : String(err),
      };
    }
  }

  // Fallback: raw HTML or plain text in a `.note` file opens cleanly without errors.
  const looksLikeHtml = /^<[a-z][\s\S]*>/i.test(trimmed);
  return {
    ok: true,
    document: {
      version: 1,
      title: stemFileName(fileName),
      content: looksLikeHtml ? trimmed : plainTextToHtml(trimmed),
      comments: [],
    },
  };
}

export function serializeNoteDocument(doc: NoteDocument): string {
  const payload: NoteDocument = {
    version: 1,
    title: doc.title.trim() || "Untitled Note",
    content: doc.content || "<p></p>",
    comments: doc.comments ?? [],
    ...(doc.ai ? { ai: doc.ai } : {}),
  };
  return `${JSON.stringify(payload, null, 2)}\n`;
}

function stripHtmlToPlainText(html: string): string {
  return html
    .replace(/<style[\s\S]*?<\/style>/gi, " ")
    .replace(/<script[\s\S]*?<\/script>/gi, " ")
    .replace(/<br\s*\/?>/gi, "\n")
    .replace(/<\/(p|div|h[1-6]|li|blockquote|pre|tr)>/gi, "\n")
    .replace(/<[^>]+>/g, "")
    .replace(/&nbsp;/gi, " ")
    .replace(/&amp;/gi, "&")
    .replace(/&lt;/gi, "<")
    .replace(/&gt;/gi, ">")
    .replace(/&quot;/gi, '"')
    .replace(/&#39;/gi, "'");
}

export function computeNoteStats(html: string): NoteStats {
  const plain = stripHtmlToPlainText(html).trim();
  if (!plain) {
    return { words: 0, chars: 0, minutes: 0 };
  }
  const chars = plain.replace(/\s+/g, "").length;
  const cjkMatches = plain.match(/[\u3400-\u9fff\uf900-\ufaff]/g) ?? [];
  const latinWords = plain
    .replace(/[\u3400-\u9fff\uf900-\ufaff]/g, " ")
    .trim()
    .split(/\s+/)
    .filter(Boolean);
  const words = cjkMatches.length + latinWords.length;
  const minutes = words === 0 ? 0 : Math.max(1, Math.ceil(words / 220));
  return { words, chars, minutes };
}

export function exportFileName(fileName: string, ext: string): string {
  const stem = stemFileName(fileName).replace(/[^\w\u4e00-\u9fff.-]+/g, "-");
  return `${stem || "note"}.${ext}`;
}

export function exportNoteAsMarkdown(doc: NoteDocument): string {
  let md = doc.content || "";
  md = md
    .replace(/<pre[^>]*><code[^>]*>([\s\S]*?)<\/code><\/pre>/gi, (_m, code: string) => {
      return `\n\`\`\`\n${stripHtmlToPlainText(code).trimEnd()}\n\`\`\`\n\n`;
    })
    .replace(/<h([1-6])[^>]*>([\s\S]*?)<\/h\1>/gi, (_m, level: string, inner: string) => {
      return `${"#".repeat(Number(level))} ${stripHtmlToPlainText(inner).trim()}\n\n`;
    })
    .replace(
      /<li[^>]*data-type="taskItem"[^>]*data-checked="(true|false)"[^>]*>([\s\S]*?)<\/li>/gi,
      (_m, checked: string, inner: string) => {
        const mark = checked === "true" ? "x" : " ";
        return `- [${mark}] ${stripHtmlToPlainText(inner).trim()}\n`;
      },
    )
    .replace(/<li[^>]*>([\s\S]*?)<\/li>/gi, (_m, inner: string) => {
      return `- ${stripHtmlToPlainText(inner).trim()}\n`;
    })
    .replace(/<blockquote[^>]*>([\s\S]*?)<\/blockquote>/gi, (_m, inner: string) => {
      const lines = stripHtmlToPlainText(inner)
        .trim()
        .split("\n")
        .map((line) => `> ${line}`)
        .join("\n");
      return `${lines}\n\n`;
    })
    .replace(/<hr\s*\/?>/gi, "\n---\n\n")
    .replace(/<a[^>]*href="([^"]*)"[^>]*>([\s\S]*?)<\/a>/gi, (_m, href: string, inner: string) => {
      return `[${stripHtmlToPlainText(inner).trim()}](${href})`;
    })
    .replace(/<(strong|b)[^>]*>([\s\S]*?)<\/\1>/gi, "**$2**")
    .replace(/<(em|i)[^>]*>([\s\S]*?)<\/\1>/gi, "*$2*")
    .replace(/<(s|del|strike)[^>]*>([\s\S]*?)<\/\1>/gi, "~~$2~~")
    .replace(/<code[^>]*>([\s\S]*?)<\/code>/gi, "`$1`")
    .replace(/<p[^>]*>([\s\S]*?)<\/p>/gi, "$1\n\n")
    .replace(/<br\s*\/?>/gi, "\n")
    .replace(/<[^>]+>/g, "")
    .replace(/&nbsp;/gi, " ")
    .replace(/&amp;/gi, "&")
    .replace(/&lt;/gi, "<")
    .replace(/&gt;/gi, ">")
    .replace(/&quot;/gi, '"')
    .replace(/&#39;/gi, "'")
    .replace(/\n{3,}/g, "\n\n")
    .trim();

  const header = doc.title.trim() ? `# ${doc.title.trim()}\n\n` : "";
  return `${header}${md}\n`;
}

export function exportNoteAsHtml(doc: NoteDocument): string {
  const title = escapeHtml(doc.title.trim() || "Untitled Note");
  return `<!doctype html>
<html lang="en">
<head>
  <meta charset="utf-8" />
  <meta name="viewport" content="width=device-width, initial-scale=1" />
  <title>${title}</title>
  <style>
    body {
      max-width: 820px;
      margin: 40px auto;
      padding: 0 24px 64px;
      font-family: -apple-system, BlinkMacSystemFont, "Segoe UI", Roboto, sans-serif;
      line-height: 1.7;
      color: #1f2328;
      background: #ffffff;
    }
    h1.note-title {
      margin: 0 0 20px;
      padding-bottom: 12px;
      border-bottom: 1px solid #e5e7eb;
      font-size: 2rem;
    }
    pre {
      padding: 12px 16px;
      border-radius: 8px;
      background: #f6f8fa;
      overflow-x: auto;
    }
    code {
      font-family: ui-monospace, SFMono-Regular, Menlo, monospace;
      font-size: 0.9em;
    }
    blockquote {
      margin: 12px 0;
      padding: 4px 16px;
      border-left: 3px solid #cbd5e1;
      color: #475569;
    }
    table {
      border-collapse: collapse;
      width: 100%;
    }
    th, td {
      border: 1px solid #d0d7de;
      padding: 6px 10px;
      text-align: left;
    }
  </style>
</head>
<body>
  <h1 class="note-title">${title}</h1>
  <article>${doc.content || ""}</article>
</body>
</html>
`;
}
