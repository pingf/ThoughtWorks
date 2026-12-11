import { useEffect, useMemo, useRef, useState } from "react";
import { Popup, TOOLTIP_DELAY } from "dishui/host";
import type { WikiConnection, WikiPage, WikiPageSummary } from "@/bindings";
import { call, commands } from "@/platform/ipc";
import { tx } from "@/platform/i18n";
import { lazyComponent } from "@/ui";
import { anchorIds } from "@/features/viewers/markdown/render";
import styles from "./Knowledge.module.css";

const MarkdownContent = lazyComponent(() =>
  import("@/features/viewers/markdown/preview").then((m) => m.MarkdownContent),
);

export function WikiPreview({
  space,
  page,
  pages,
  text,
  outgoing,
  anchor,
  onOpen,
}: {
  space: string;
  page: WikiPage | null;
  pages: WikiPageSummary[];
  text: string;
  outgoing?: WikiConnection[];
  anchor?: string;
  onOpen: (target: string, anchor?: string) => void;
}) {
  const root = useRef<HTMLDivElement>(null);
  const hoverAnchor = useRef<HTMLAnchorElement | null>(null);
  const hideTimer = useRef<ReturnType<typeof setTimeout> | undefined>(undefined);
  const [target, setTarget] = useState<string | null>(null);
  const [hover, setHover] = useState<{ space: string; target: string; page: WikiPage | null; error?: string } | null>(
    null,
  );
  const known = useMemo(() => new Map(outgoing?.map((link) => [link.target, link])), [outgoing]);
  const indexed = useMemo(() => {
    const names = new Map<string, WikiPageSummary>();
    for (const entry of pages) {
      names.set(entry.slug, entry);
      names.set(entry.title, entry);
    }
    return names;
  }, [pages]);
  useEffect(() => () => clearTimeout(hideTimer.current), []);
  const hideLater = () => {
    clearTimeout(hideTimer.current);
    hideTimer.current = setTimeout(() => setTarget(null), 120);
  };
  useEffect(() => {
    if (!target) return;
    let active = true;
    const timer = setTimeout(() => {
      void call(commands.wikiPage(space, target)).then(
        (page) => {
          if (active) setHover({ space, target, page });
        },
        (error: unknown) => {
          if (active) setHover({ space, target, page: null, error: String(error) });
        },
      );
    }, TOOLTIP_DELAY);
    return () => {
      active = false;
      clearTimeout(timer);
    };
  }, [space, target, outgoing]);
  useEffect(() => {
    if (!anchor) return;
    const frame = requestAnimationFrame(() => {
      for (const id of anchorIds(anchor)) {
        const heading = root.current?.querySelector<HTMLElement>(`#${CSS.escape(id)}`);
        if (heading) {
          heading.scrollIntoView({ block: "nearest" });
          break;
        }
      }
    });
    return () => cancelAnimationFrame(frame);
  }, [anchor, text]);
  const currentHover = hover?.space === space && hover.target === target ? hover : null;
  return (
    <div ref={root}>
      <MarkdownContent
        text={text}
        enableWikiLinks
        resolveWikiLink={(target) => {
          if (!target) return { href: "", resolved: true };
          const link = known.get(target);
          if (link)
            return { href: `/wiki/${encodeURIComponent(link.pageId)}`, title: link.title, resolved: !link.unresolved };
          const entry = indexed.get(target) ?? (target === page?.title || target === page?.slug ? page : null);
          if (entry) return { href: `/wiki/${encodeURIComponent(entry.id)}`, title: entry.title, resolved: true };
          if (currentHover?.target === target && !currentHover.error) {
            return currentHover.page ? { title: currentHover.page.title, resolved: true } : undefined;
          }
          // Unsaved links may use aliases absent from the index; resolve on hover or open.
          return { resolved: true };
        }}
        onWikiLinkClick={(link, event) => {
          event.preventDefault();
          setTarget(null);
          onOpen(link.target, link.anchor);
        }}
        onWikiLinkHover={(link, event) => {
          if (!link?.target) {
            hideLater();
            return;
          }
          clearTimeout(hideTimer.current);
          hoverAnchor.current = event.currentTarget;
          setTarget(link.target);
        }}
      />
      <Popup
        open={!!target}
        anchor={hoverAnchor}
        placement="bottom-start"
        offset={6}
        autoFocus={false}
        restoreFocus={false}
        role="tooltip"
        aria-label={tx("Wiki page preview")}
        onClose={() => setTarget(null)}
        className={styles.linkPreview}
      >
        <div onPointerEnter={() => clearTimeout(hideTimer.current)} onPointerLeave={hideLater}>
          {!currentHover ? (
            tx("Loading page preview…")
          ) : currentHover.error ? (
            <span>
              {tx("Could not load page preview")}: {currentHover.error}
            </span>
          ) : currentHover.page ? (
            <>
              <strong>{currentHover.page.title}</strong>
              <p>{currentHover.page.summary || currentHover.page.body.slice(0, 400)}</p>
            </>
          ) : (
            <p>{tx("This page has not been created. Open the link to start a draft.")}</p>
          )}
        </div>
      </Popup>
    </div>
  );
}
