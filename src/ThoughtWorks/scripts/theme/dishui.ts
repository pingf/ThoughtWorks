import { readFile, realpath } from "node:fs/promises";
import { resolve } from "node:path";
import { normalizePath, type Plugin } from "vite";

const MODULE_ID = "virtual:dishui-themes";
const RESOLVED_ID = `\0${MODULE_ID}`;

const REQUIRED_COLORS = [
  "base-100",
  "base-200",
  "base-300",
  "base-content",
  ...["primary", "secondary", "accent", "neutral", "info", "success", "warning", "error"].flatMap((role) => [
    role,
    `${role}-content`,
  ]),
].map((role) => `--color-${role}`);

/** Detach emitted palettes from inherited semantic aliases before the app maps
 * --dishui-* back to them. Missing/recursive references must fail the build,
 * rather than silently invalidating both sides of the browser's token graph. */
function selfContainedColors(name: string, colors: Map<string, string>): Map<string, string> {
  const resolved = new Map<string, string>();
  const visiting = new Set<string>();
  const resolveColor = (key: string): string => {
    const cached = resolved.get(key);
    if (cached !== undefined) return cached;
    const value = colors.get(key);
    if (value === undefined) throw new Error(`DishUI theme ${name}: missing palette token ${key}.`);
    if (visiting.has(key)) throw new Error(`DishUI theme ${name}: cyclic palette token ${key}.`);
    visiting.add(key);
    const concrete = value.replace(/var\(\s*(--[\w-]+)\s*\)/g, (_match, reference: string) => resolveColor(reference));
    if (/var\s*\(/.test(concrete)) {
      throw new Error(`DishUI theme ${name}: unresolved palette value for ${key}: ${concrete}`);
    }
    visiting.delete(key);
    resolved.set(key, concrete);
    return concrete;
  };
  for (const key of REQUIRED_COLORS) resolveColor(key);
  return new Map(Array.from(colors.keys(), (key) => [key, resolveColor(key)]));
}

const THEME_LABELS: Readonly<Record<string, string>> = {
  light: "DishUI · Light",
  dark: "DishUI · Dark",
  scale: "DishUI · Scale Paper",
  "scale-dark": "DishUI · Scale Dark",
  cupcake: "DishUI · Cupcake",
  retro: "DishUI · Retro",
  cyberpunk: "DishUI · Cyberpunk",
  "cyber-amber": "DishUI · Cyber Amber",
  "cyber-cyan": "DishUI · Cyber Cyan",
  "cyber-green": "DishUI · Cyber Green",
  halloween: "DishUI · Halloween",
  forest: "DishUI · Forest",
  black: "DishUI · Black",
  ghibli: "DishUI · Ghibli",
  jukebox: "DishUI · Jukebox",
  cursor: "DishUI · Cursor",
  matrix: "DishUI · Matrix",
  oceanblue: "DishUI · Ocean Blue",
  eyecare: "DishUI · Eye Care",
  pinkgirl: "DishUI · Pink Girl",
  mintgirl: "DishUI · Mint Girl",
  wuxing: "DishUI · WuXing",
};

const FEATURED_ORDER = ["light", "dark", "scale", "scale-dark"] as const;

function formatThemeLabel(name: string): string {
  return (
    THEME_LABELS[name] ??
    `DishUI · ${name
      .split("-")
      .map((part) => part.charAt(0).toUpperCase() + part.slice(1))
      .join(" ")}`
  );
}

/** Read the installed distribution in source order, including DishUI's overrides
 * of daisyUI palettes. Only copy colours: --border is a width in DishUI, but a
 * colour in the IDE. Component styles and the CSS parser stay out of the client.
 */
function readThemes(css: string) {
  const themes = new Map<string, { kind: "light" | "dark"; colors: Map<string, string> }>();
  for (const block of css.matchAll(/([^{}]+)\{([^{}]*)\}/g)) {
    const [, selector = "", body = ""] = block;
    if (!/--color-base-100\s*:/.test(body)) continue;
    const kind = body.match(/(?:^|;)\s*color-scheme:\s*(light|dark)\s*(?:;|$)/)?.[1];
    if (kind !== "light" && kind !== "dark") continue;
    for (const match of selector.matchAll(/\[data-theme=["']?([a-z][a-z0-9-]*)["']?\]/g)) {
      const name = match[1]!;
      const theme = themes.get(name) ?? { kind, colors: new Map<string, string>() };
      theme.kind = kind;
      for (const token of body.matchAll(/(--color-[\w-]+)\s*:\s*([^;{}]+)/g)) {
        theme.colors.set(token[1]!, token[2]!.trim());
      }
      themes.set(name, theme);
    }
  }
  if (!themes.size) throw new Error("No DishUI colour themes found in the installed dishui/css distribution.");
  const ordered = [
    ...FEATURED_ORDER.filter((name) => themes.has(name)),
    ...Array.from(themes.keys()).filter((name) => !(FEATURED_ORDER as readonly string[]).includes(name)),
  ];
  return ordered.map((name) => {
    const theme = themes.get(name)!;
    return {
      id: `dishui-${name}`,
      label: formatThemeLabel(name),
      kind: theme.kind,
      declarations: Array.from(selfContainedColors(name, theme.colors), ([key, value]) => `${key}: ${value};`).join("\n"),
    };
  });
}

export function dishuiThemesPlugin(): Plugin {
  let root: string;
  let cssFile: string | undefined;
  return {
    name: "thoughtworks-dishui-themes",
    configResolved(config) {
      root = config.root;
    },
    resolveId(id) {
      if (id === MODULE_ID) return RESOLVED_ID;
    },
    async load(id) {
      if (id !== RESOLVED_ID) return;
      // Resolve package exports through Vite, so registry installs and linked
      // distributions use the same CSS entry as the application's stylesheet.
      const entry = await this.resolve("dishui/css", resolve(root, "index.html"), { skipSelf: true });
      if (!entry || entry.external) this.error("Cannot resolve the installed dishui/css distribution.");
      cssFile = normalizePath(await realpath(entry.id));
      this.addWatchFile(cssFile);
      const themes = readThemes(await readFile(cssFile, "utf8"));
      return `export default ${JSON.stringify(themes)};`;
    },
    handleHotUpdate(context) {
      if (normalizePath(context.file) !== cssFile) return;
      const module = context.server.moduleGraph.getModuleById(RESOLVED_ID);
      if (module) return [...new Set([...context.modules, module])];
    },
  };
}
