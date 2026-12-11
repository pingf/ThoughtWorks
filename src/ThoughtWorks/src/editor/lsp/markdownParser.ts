/** DishUI documentation renderer, loaded on demand by `markdown.ts`. */
import { createElement, useEffect, useMemo, useState } from "react";
import { markdownSanitizeSchema, type SanitizeSchema } from "dishui/markdown";
import { MarkdownContent } from "@/features/viewers/markdown/preview";
import { previewUrl } from "@/features/viewers/markdown/render";
import { highlightTokens, type CodeToken } from "./markdown";

const SANITIZE: SanitizeSchema = {
  ...markdownSanitizeSchema,
  attributes: {
    ...markdownSanitizeSchema.attributes,
    code: [
      ["className", /^language-./, "cm-thoughtworks-docLink"],
      ...(markdownSanitizeSchema.attributes?.code ?? []).filter(
        (attribute) => (Array.isArray(attribute) ? attribute[0] : attribute) !== "className",
      ),
    ],
  },
  protocols: {
    ...markdownSanitizeSchema.protocols,
    href: [...(markdownSanitizeSchema.protocols?.href ?? []), "file", "jdt"],
    src: [...(markdownSanitizeSchema.protocols?.src ?? []), "file", "data"],
  },
};

function documentationUrl(url: string, key: string): string {
  if (key === "href" && /^jdt:/i.test(url)) return url;
  return previewUrl(url, key);
}

/** Unlabelled LSP fences inherit the editor grammar; named fences use DishUI. */
function FallbackCode({ code, language }: { code: string; language: string }) {
  const [highlight, setHighlight] = useState<{ code: string; language: string; tokens: CodeToken[] } | null>(null);
  useEffect(() => {
    let live = true;
    void highlightTokens(code, language).then((tokens) => {
      if (live) setHighlight({ code, language, tokens });
    });
    return () => {
      live = false;
    };
  }, [code, language]);
  const tokens = highlight?.code === code && highlight.language === language ? highlight.tokens : [];
  const children = tokens.flatMap((token, index) => [
    code.slice(tokens[index - 1]?.to ?? 0, token.from),
    createElement("span", { key: token.from, className: token.cls }, code.slice(token.from, token.to)),
  ]);
  children.push(code.slice(tokens.at(-1)?.to ?? 0));
  return createElement("pre", null, createElement("code", null, ...children));
}

export function DocumentationMarkdown({
  value,
  language,
  path,
}: {
  value: string;
  language: string | null;
  path?: string;
}) {
  const codeRenderer = useMemo(
    () =>
      language
        ? ({ code, language: explicit }: { code: string; language: string }) =>
            explicit ? undefined : createElement(FallbackCode, { code, language })
        : undefined,
    [language],
  );
  return createElement(MarkdownContent, {
    text: value,
    documentation: true,
    path,
    sanitize: SANITIZE,
    urlTransform: documentationUrl,
    codeRenderer,
  });
}
