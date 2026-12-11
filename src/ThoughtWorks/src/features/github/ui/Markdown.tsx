/**
 * A GitHub body: Markdown (`body` of descriptions, comments, reviews) or GitHub's HTML
 * (`dismissalMessageHTML`), rendered by the shared DishUI Markdown pipeline
 * with the application's HTML sanitization policy. Web links open in the browser.
 */
import clsx from "clsx";
import { lazyComponent } from "@/ui";
import { T } from "@/platform/i18n/T";
import { openInBrowser } from "../data/local";
import styles from "./ui.module.css";

const MarkdownContent = lazyComponent(() =>
  import("@/features/viewers/markdown/preview").then((m) => m.MarkdownContent),
);

export interface MarkdownProps {
  /** Markdown, or HTML (Markdown passes HTML through). */
  text: string;
  /** Shown in grey italics for an empty body ("No description provided"); nothing when unset. */
  emptyText?: string;
  className?: string;
}

export function Markdown({ text, emptyText, className }: MarkdownProps) {
  if (!text.trim())
    return emptyText ? (
      <div className={clsx(styles.markdownEmpty, className)}>
        <T>{emptyText}</T>
      </div>
    ) : null;
  return (
    <div
      className={clsx(styles.markdown, className)}
      onClick={(e) => {
        const a = (e.target as HTMLElement).closest("a");
        if (!a) return;
        // Other links (relative ones in a pull request's text) must not navigate the app's page.
        e.preventDefault();
        const href = a.getAttribute("href") ?? "";
        if (/^https?:/i.test(href)) void openInBrowser(href);
      }}
    >
      <MarkdownContent text={text} documentation />
    </div>
  );
}
