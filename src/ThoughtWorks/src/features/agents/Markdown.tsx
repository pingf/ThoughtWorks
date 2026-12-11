/**
 * Agent messages: rendered via DishUI's `Markdown` renderer (GFM, tables, math, emoji,
 * sanitized raw HTML) with ThoughtWorks host integrations:
 * - Streaming block-level memoization so unchanged blocks keep their DOM & diagrams
 * - Fenced code blocks highlighted with the active IDE theme, with Copy & SQL Insert buttons
 * - Mermaid fences drawn via DishUI's shared `renderMermaidIn` with Copy & `onDiagramDrawn`
 * - Inline code naming a workspace file or indexed symbol opens it on click
 * - Local images read via the host; remote images load only on explicit click
 */
import {
  memo,
  useCallback,
  useEffect,
  useLayoutEffect,
  useMemo,
  useRef,
  useState,
  useSyncExternalStore,
  type ComponentProps,
} from "react";
import clsx from "clsx";
import { Marked } from "marked";
import DishuiMarkdown, { markdownSanitizeSchema, type MarkdownCodeBlock, type SanitizeSchema } from "dishui/markdown";
import { Button, Icon, IconButton } from "dishui/host";
import { highlightInto } from "@/editor/lsp/markdown";
import { mathExtension } from "@/editor/lsp/markdownMath";
import { renderMath } from "@/editor/lsp/renderMarkdownMath";
import { executeAction } from "@/platform/actions";
import { takeDetachedHtml } from "@/platform/detachedDocument";
import { tx } from "@/platform/i18n";
import { call, commands, isTauri } from "@/platform/ipc";
import { openExternalUrl } from "@/platform/openUrl";
import { basename, useProject } from "@/platform/project";
import { copyText, fileIconName } from "@/ui";
import { iconNode } from "@/ui/iconNode";
import { applyImageZoomWidth, svgDataUrlSize } from "@/ui/svgSize";
import { editorService, type DeclarationChoice } from "@/workbench/contributions";
import { ensureEditorVisible } from "@/workbench/toolwindows/store";
import { hasMermaid, renderMermaidIn } from "@/features/viewers/markdown/mermaid";
import { subscribeTheme, themeKey } from "@/platform/themeWatch";
import { fileHref, normalizeLinkPath, pathLink, symbolRef, type PathLink, type SymbolRef } from "./conversation";
import {
  fetchGithubMeta,
  getResolvedMeta,
  isStaleMeta,
  issueIcon,
  openGithubItem,
  parseGithubItemUrl,
  prIcon,
} from "./ghMeta";
import { useAgentsHomeDir } from "./home";
import { imageTarget, type MessageImages } from "./markdownImages";
import DOMPurify from "dompurify";
import type { RendererAction } from "dishui/a2ui";
import { A2uiSurfaceView, extractA2uiFence } from "./A2uiSurfaceCard";
import { fileExists, referenceHover } from "./ReferenceChip";
import { parseRemoteCoordinates, type IssueAssetState, type PullRequestAssetState } from "./sessionAssetsModel";
import { inTaskFolder, lookupSymbols, symbolTargets } from "./symbolLinks";
import { insertSqlIntoDbConsole, isSqlLanguage } from "./dbConsoleContext";
import { originRemoteUrl } from "./originRemote";
import styles from "./Session.module.css";

