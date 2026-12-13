// @vitest-environment node
/**
 * `*.module.css` imports are typed as an open index signature, so `styles.typo` compiles and is
 * `undefined` at runtime: the element silently loses its styling. This lists every `styles.x`
 * (and `styles["x"]`) whose class the imported module does not define.
 *
 * Dynamic access (`styles[kind]`) is not checked.
 */
import { readdirSync, readFileSync } from "node:fs";
import { dirname, join, relative, resolve } from "node:path";
import { expect, it } from "vitest";

const SRC = resolve(import.meta.dirname, "..");

function walk(dir: string, predicate: (name: string) => boolean): string[] {
  return readdirSync(dir, { withFileTypes: true }).flatMap((e) => {
    const path = join(dir, e.name);
    if (e.isDirectory()) return walk(path, predicate);
    return predicate(e.name) ? [path] : [];
  });
}

function sources(dir: string): string[] {
  return walk(dir, (name) => /\.tsx?$/.test(name) && !/\.test\.tsx?$/.test(name));
}

function cssModules(dir: string): string[] {
  return walk(dir, (name) => name.endsWith(".module.css"));
}

function resolveCssSpec(fromFile: string, spec: string): string {
  return spec.startsWith("@/") ? join(SRC, spec.slice(2)) : resolve(dirname(fromFile), spec);
}

/**
 * Pre-existing legacy `src/ui/*.module.css` files left over after host UI migration to `dishui/host`
 * that are still referenced exclusively by tests:
 * - Feedback: only imported by `features/agents/{automations,unread}.test.tsx`
 * - SourcePreview: only read by path in `editor/core/fileTextViews.test.tsx`
 */
const KNOWN_LEGACY_ORPHAN_CSS_MODULES = new Set([
  "ui/Feedback.module.css",
  "ui/SourcePreview.module.css",
]);

const definedCache = new Map<string, Set<string>>();

/** Every class name that appears in a selector (`:global(.x)` included, which only under-reports). */
function definedClasses(cssPath: string): Set<string> {
  let classes = definedCache.get(cssPath);
  if (!classes) {
    const css = readFileSync(cssPath, "utf8").replace(/\/\*[\s\S]*?\*\//g, "");
    classes = new Set();
    for (const prelude of css.matchAll(/([^{}]+)\{/g)) {
      for (const m of prelude[1]!.matchAll(/\.(-?[A-Za-z_][\w-]*)/g)) classes.add(m[1]!);
    }
    definedCache.set(cssPath, classes);
  }
  return classes;
}

it("every class read from a CSS module is defined in it", () => {
  const missing: string[] = [];
  for (const path of sources(SRC)) {
    const text = readFileSync(path, "utf8");
    for (const imp of text.matchAll(/import\s+(\w+)\s+from\s+["']([^"']+\.module\.css)["']/g)) {
      const [, name, spec] = imp as unknown as [string, string, string];
      if (spec.includes("$")) continue; // a file template's placeholder, not a module
      const cssPath = resolveCssSpec(path, spec);
      const defined = definedClasses(cssPath);
      const access = new RegExp(`(?<![\\w./])${name}(?:\\.([A-Za-z_]\\w*)|\\[\\s*["']([\\w-]+)["']\\s*\\])`, "g");
      for (const m of text.matchAll(access)) {
        const cls = (m[1] ?? m[2])!;
        if (!defined.has(cls)) {
          const line = text.slice(0, m.index).split("\n").length;
          missing.push(`${cls} at ${path.slice(SRC.length + 1)}:${line} (${spec})`);
        }
      }
    }
  }
  expect(missing).toEqual([]);
});

it("every CSS module under src/ is imported by at least one non-test source file", () => {
  const imported = new Set<string>();
  const importRe = /(?:from\s+|import\s*\(\s*|import\s+)["']([^"']+\.module\.css)["']/g;
  for (const path of sources(SRC)) {
    const text = readFileSync(path, "utf8");
    for (const m of text.matchAll(importRe)) {
      const spec = m[1]!;
      if (spec.includes("$")) continue;
      imported.add(resolveCssSpec(path, spec));
    }
  }
  // Modules shared only through CSS `composes: x from "…"` (e.g. styles/BackgroundImage.module.css).
  const composesRe = /composes:[^;]*?\sfrom\s+["']([^"']+\.module\.css)["']/g;
  for (const path of cssModules(SRC)) {
    for (const m of readFileSync(path, "utf8").matchAll(composesRe)) imported.add(resolveCssSpec(path, m[1]!));
  }

  const allCss = cssModules(SRC);
  const allCssRel = new Set(allCss.map((p) => relative(SRC, p).replaceAll("\\", "/")));
  const orphans: string[] = [];
  for (const cssPath of allCss) {
    const rel = relative(SRC, cssPath).replaceAll("\\", "/");
    if (!imported.has(cssPath) && !KNOWN_LEGACY_ORPHAN_CSS_MODULES.has(rel)) {
      orphans.push(rel);
    }
  }
  expect(orphans).toEqual([]);

  const staleAllowlist = [...KNOWN_LEGACY_ORPHAN_CSS_MODULES].filter(
    (rel) => !allCssRel.has(rel) || imported.has(join(SRC, rel)),
  );
  expect(staleAllowlist).toEqual([]);
});
