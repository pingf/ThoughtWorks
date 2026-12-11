/**
 * The rendered Markdown of the preview: dishui's `Markdown` renderer as is
 * (GFM, math, emoji, code highlighting, Mermaid, typography), with only the
 * host integration plugged in: sanitized raw HTML, `data-sourcepos` on blocks
 * for scroll sync, the inherited content palette for code and diagrams, and local
 * images loaded through the backend (the CSP blocks file URLs).
 */
import {
  memo,
  useEffect,
  useLayoutEffect,
  useMemo,
  useRef,
  useState,
  useSyncExternalStore,
  type ComponentProps,
} from "react";
import clsx from "clsx";
import Markdown, { markdownSanitizeSchema, type SanitizeSchema } from "dishui/markdown";
import { readImageObjectUrl, type ImageUrlHandle } from "@/platform/binaryIpc";
import { fontsLoaded } from "@/platform/fonts";
import { applyImageZoomWidth, svgDataUrlSize } from "@/ui/svgSize";
import { useMarkdownSoftLineBreaks } from "@/platform/languageSettings";
import { useMarkdownLayout } from "./modes";
import { previewUrl, resolveLink } from "./render";
import { attachDiagramTools } from "./mermaidTools";
import styles from "./Markdown.module.css";

/** GitHub's rules, plus inline `data:` images (remote ones are blocked by `PreviewImage`). */
const SANITIZE: SanitizeSchema = {
  ...markdownSanitizeSchema,
  protocols: {
    ...markdownSanitizeSchema.protocols,
    href: [...(markdownSanitizeSchema.protocols?.href ?? []), "file"],
    src: [...(markdownSanitizeSchema.protocols?.src ?? []), "file", "data"],
  },
};

/** Loaded local images by absolute path (blob or data URLs), shared by all previews. */
const imageCache = new Map<string, Promise<ImageUrlHandle>>();
const IMAGE_CACHE_LIMIT = 64;

function imageUrl(path: string): Promise<string> {
  let p = imageCache.get(path);
  if (!p) {
    p = readImageObjectUrl(path);
    p.catch(() => {
      if (imageCache.get(path) === p) imageCache.delete(path);
    });
    if (imageCache.size >= IMAGE_CACHE_LIMIT) {
      const oldestKey = imageCache.keys().next().value!;
      const evicted = imageCache.get(oldestKey);
      imageCache.delete(oldestKey);
      void evicted?.then((h) => h.revoke()).catch(() => {});
    }
    imageCache.set(path, p);
  }
  return p.then((h) => h.url);
}

type ImgProps = ComponentProps<"img"> & { node?: unknown };

/** An image of the file at `path`: inline data and local files are shown, remote images are not loaded. */
function PreviewImage({ path, src, node: _node, className, onLoad, ...rest }: ImgProps & { path?: string }) {
  const imgRef = useRef<HTMLImageElement>(null);
  const source = typeof src === "string" ? src : "";
  const inline = /^data:image\//i.test(source);
  const target = source && !inline && path ? resolveLink(path, source) : null;
  const file = target?.kind === "file" ? target.path : null;
  const [loaded, setLoaded] = useState<{ file: string; url?: string; failed?: boolean } | null>(null);
  useEffect(() => {
    if (!file) return;
    let live = true;
    imageUrl(file).then(
      (url) => live && setLoaded({ file, url }),
      () => live && setLoaded({ file, failed: true }),
    );
    return () => {
      live = false;
    };
  }, [file]);
  const current = file && loaded?.file === file ? loaded : null;
  const resolvedUrl = inline ? source : current?.url;
  const remote = !!source && !inline && !file;
  const blocked = !source || remote || !!current?.failed;
  useLayoutEffect(() => {
    const img = imgRef.current;
    if (!img) return;
    applyImageZoomWidth(img, resolvedUrl ? svgDataUrlSize(resolvedUrl) : null);
    if (!img.hasAttribute("data-natural-width") && img.complete && img.naturalWidth > 0 && img.naturalHeight > 0) {
      applyImageZoomWidth(img, { w: img.naturalWidth, h: img.naturalHeight });
    }
  }, [resolvedUrl, rest.width, rest.height]);
  return (
    <img
      {...rest}
      ref={imgRef}
      data-src={source || undefined}
      src={resolvedUrl}
      onLoad={(e) => {
        const img = e.currentTarget;
        if (!img.hasAttribute("data-natural-width") && img.naturalWidth > 0 && img.naturalHeight > 0) {
          applyImageZoomWidth(img, { w: img.naturalWidth, h: img.naturalHeight });
        }
        onLoad?.(e);
      }}
      className={clsx(className, blocked && styles.blocked)}
      title={remote ? "Remote images are not loaded" : rest.title}
    />
  );
}

/** Font-only changes must also render Markdown: DishUI's palette snapshot compares colours. */
function subscribeUiFont(onChange: () => void): () => void {
  const observer = new MutationObserver(onChange);
  observer.observe(document.documentElement, {
    attributes: true,
    attributeFilter: ["style", "class", "data-theme", "data-color-theme", "data-plugin-theme"],
  });
  observer.observe(document.head, { childList: true, subtree: true, characterData: true, attributes: true });
  return () => observer.disconnect();
}

const uiFontSnapshot = () => getComputedStyle(document.documentElement).getPropertyValue("--font-ui").trim();
const serverUiFontSnapshot = () => "";

type MarkdownContentProps = Pick<
  ComponentProps<typeof Markdown>,
  | "className"
  | "maxWidth"
  | "sanitize"
  | "urlTransform"
  | "codeRenderer"
  | "sourcePos"
  | "codeTheme"
  | "mermaidTheme"
  | "breaks"
  | "enableWikiLinks"
  | "resolveWikiLink"
  | "onWikiLinkClick"
  | "onWikiLinkHover"
> & {
  documentation?: boolean;
  path?: string;
  text: string;
};

/** Shared host policy for document previews and documentation popups. */
export const MarkdownContent = memo(function MarkdownContent({
  path,
  text,
  documentation,
  className,
  sanitize = SANITIZE,
  urlTransform = previewUrl,
  ...props
}: MarkdownContentProps) {
  // Re-render on UI font changes; DishUI resolves the actual container family and awaits fontsLoaded.
  useSyncExternalStore(subscribeUiFont, uiFontSnapshot, serverUiFontSnapshot);
  const components = useMemo(() => ({ img: (props: ImgProps) => <PreviewImage {...props} path={path} /> }), [path]);
  return (
    <Markdown
      content={text}
      {...props}
      localResourcesOnly
      className={clsx(styles.content, className, documentation && styles.documentation)}
      sanitize={sanitize}
      components={components}
      urlTransform={urlTransform}
      mermaidFontsReady={fontsLoaded}
      mermaidDecorate={attachDiagramTools}
    />
  );
});

/** The rendered document of `path`; independent of editor scroll updates. */
export const MarkdownBody = memo(function MarkdownBody({ path, text }: { path: string; text: string }) {
  const maxWidth = useMarkdownLayout((s) => s.maxWidth);
  const breaks = useMarkdownSoftLineBreaks() === "break";
  return (
    <MarkdownContent
      path={path}
      text={text}
      className={styles.body}
      maxWidth={maxWidth ?? undefined}
      breaks={breaks}
      sourcePos
    />
  );
});