const escapeHtml = (s: string) =>
  s.replace(/&/g, "&amp;").replace(/</g, "&lt;").replace(/>/g, "&gt;").replace(/"/g, "&quot;");

const marked = new Marked({
  gfm: true,
  breaks: true,
  renderer: {
    code({ text, lang, raw }) {
      if (lang?.trim().split(/\s+/)[0]?.toLowerCase() !== "mermaid") return false;
      // Marked emits a code token even while its closing fence is still arriving.
      const opening = /^ {0,3}(`{3,}|~{3,})/.exec(raw)?.[1];
      const closing = /\n {0,3}(`{3,}|~{3,}) *\n?$/.exec(raw)?.[1];
      const source = `<pre><code class="language-mermaid">${escapeHtml(text)}</code></pre>`;
      return opening && closing?.startsWith(opening) ? `<div data-mermaid="">${source}</div>\n` : `${source}\n`;
    },
  },
}).use(mathExtension());

/** Rendered messages by text, least recently used first: reopening a conversation renders it again. */
const rendered = new Map<string, string>();
const RENDERED_MAX = 500;

let purifier: ReturnType<typeof DOMPurify> | null = null;

/** Whether the webview would read `value` as an address on another host: it drops blanks and takes `\` for `/`. */
const namesHost = (value: string) =>
  /^(https?:|[\\/]{2})/i.test([...value].filter((c) => c.charCodeAt(0) > 32).join(""));

function purify(): ReturnType<typeof DOMPurify> {
  if (purifier) return purifier;
  const p = DOMPurify(window);
  // A reply reaches another host only when the user asks: a link they click, an image `loadImages` holds.
  // `poster`, `background` and the `src` of other tags would fetch as soon as the reply renders.
  p.addHook("uponSanitizeAttribute", (node, data) => {
    if (data.attrName === "alt" || data.attrName === "title") return;
    if (data.attrName === "href" && node.tagName === "A") {
      // A drive letter or `file://` URL looks like an unsafe scheme to DOMPurify. Keep only validated local paths.
      const link = fileHref(data.attrValue, "");
      if (link && (/^[a-z]:\//i.test(link.path) || /^file:\/\//i.test(data.attrValue))) data.forceKeepAttr = true;
      return;
    }
    if (namesHost(data.attrValue)) data.keepAttr = false;
  });
  const sources = new WeakMap<Node, string>();
  // Preserve image-only file URLs without relaxing URI sanitizing for links or other tags.
  p.addHook("beforeSanitizeAttributes", (node) => {
    if (node.tagName !== "IMG") return;
    sources.set(node, node.getAttribute("src") ?? "");
    node.removeAttribute("src");
  });
  p.addHook("afterSanitizeAttributes", (node) => {
    const src = sources.get(node);
    if (src) node.setAttribute("data-image-src", src);
  });
  purifier = p;
  return p;
}

/**
 * `text` cut into its top-level blocks (a paragraph, a list, a fence…), each with the
 * blank lines after it, so they join back into `text`. While a reply streams only its
 * last block changes: the others keep their rendering. Reference links reach across
 * blocks, and an HTML block can open in one token and close in another, so a text with
 * either stays whole. The blocks before the last of `previous` (this text's blocks
 * before it streamed on) have ended: when `text` still starts with them, only the rest
 * is cut again.
 */
export function markdownBlocks(text: string, previous: readonly string[] = []): string[] {
  let stable = 0;
  let offset = 0;
  while (stable < previous.length - 1 && text.startsWith(previous[stable]!, offset))
    offset += previous[stable++]!.length;
  if (stable) {
    const rest = lexBlocks(text.slice(offset));
    if (rest) return [...previous.slice(0, stable), ...rest];
  }
  return lexBlocks(text) ?? [text];
}

/** `text`'s blocks, or `null` when it has to render whole. */
function lexBlocks(text: string): string[] | null {
  const tokens = marked.lexer(text);
  if (Object.keys(tokens.links).length || tokens.some((t) => t.type === "html")) return null;
  const blocks: string[] = [];
  for (const t of tokens) {
    if (t.type === "space" && blocks.length) blocks[blocks.length - 1] += t.raw;
    else blocks.push(t.raw);
  }
  // The lexer can drop what it doesn't keep in a token (trailing whitespace); keep the text whole.
  return blocks.join("") === text ? blocks : null;
}

export function markdownHtml(text: string): string {
  let html = rendered.get(text);
  if (html === undefined) {
    html = renderHtml(text);
    if (rendered.size >= RENDERED_MAX) rendered.delete(rendered.keys().next().value!);
  } else rendered.delete(text);
  rendered.set(text, html);
  return html;
}

function renderHtml(text: string): string {
  const html = marked.parse(text, { async: false }) as string;
  // Replies can quote repository content. Styles would reach the whole IDE, and the click
  // handlers below trust `data-copy` / `data-path`, which only `enhance` may set.
  const root = purify().sanitize(html, {
    USE_PROFILES: { html: true },
    RETURN_DOM: true,
    FORBID_TAGS: ["style", "form", "source"],
    FORBID_ATTR: ["style", "srcset"],
    ALLOW_DATA_ATTR: false,
    // Only the mermaid and math placeholders written by the renderer above; data attributes
    // quoted in a reply stay out.
    ADD_ATTR: ["data-mermaid", "data-math"],
  });
  if (!(root instanceof HTMLElement)) return "";
  renderMath(root);
  root.querySelectorAll("li").forEach(wrapLooseText);
  // WebKit cuts controls inside <pre> out of a text selection, even when transparent.
  root.querySelectorAll("pre").forEach((pre) => {
    if (pre.parentElement?.hasAttribute("data-mermaid")) return;
    const block = document.createElement("div");
    block.className = styles.codeBlock!;
    pre.replaceWith(block);
    block.appendChild(pre);
  });
  return takeDetachedHtml(root);
}

const BLOCK = new Set(["UL", "OL", "P", "PRE", "BLOCKQUOTE", "TABLE", "HR", "DIV", "H1", "H2", "H3", "H4", "H5", "H6"]);

/**
 * Puts the text of an item that also holds a nested list (or other blocks) in its own
 * block. Otherwise WebKit paints a stray sliver of selection from the end of that text
 * to the right edge when a selection ends there.
 */
function wrapLooseText(li: Element) {
  const nodes = [...li.childNodes];
  if (!nodes.some((n) => BLOCK.has(n.nodeName))) return;
  let run: ChildNode[] = [];
  const flush = () => {
    if (run.some((n) => n.nodeType !== Node.TEXT_NODE || n.textContent!.trim())) {
      const div = li.ownerDocument.createElement("div");
      run[0]!.before(div);
      div.append(...run);
    }
    run = [];
  };
  for (const n of nodes) {
    if (BLOCK.has(n.nodeName)) flush();
    else run.push(n);
  }
  flush();
}

export function openPathLink(link: PathLink) {
  const path = normalizeLinkPath(link.path);
  const selection = link.line === undefined ? undefined : { line: link.line, col: link.col ?? 0 };
  const openEditorFile = () => {
    ensureEditorVisible();
    const editor = editorService();
    void Promise.resolve(editor.openFile(path, { selection, focus: true, preview: false }))
      .then(() => {
        ensureEditorVisible();
        editor.focus?.();
      })
      .catch(() => {});
  };
  if (selection) {
    openEditorFile();
    return;
  }
  const trimmed = path.replace(/[\\/]+$/, "");
  if (link.path.endsWith("/") || link.path.endsWith("\\")) {
    void executeAction("navigate.selectInProjectView", trimmed || path);
    return;
  }
  const name = trimmed.slice(Math.max(trimmed.lastIndexOf("/"), trimmed.lastIndexOf("\\")) + 1);
  // Paths without a file extension (e.g. `fixtures/java-app` from Find/Search tool locations)
  // are often directories; probe first so we select them in the Project view instead of opening
  // a broken "is a directory" editor tab.
  const looksLikeFile = name.includes(".") && !name.startsWith(".");
  if (!looksLikeFile && isTauri() && typeof commands.fsProbe === "function") {
    void call(commands.fsProbe(path)).then(
      () => openEditorFile(),
      (err: unknown) => {
        const msg =
          typeof err === "object" && err && "message" in err
            ? String((err as { message: unknown }).message)
            : String(err);
        if (/is a directory/i.test(msg)) {
          void executeAction("navigate.selectInProjectView", trimmed || path);
        } else {
          openEditorFile();
        }
      },
    );
    return;
  }
  openEditorFile();
}

/** The symbol each inline code span names. */
const symbolRefs = new WeakMap<Element, SymbolRef>();
/** Whether inline code that names a symbol also names an existing file (which it then opens). */
const fileChecks = new WeakMap<Element, Promise<boolean>>();
/** Inline code naming a symbol defined in several places: the chooser's targets. */
const choices = new WeakMap<Element, DeclarationChoice[]>();
/** How long a reply's text stays unchanged before its symbols are looked up. */
const SETTLE_MS = 400;

/**
 * Shared IntersectionObserver for Markdown symbol resolution: observes each `<Markdown>`
 * block container rather than every inline `<code>` span so long conversations do not create
 * hundreds of observers or tens of thousands of `RenderInline` rect walks per frame.
 */
type SharedSymbolObserver = {
  ctor: typeof IntersectionObserver;
  observer: IntersectionObserver;
  callbacks: Map<Element, () => void>;
};
let sharedSymbolObserver: SharedSymbolObserver | null = null;

function observeMarkdownSymbols(el: Element, onVisible: () => void): () => void {
  const Ctor = globalThis.IntersectionObserver;
  if (!sharedSymbolObserver || sharedSymbolObserver.ctor !== Ctor) {
    sharedSymbolObserver?.observer.disconnect();
    const callbacks = new Map<Element, () => void>();
    const observer = new Ctor((entries) => {
      for (const entry of entries) {
        if (!entry.isIntersecting) continue;
        const cb = callbacks.get(entry.target);
        if (!cb) continue;
        callbacks.delete(entry.target);
        observer.unobserve(entry.target);
        cb();
      }
      if (callbacks.size === 0 && sharedSymbolObserver?.observer === observer) {
        observer.disconnect();
        sharedSymbolObserver = null;
      }
    });
    sharedSymbolObserver = { ctor: Ctor, observer, callbacks };
  }
  const state = sharedSymbolObserver;
  state.callbacks.set(el, onVisible);
  state.observer.observe(el);
  return () => {
    if (state.callbacks.delete(el)) {
      state.observer.unobserve(el);
      if (state.callbacks.size === 0 && sharedSymbolObserver === state) {
        state.observer.disconnect();
        sharedSymbolObserver = null;
      }
    }
  };
}

function mentionedPaths(root: HTMLElement): string[] {
  const codePaths = [...root.querySelectorAll("code")].map((code) => pathLink(code.textContent ?? "", "")?.path);
  const linkPaths = [...root.querySelectorAll("a[href]")].map(
    (anchor) => fileHref(anchor.getAttribute("href") ?? "", "")?.path,
  );
  return [...codePaths, ...linkPaths].filter((path): path is string => !!path);
}

/** Cached GitHub `owner/repo` per workspace root so PR/Issue clicks know if an item is local. */
const repoOwnerCache = new Map<string, Promise<string | null>>();

function currentGithubRepo(repoRoot: string | null): Promise<string | null> {
  if (!isTauri() || typeof commands.vcsRemotes !== "function") return Promise.resolve(null);
  const key = repoRoot ?? "";
  let cached = repoOwnerCache.get(key);
  if (!cached) {
    cached = originRemoteUrl(repoRoot).then((url) => {
      const parsed = parseRemoteCoordinates(url);
      return parsed?.kind === "github" ? parsed.repo : null;
    });
    repoOwnerCache.set(key, cached);
  }
  return cached;
}

function relativeDisplay(path: string, cwd: string): string {
  const normCwd = cwd.replace(/[\\/]+$/, "");
  if (normCwd && (path.startsWith(`${normCwd}/`) || path.startsWith(`${normCwd}\\`))) {
    return path.slice(normCwd.length + 1);
  }
  return basename(path.replace(/[\\/]+$/, "")) || path;
}

function setLeadingIcon(el: HTMLElement, icon: string, size: number) {
  let holder = el.querySelector<HTMLElement>(`:scope > .${styles.inlineEntityIcon}`);
  if (!holder) {
    holder = document.createElement("span");
    holder.className = styles.inlineEntityIcon!;
    holder.setAttribute("aria-hidden", "true");
    el.prepend(holder);
    el.style.setProperty("--reference-icon-size", `${size}px`);
    el.classList.add(styles.iconReference!);
    // A short identifier can set a table column’s minimum width. Long paths and titles must wrap.
    if (/^\S{1,16}$/u.test(el.textContent ?? "")) el.classList.add(styles.shortReference!);
  }
  holder.replaceChildren(iconNode(icon, size));
}

function markPath(element: HTMLElement, link: PathLink, cwd = "", showIcon = true) {
  element.classList.add(styles.fileLink!);
  element.dataset.path = link.path;
  if (link.line !== undefined) element.dataset.line = String(link.line);
  if (link.col !== undefined) element.dataset.col = String(link.col);
  element.title = tx`Open ${link.path}`;
  const isDir = link.path.endsWith("/") || link.path.endsWith("\\");
  const rel = relativeDisplay(link.path, cwd);
  element.dataset.refPath = link.path;
  element.dataset.refRel = isDir && !rel.endsWith("/") ? `${rel}/` : rel;
  if (link.line !== undefined) element.dataset.refLines = String(link.line + 1);
  if (showIcon) {
    const clean = link.path.replace(/[\\/]+$/, "");
    const icon = isDir ? "folder" : fileIconName(basename(clean), clean);
    setLeadingIcon(element, icon, 13);
  }
}

/** Matches a 7–40 char lowercase hex commit SHA containing both digits and a–f letters. */
function isCommitSha(text: string): boolean {
  return /^[0-9a-f]{7,40}$/.test(text) && /[0-9]/.test(text) && /[a-f]/.test(text);
}

const DIR_REF = /^(?:\.\/)?([\w.@-]+(?:\/[\w.@-]+)*)\/$/;
const namedFilesCache = new Map<string, Promise<string[]>>();
const NAMED_FILES_CACHE_MAX = 200;

function findFilesNamedCached(name: string): Promise<string[]> {
  let pending = namedFilesCache.get(name);
  if (!pending) {
    if (namedFilesCache.size >= NAMED_FILES_CACHE_MAX) {
      const oldest = namedFilesCache.keys().next().value;
      if (oldest !== undefined) namedFilesCache.delete(oldest);
    }
    pending =
      typeof commands.findFilesNamed === "function"
        ? call(commands.findFilesNamed(name))
            .then((res) => (Array.isArray(res) ? res : []))
            .catch(() => [])
        : Promise.resolve([]);
    namedFilesCache.set(name, pending);
  }
  return pending;
}

function parentDir(path: string): string | null {
  const normalized = path.replace(/\\/g, "/").replace(/\/+$/, "");
  const slash = normalized.lastIndexOf("/");
  return slash > 0 ? normalized.slice(0, slash) : null;
}

function extractDirRef(text: string, cwd: string): string | null {
  const t = text.trim();
  if (!t || /\s|:\/\//.test(t)) return null;
  const absolute = t.startsWith("/");
  const m = DIR_REF.exec(absolute ? t.slice(1) : t);
  if (!m) return null;
  return absolute ? `/${m[1]!}` : `${cwd.replace(/\/$/, "")}/${m[1]!}`;
}

type ResolvedInlineFile = { kind: "single"; link: PathLink } | { kind: "multiple"; paths: string[]; link: PathLink };

async function resolveInlineFile(
  rawText: string,
  link: PathLink,
  cwd: string,
  recentDirs: readonly string[],
): Promise<ResolvedInlineFile | null> {
  if (await fileExists(link.path)) return { kind: "single", link };
  const trimmed = rawText.trim();
  if (
    trimmed.startsWith("/") ||
    /^%2f/i.test(trimmed) ||
    /^[a-z](?::|%3a)(?:[\\/]|%2f|%5c)/i.test(trimmed) ||
    /^file:\/\//i.test(trimmed)
  ) {
    return null;
  }
  const withoutHash = trimmed.split("#", 1)[0] ?? trimmed;
  let decoded = withoutHash;
  try {
    decoded = decodeURIComponent(withoutHash);
  } catch {
    // Keep raw text when percent-decoding fails.
  }
  const rel = decoded
    .replace(/\\/g, "/")
    .replace(/^\.\//, "")
    .replace(/:\d+(?::\d+)?$/, "");
  if (!rel) return null;

  // 1. Resolve relative to directories recently mentioned in the same reply (e.g. `src/host/` + `adapter.tsx`).
  if (recentDirs.length > 0) {
    const candidates = recentDirs.map((dir) => `${dir}/${rel}`);
    const checks = await Promise.all(candidates.map((candidate) => fileExists(candidate)));
    const hit = checks.findIndex(Boolean);
    if (hit !== -1) {
      return { kind: "single", link: { ...link, path: candidates[hit]! } };
    }
  }

  // 2. Fallback to the workspace file index by exact filename.
  const baseName = rel.split("/").pop() ?? rel;
  const all = await findFilesNamedCached(baseName);
  if (!Array.isArray(all) || !all.length) return null;
  const suffix = `/${rel}`;
  const matching = all.map((p) => p.replace(/\\/g, "/")).filter((p) => p === rel || p.endsWith(suffix));
  if (!matching.length) return null;
  const normalizedCwd = cwd.replace(/\\/g, "/").replace(/\/$/, "");
  const inCwd = normalizedCwd ? matching.filter((p) => p.startsWith(`${normalizedCwd}/`)) : matching;
  const candidates = inCwd.length ? inCwd : matching;
  if (candidates.length === 1) {
    return { kind: "single", link: { ...link, path: candidates[0]! } };
  }
  for (const dir of recentDirs) {
    const inDir = candidates.find((p) => parentDir(p) === dir || p.startsWith(`${dir}/`));
    if (inDir) return { kind: "single", link: { ...link, path: inDir } };
  }
  return { kind: "multiple", paths: candidates, link };
}

/** Links `spans` of the reply in `root` to their definitions: one index lookup for all their names. */
async function linkSymbols(root: HTMLElement, spans: HTMLElement[], cwd: string) {
  const projectRoot = useProject.getState().project?.root ?? cwd;
  const refs = spans.map((code) => symbolRefs.get(code)!);
  const answers = lookupSymbols(
    projectRoot,
    refs.map((ref) => ref.name),
  );
  const mentioned = mentionedPaths(root);
  await Promise.all(
    spans.map(async (code, at) => {
      if (await fileChecks.get(code)) return;
      const ref = refs[at]!;
      const found = (await answers.get(ref.name)!).map((symbol) => inTaskFolder(symbol, projectRoot, cwd));
      const targets = symbolTargets(ref, found, mentioned, cwd);
      if (!code.isConnected || !targets.length) return;
      if (targets.length > 1) {
        code.classList.add(styles.fileLink!);
        choices.set(code, targets);
        return;
      }
      const { path, range } = targets[0]!;
      markPath(code, { path, line: range.start.line, col: range.start.col }, cwd, false);
    }),
  );
}

/**
 * Sanitization schema for agent replies rendered through DishUI's `Markdown`.
 * Extends DishUI's GitHub-style schema: `href` and `src` protocol validation is
 * delegated to `agentUrlTransform` (strict allowlist for `http(s):`, `#`, `fileHref`)
 * and `AgentImage` (`imageTarget`), so Windows drive-letter & percent-encoded local
 * paths survive sanitization while `javascript:` and unsafe URLs are still stripped.
 */
const AGENT_SANITIZE: SanitizeSchema = {
  ...markdownSanitizeSchema,
  tagNames: [...(markdownSanitizeSchema.tagNames ?? []), "button", "video", "picture"],
  attributes: {
    ...markdownSanitizeSchema.attributes,
    button: [],
    video: [],
  },
  protocols: {
    ...markdownSanitizeSchema.protocols,
    href: undefined,
    src: undefined,
  },
};

function agentUrlTransform(url: string, key: string, node: { tagName?: string }): string {
  if (key === "href" && node.tagName === "a") {
    if (
      /^https?:/i.test(url) ||
      url.startsWith("#") ||
      (/^~[\\/]/.test(url) && ![...url].some((c) => c.charCodeAt(0) < 32 || c.charCodeAt(0) === 127)) ||
      fileHref(url, "")
    )
      return url;
    return "";
  }
  if (key === "src" && node.tagName === "img") return url;
  return "";
}

function hasClosedMermaidFence(source: string, code: string): boolean {
  const target = code.replace(/\r\n?/g, "\n").replace(/\n+$/, "");
  const lines = source.replace(/\r\n?/g, "\n").split("\n");
  for (let i = 0; i < lines.length; i++) {
    const stripped = lines[i]!.replace(/^(?: {0,3}> ?)+/, "");
    const open = /^ {0,3}(`{3,}|~{3,})[ \t]*mermaid(?:\s|$)/i.exec(stripped);
    if (!open) continue;
    const fence = open[1]!;
    const closeRe = new RegExp(`^ {0,3}${fence[0]}{${fence.length},}[ \\t]*$`);
    const body: string[] = [];
    for (let j = i + 1; j < lines.length; j++) {
      const inner = lines[j]!.replace(/^(?: {0,3}> ?)+/, "");
      if (closeRe.test(inner)) {
        if (body.join("\n").replace(/\n+$/, "") === target) return true;
        i = j;
        break;
      }
      body.push(inner);
    }
  }
  return false;
}

function AgentCodeBlock({ block, blockSource }: { block: MarkdownCodeBlock; blockSource: string }) {
  const codeRef = useRef<HTMLElement>(null);
  const lang = block.language.trim().split(/\s+/)[0] || null;
  const text = block.code.replace(/\n+$/, "");
  const isMermaid = lang?.toLowerCase() === "mermaid";
  const copyLabel = tx("Copy Code");

  useLayoutEffect(() => {
    if (isMermaid || !codeRef.current) return;
    codeRef.current.textContent = text;
    void highlightInto(codeRef.current, text, lang);
  }, [text, lang, isMermaid]);

  if (isMermaid) {
    const closed = hasClosedMermaidFence(blockSource, text);
    return (
      <div className={closed ? undefined : styles.codeBlock} data-mermaid={closed ? "" : undefined}>
        <pre>
          <code className="language-mermaid">{text}</code>
        </pre>
        <IconButton
          icon="copy"
          size="small"
          iconSize={14}
          className={styles.codeCopy}
          title={copyLabel}
          aria-label={copyLabel}
          data-copy={text}
        />
        <span className={styles.diagramPending}>{tx("Generating diagram…")}</span>
      </div>
    );
  }

  const insertLabel = tx("Insert to DB Console");
  return (
    <div className={styles.codeBlock}>
      <pre>
        <code ref={codeRef} className={lang ? `language-${lang}` : undefined}>
          {text}
        </code>
      </pre>
      {isSqlLanguage(lang) && (
        <Button
          variant="ghost"
          size="small"
          className={styles.codeInsertSql}
          title={insertLabel}
          aria-label={insertLabel}
          data-insert-sql={text}
        >
          <Icon name="database" size={13} />
          <span>{insertLabel}</span>
        </Button>
      )}
      <IconButton
        icon="copy"
        size="small"
        iconSize={14}
        className={styles.codeCopy}
        title={copyLabel}
        aria-label={copyLabel}
        data-copy={text}
      />
    </div>
  );
}

/** Refresh callbacks for GitHub PR/Issue pills so unchanged memoized blocks refresh when stale. */
const githubPillRefreshers = new WeakMap<HTMLAnchorElement, () => void>();

type AnchorProps = ComponentProps<"a"> & { node?: unknown };

function AgentLink({
  cwd,
  home,
  href,
  title,
  className,
  node: _node,
  children,
  ...rest
}: AnchorProps & { cwd: string; home: string | null }) {
  const anchorRef = useRef<HTMLAnchorElement>(null);
  const ghPendingRef = useRef(false);
  const rawHref = typeof href === "string" && href ? href : undefined;
  const postSeq = rawHref?.match(/^#post-(\d+)$/)?.[1];
  const link = !postSeq && rawHref ? fileHref(rawHref, cwd, home) : null;
  const gh = !postSeq && !link && rawHref ? parseGithubItemUrl(rawHref) : null;
  const cachedGh = gh ? getResolvedMeta(gh.cacheKey) : undefined;
  const [fetchedGh, setFetchedGh] = useState<{
    key: string;
    title?: string;
    state?: PullRequestAssetState | IssueAssetState;
  } | null>(null);

  const ghCacheKey = gh?.cacheKey;
  const ghOwnerRepo = gh?.ownerRepo;
  const ghKind = gh?.kind;
  const ghNumber = gh?.number;
  const refreshGh = useCallback(() => {
    if (!ghCacheKey || !ghOwnerRepo || !ghKind || ghNumber === undefined || !isTauri()) return;
    const latest = getResolvedMeta(ghCacheKey);
    if (latest) {
      setFetchedGh((prev) =>
        prev?.key === ghCacheKey && prev.title === latest.title && prev.state === latest.state
          ? prev
          : { key: ghCacheKey, title: latest.title, state: latest.state },
      );
    }
    if (ghPendingRef.current || (latest !== undefined && !isStaleMeta(ghCacheKey))) return;
    ghPendingRef.current = true;
    void fetchGithubMeta(null, ghCacheKey, ghOwnerRepo, ghKind, ghNumber)
      .then((meta) => {
        if (meta) setFetchedGh({ key: ghCacheKey, title: meta.title, state: meta.state });
      })
      .finally(() => {
        ghPendingRef.current = false;
      });
  }, [ghCacheKey, ghOwnerRepo, ghKind, ghNumber]);

  useLayoutEffect(() => {
    const anchor = anchorRef.current;
    if (!anchor || !ghCacheKey) return;
    githubPillRefreshers.set(anchor, refreshGh);
    return () => {
      if (githubPillRefreshers.get(anchor) === refreshGh) githubPillRefreshers.delete(anchor);
    };
  }, [ghCacheKey, refreshGh]);

  useEffect(() => {
    refreshGh();
  }, [refreshGh]);

  const ghMeta = gh ? (fetchedGh?.key === gh.cacheKey ? fetchedGh : cachedGh) : undefined;
  const ghState = gh ? (ghMeta?.state ?? "open") : undefined;

  const location =
    link?.line === undefined ? "" : `:${link.line + 1}${link.col === undefined ? "" : `:${link.col + 1}`}`;
  const target = rawHref && !postSeq ? (link ? `${link.path}${location}` : rawHref) : undefined;
  const resolvedTitle =
    gh && ghMeta?.title
      ? `#${gh.number} — ${ghMeta.title}\n${rawHref}`
      : target
        ? title && title !== target
          ? `${title}\n${target}`
          : target
        : title;

  const isDir = !!link && (link.path.endsWith("/") || link.path.endsWith("\\"));
  const rel = link ? relativeDisplay(link.path, cwd) : undefined;
  const refRel = link && rel !== undefined ? (isDir && !rel.endsWith("/") ? `${rel}/` : rel) : undefined;

  useLayoutEffect(() => {
    const anchor = anchorRef.current;
    if (!anchor || anchor.querySelector("img")) return;
    if (link) {
      const clean = link.path.replace(/[\\/]+$/, "");
      setLeadingIcon(anchor, isDir ? "folder" : fileIconName(basename(clean), clean), 13);
    } else if (gh && ghState) {
      setLeadingIcon(
        anchor,
        gh.kind === "pr" ? prIcon(ghState as PullRequestAssetState) : issueIcon(ghState as IssueAssetState),
        13,
      );
    }
  }, [link?.path, isDir, gh?.kind, ghState]);

  return (
    <a
      {...rest}
      ref={anchorRef}
      href={rawHref}
      title={resolvedTitle}
      className={clsx(className, link && styles.fileLink, gh && styles.entityLink)}
      data-post-seq={postSeq}
      data-ref-path={link?.path}
      data-ref-rel={refRel}
      data-ref-lines={link?.line !== undefined ? String(link.line + 1) : undefined}
      data-gh-kind={gh?.kind}
      data-gh-repo={gh?.ownerRepo}
      data-gh-number={gh ? String(gh.number) : undefined}
      data-gh-state={ghState}
    >
      {children}
    </a>
  );
}

type ImgProps = ComponentProps<"img"> & { node?: unknown };

function AgentImage({
  cwd,
  images,
  retryKey,
  onImageLoaded,
  src,
  alt,
  node: _node,
  onLoad,
  onError,
  ...rest
}: ImgProps & { cwd: string; images: MessageImages; retryKey: string; onImageLoaded?: () => void }) {
  const imgRef = useRef<HTMLImageElement>(null);
  const source = typeof src === "string" ? src : "";
  const target = useMemo(() => imageTarget(source, cwd), [source, cwd]);
  const isDataUrl = !!target && "url" in target && /^data:/i.test(target.url);
  const remoteUrl = target && "url" in target && !isDataUrl ? target.url : null;
  const localPath = target && "path" in target ? target.path : null;

  const [askedUrl, setAskedUrl] = useState<string | null>(null);
  const [loadedLocal, setLoadedLocal] = useState<{ path: string; url?: string; failed?: boolean } | null>(null);
  const [failedSource, setFailedSource] = useState<string | null>(null);

  const askedRemote = !!remoteUrl && (images.asked.has(remoteUrl) || askedUrl === remoteUrl);
  const decodeFailed = failedSource === source;

  useEffect(() => {
    if (!localPath) return;
    let alive = true;
    let pending = images.reads.get(localPath);
    if (!pending) {
      pending = call(commands.fsReadImage(localPath));
      images.reads.set(localPath, pending);
      void pending.catch(() => images.reads.delete(localPath));
    }
    void pending.then(
      (url) => {
        if (alive) setLoadedLocal({ path: localPath, url });
      },
      () => {
        if (alive) setLoadedLocal({ path: localPath, failed: true });
      },
    );
    return () => {
      alive = false;
    };
  }, [localPath, images, source, retryKey]);

  const currentLocal = localPath && loadedLocal?.path === localPath ? loadedLocal : null;
  const failed = !target || decodeFailed || !!currentLocal?.failed;
  const resolvedSrc = failed
    ? undefined
    : isDataUrl
      ? (target as { url: string }).url
      : remoteUrl
        ? askedRemote
          ? remoteUrl
          : undefined
        : currentLocal?.url;
  const holdingRemote = !!remoteUrl && !askedRemote && !failed;
  const resolvedAlt = failed ? tx`Unable to load image: ${source}` : alt;

  const sizeImage = (img: HTMLImageElement, size: { w: number; h: number }) => {
    img.style.setProperty("--image-fit-width", `calc(var(--image-preview-height) * ${size.w / size.h})`);
    return applyImageZoomWidth(img, size);
  };

  useLayoutEffect(() => {
    const img = imgRef.current;
    if (!img) return;
    const svgSize = resolvedSrc ? svgDataUrlSize(resolvedSrc) : null;
    if (svgSize && sizeImage(img, svgSize) && !isDataUrl) onImageLoaded?.();
    else applyImageZoomWidth(img);
    if (
      resolvedSrc &&
      !img.hasAttribute("data-natural-width") &&
      img.complete &&
      img.naturalWidth > 0 &&
      img.naturalHeight > 0
    ) {
      sizeImage(img, { w: img.naturalWidth, h: img.naturalHeight });
    }
  }, [resolvedSrc, isDataUrl, onImageLoaded, rest.width, rest.height]);

  return (
    <>
      {holdingRemote && (
        <Button
          variant="ghost"
          size="small"
          className={styles.loadImage}
          title={remoteUrl}
          onClick={() => {
            images.asked.add(remoteUrl);
            setAskedUrl(remoteUrl);
          }}
        >
          {tx`Load image from ${new URL(remoteUrl).host}`}
        </Button>
      )}
      <img
        {...rest}
        ref={imgRef}
        src={resolvedSrc}
        alt={resolvedAlt}
        hidden={holdingRemote}
        referrerPolicy="no-referrer"
        onLoad={(e) => {
          const img = e.currentTarget;
          if (!img.hasAttribute("data-natural-width") && img.naturalWidth > 0 && img.naturalHeight > 0) {
            if (sizeImage(img, { w: img.naturalWidth, h: img.naturalHeight }) && !isDataUrl) {
              onImageLoaded?.();
            }
          } else if (!isDataUrl) {
            onImageLoaded?.();
          }
          onLoad?.(e);
        }}
        onError={(e) => {
          setFailedSource(source);
          onError?.(e);
        }}
      />
    </>
  );
}

const MarkdownBlock = memo(function MarkdownBlock({
  source,
  cwd,
  home,
  images,
  onImageLoaded,
}: {
  source: string;
  cwd: string;
  home: string | null;
  images: MessageImages;
  onImageLoaded: () => void;
}) {
  const blockRef = useRef<HTMLDivElement>(null);
  const codeRenderer = useCallback(
    (block: MarkdownCodeBlock) => <AgentCodeBlock block={block} blockSource={source} />,
    [source],
  );
  const components = useMemo(
    () => ({
      a: (props: AnchorProps) => <AgentLink {...props} cwd={cwd} home={home} />,
      img: (props: ImgProps) => (
        <AgentImage {...props} cwd={cwd} images={images} retryKey={source} onImageLoaded={onImageLoaded} />
      ),
    }),
    [cwd, home, images, source, onImageLoaded],
  );

  useLayoutEffect(() => {
    const root = blockRef.current;
    if (!root) return;
    root.querySelectorAll<HTMLElement>("code").forEach((code) => {
      if (code.parentElement?.tagName === "PRE" || code.closest("a")) return;
      const text = code.textContent ?? "";
      const ref = symbolRef(text);
      if (ref) symbolRefs.set(code, ref);
    });
  }, [source, cwd]);

  return (
    <div ref={blockRef} className={styles.markdownBlock}>
      <DishuiMarkdown
        content={source}
        enableGfm
        enableEmoji
        enableKatex
        enableMermaid={false}
        enableMarkmap={false}
        enableWikiLinks={false}
        enableSlug={false}
        enableMdx
        sanitize={AGENT_SANITIZE}
        localResourcesOnly
        urlTransform={agentUrlTransform}
        codeRenderer={codeRenderer}
        components={components}
        className={styles.dishuiMarkdown}
      />
    </div>
  );
});

const BOARD_PROSE_TOKEN = /(`+)[^`]*?\1|\[[^\]]*\]\([^)]*\)|<[^>]+>|https?:\/\/\S+|(?<![\w#])#(\d+)\b/g;

/** Rewrites prose `#N` board citations (1 <= N < seq) into `#post-N` links while preserving code and links. */
function linkBoardCitations(source: string, seq: number): string {
  if (seq <= 1 || !source.includes("#")) return source;
  const lines = source.split("\n");
  let fence: { char: string; len: number } | null = null;
  for (let i = 0; i < lines.length; i++) {
    const line = lines[i]!;
    const stripped = line.replace(/^(?: {0,3}> ?)+/, "");
    if (fence) {
      const close = new RegExp(`^ {0,3}${fence.char}{${fence.len},}[ \\t]*$`);
      if (close.test(stripped)) fence = null;
      continue;
    }
    const open = /^ {0,3}(`{3,}|~{3,})/.exec(stripped);
    if (open) {
      const marker = open[1]!;
      fence = { char: marker[0]!, len: marker.length };
      continue;
    }
    if (!line.includes("#")) continue;
    lines[i] = line.replace(BOARD_PROSE_TOKEN, (match, _code, num: string | undefined) => {
      if (!num) return match;
      const n = Number(num);
      return n >= 1 && n < seq ? `[#${n}](#post-${n})` : match;
    });
  }
  return lines.join("\n");
}

export function Markdown({
  text,
  streaming = false,
  cwd,
  onDiagramDrawn,
  onA2uiAction,
  boardPost,
}: {
  text: string;
  streaming?: boolean;
  boardPost?: { seq: number; onJump: (seq: number) => void };
  cwd: string;
  /** A diagram drew after the message rendered: the conversation may follow the end. */
  onDiagramDrawn?: () => void;
  /** Dispatched when the user clicks an action inside an inline A2UI surface block. */
  onA2uiAction?: (action: RendererAction) => void;
}) {
  const home = useAgentsHomeDir();
  const ref = useRef<HTMLDivElement>(null);
  const [images] = useState<MessageImages>(() => ({ reads: new Map(), asked: new Set() }));
  const onDiagramDrawnRef = useRef(onDiagramDrawn);
  const boardSeq = boardPost?.seq ?? 0;
  /** The last drawing of each mermaid block, stood in while a changed one renders. */
  const diagrams = useRef<Node[]>([]);
  // Diagrams are drawn in the active theme's colours: a theme change redraws them.
  const theme = useSyncExternalStore(subscribeTheme, themeKey, () => "");
  useLayoutEffect(() => {
    onDiagramDrawnRef.current = onDiagramDrawn;
  }, [onDiagramDrawn]);
  const onImageLoaded = useCallback(() => {
    onDiagramDrawnRef.current?.();
  }, []);

  const blocks = useMemo(
    () => markdownBlocks(boardSeq > 0 ? linkBoardCitations(text, boardSeq) : text),
    [text, boardSeq],
  );

  // Link inline code file paths across the whole reply, using nearby directory context
  // (e.g. `src/host/` followed by `adapter.tsx`) and the workspace file index as fallbacks.
  useLayoutEffect(() => {
    const root = ref.current;
    if (!root) return;
    let alive = true;
    const recentDirs: string[] = [];
    const rememberDir = (dir: string | null) => {
      if (!dir) return;
      const idx = recentDirs.indexOf(dir);
      if (idx !== -1) recentDirs.splice(idx, 1);
      recentDirs.unshift(dir);
      if (recentDirs.length > 12) recentDirs.pop();
    };

    const nodes = root.querySelectorAll<HTMLElement>("a[href], code");
    nodes.forEach((el) => {
      if (el.tagName === "A") {
        const href = el.getAttribute("href") ?? "";
        const link = fileHref(href, cwd, home);
        if (link) rememberDir(parentDir(link.path));
        return;
      }
      if (el.parentElement?.tagName === "PRE" || el.closest("a")) return;
      const raw = el.textContent ?? "";
      const dir = extractDirRef(raw, cwd);
      if (dir) {
        rememberDir(dir);
        return;
      }
      const link = pathLink(raw, cwd, home);
      if (link) {
        if (raw.includes("/")) rememberDir(parentDir(link.path));
        if (el.dataset.path) return;
        const dirsSnapshot = [...recentDirs];
        const check = resolveInlineFile(raw, link, cwd, dirsSnapshot).then((resolved) => {
          if (!alive || !el.isConnected || !resolved) return false;
          if (resolved.kind === "single") {
            markPath(el, resolved.link, cwd, true);
            return true;
          }
          el.classList.add(styles.fileLink!);
          el.title = tx`Open ${raw.trim()}`;
          const line = resolved.link.line ?? 0;
          const col = resolved.link.col ?? 0;
          choices.set(
            el,
            resolved.paths.map((path) => ({
              name: path.split("/").pop() ?? raw.trim(),
              kind: "file",
              container: parentDir(path),
              path,
              range: { start: { line, col }, end: { line, col } },
            })),
          );
          return true;
        });
        if (symbolRefs.has(el)) fileChecks.set(el, check);
        return;
      }
      if (isCommitSha(raw.trim())) {
        const sha = raw.trim();
        el.classList.add(styles.commitChip!);
        el.dataset.commitSha = sha;
        el.title = tx("Show Commit in Git Log");
        setLeadingIcon(el, "commit", 12);
      }
    });
    return () => {
      alive = false;
    };
  }, [text, cwd, home]);
  useEffect(() => (ref.current ? referenceHover(ref.current) : undefined), []);
  // Include GitHub pills in unchanged memoized blocks reused across streamed chunks.
  useEffect(() => {
    const root = ref.current;
    if (!root || !isTauri()) return;
    for (const anchor of root.querySelectorAll<HTMLAnchorElement>("a[data-gh-kind]")) {
      githubPillRefreshers.get(anchor)?.();
    }
  });
  /** Symbol spans already looked up (or being looked up). */
  const looked = useRef(new WeakSet<Element>());
  // Symbols: once the text stops changing (a streamed reply changes its last block on every
  // chunk), resolve its un-looked-up spans when the Markdown block comes into view.
  useEffect(() => {
    const root = ref.current;
    if (!root) return;
    let unobserve: (() => void) | null = null;
    const lookUp = (spans: HTMLElement[]) => {
      spans.forEach((span) => looked.current.add(span));
      if (spans.length) void linkSymbols(root, spans, cwd);
    };
    const timer = setTimeout(() => {
      const spans = [...root.querySelectorAll<HTMLElement>("code")].filter(
        (code) => symbolRefs.has(code) && !looked.current.has(code),
      );
      if (!spans.length) return;
      if (typeof IntersectionObserver === "undefined") {
        lookUp(spans);
        return;
      }
      unobserve = observeMarkdownSymbols(root, () => {
        const pending = [...root.querySelectorAll<HTMLElement>("code")].filter(
          (code) => symbolRefs.has(code) && !looked.current.has(code),
        );
        lookUp(pending);
      });
    }, SETTLE_MS);
    return () => {
      clearTimeout(timer);
      unobserve?.();
    };
  }, [text, cwd]);

  // Mermaid diagrams: before paint, so cached ones don't flash their source. Only a
  // draw that lands after the render needs the follow — cached ones are in place by
  // the time the conversation's own render pass scrolls.
  useLayoutEffect(() => {
    const root = ref.current;
    if (!root || !hasMermaid(root)) return;
    const pass = renderMermaidIn(root, diagrams.current);
    let live = true;
    if (pass.async) void pass.done.then(() => live && onDiagramDrawn?.());
    return () => {
      live = false;
      pass.cancel();
    };
  }, [text, theme, onDiagramDrawn]);

  return (
    <div
      ref={ref}
      className={styles.markdown}
      data-streaming={streaming || undefined}
      onClick={(e) => {
        const target = e.target as HTMLElement;
        const insertSql = target.closest<HTMLElement>("button[data-insert-sql]");
        if (insertSql) {
          insertSqlIntoDbConsole(insertSql.dataset.insertSql ?? "");
          return;
        }
        const copy = target.closest<HTMLElement>("button[data-copy]");
        if (copy) {
          void copyText(copy.dataset.copy ?? "");
          return;
        }
        const code = target.closest<HTMLElement>("code");
        const targets = code && choices.get(code);
        if (targets && !window.getSelection()?.toString()) {
          e.preventDefault();
          e.stopPropagation();
          const rect = code.getBoundingClientRect();
          const name = symbolRefs.get(code)?.name ?? code.textContent?.trim() ?? "";
          void editorService().chooseDeclaration?.(targets, name, { x: rect.left, y: rect.bottom + 2 });
          return;
        }
        const file = target.closest<HTMLElement>("code[data-path]");
        if (file && !window.getSelection()?.toString()) {
          e.preventDefault();
          e.stopPropagation();
          const line = file.dataset.line === undefined ? undefined : Number(file.dataset.line);
          const col = file.dataset.col === undefined ? undefined : Number(file.dataset.col);
          openPathLink({ path: file.dataset.path!, line, col });
          return;
        }
        const commitEl = target.closest<HTMLElement>("code[data-commit-sha]");
        if (commitEl && !window.getSelection()?.toString()) {
          void executeAction("vcs.showCommit", commitEl.dataset.commitSha!);
          return;
        }
        const a = target.closest("a");
        if (!a) return;
        e.preventDefault();
        e.stopPropagation();
        const href = a.getAttribute("href") ?? "";
        if (boardPost && a.dataset.postSeq) {
          boardPost.onJump(Number(a.dataset.postSeq));
          return;
        }
        if (a.dataset.ghKind && a.dataset.ghNumber) {
          const kind = a.dataset.ghKind as "pr" | "issue";
          const number = Number(a.dataset.ghNumber);
          const ownerRepo = a.dataset.ghRepo ?? null;
          void currentGithubRepo(null).then((localRepo) =>
            openGithubItem({ kind, number, ownerRepo, url: href }, localRepo),
          );
          return;
        }
        if (/^https?:/i.test(href)) void openExternalUrl(href);
        else {
          const link = fileHref(href, cwd, home);
          if (link) {
            const isAbsolute =
              /^file:\/\//i.test(href) ||
              /^(?:\/|%2f)/i.test(href) ||
              /^~[\\/]/.test(href) ||
              /^[a-z](?::|%3a)(?:[\\/]|%2f|%5c)/i.test(href);
            if (isAbsolute) {
              openPathLink(link);
            } else {
              const replyDirs: string[] = [];
              const root = ref.current;
              if (root) {
                for (const el of root.querySelectorAll<HTMLElement>("a[href], code")) {
                  if (el === a) break;
                  const dir =
                    el.tagName === "A"
                      ? parentDir(fileHref(el.getAttribute("href") ?? "", cwd, home)?.path ?? "")
                      : (extractDirRef(el.textContent ?? "", cwd) ??
                        (el.dataset.path ? parentDir(el.dataset.path) : null));
                  if (dir && !replyDirs.includes(dir)) replyDirs.unshift(dir);
                }
              }
              void resolveInlineFile(href, link, cwd, replyDirs)
                .then((resolved) => {
                  if (resolved?.kind === "single") {
                    openPathLink(resolved.link);
                  } else if (resolved?.kind === "multiple") {
                    const rect = a.getBoundingClientRect();
                    const line = resolved.link.line ?? 0;
                    const col = resolved.link.col ?? 0;
                    void editorService().chooseDeclaration?.(
                      resolved.paths.map((path) => ({
                        name: path.split("/").pop() ?? href,
                        kind: "file",
                        container: parentDir(path),
                        path,
                        range: { start: { line, col }, end: { line, col } },
                      })),
                      href,
                      { x: rect.left, y: rect.bottom + 2 },
                    );
                  } else {
                    openPathLink(link);
                  }
                })
                .catch(() => openPathLink(link));
            }
          }
        }
      }}
    >
      {blocks.map((block, i) => {
        const a2ui = extractA2uiFence(block);
        // oxlint-disable-next-line react/no-array-index-key -- items may repeat or are positional; index is the stable identity
        if (a2ui != null) return <A2uiSurfaceView key={i} jsonl={a2ui} onAction={onA2uiAction} />;
        return (
          // oxlint-disable-next-line react/no-array-index-key -- items may repeat or are positional; index is the stable identity
          <MarkdownBlock key={i} source={block} cwd={cwd} home={home} images={images} onImageLoaded={onImageLoaded} />
        );
      })}
    </div>
  );
}
