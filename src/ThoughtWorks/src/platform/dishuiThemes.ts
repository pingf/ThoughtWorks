import themes from "virtual:dishui-themes";

export type DishuiThemeId = `dishui-${string}`;
export interface DishuiTheme {
  id: DishuiThemeId;
  label: string;
  kind: "light" | "dark";
  declarations: string;
}

/** Display names kept in `src/` so source-text catalogs (`locales/text/*.json`) track them. */
const DISHUI_THEME_LABELS: Readonly<Record<string, string>> = {
  "dishui-light": "DishUI · Light",
  "dishui-dark": "DishUI · Dark",
  "dishui-scale": "DishUI · Scale Paper",
  "dishui-scale-dark": "DishUI · Scale Dark",
  "dishui-cupcake": "DishUI · Cupcake",
  "dishui-retro": "DishUI · Retro",
  "dishui-cyberpunk": "DishUI · Cyberpunk",
  "dishui-cyber-amber": "DishUI · Cyber Amber",
  "dishui-cyber-cyan": "DishUI · Cyber Cyan",
  "dishui-cyber-green": "DishUI · Cyber Green",
  "dishui-halloween": "DishUI · Halloween",
  "dishui-forest": "DishUI · Forest",
  "dishui-black": "DishUI · Black",
  "dishui-ghibli": "DishUI · Ghibli",
  "dishui-jukebox": "DishUI · Jukebox",
  "dishui-cursor": "DishUI · Cursor",
  "dishui-matrix": "DishUI · Matrix",
  "dishui-oceanblue": "DishUI · Ocean Blue",
  "dishui-eyecare": "DishUI · Eye Care",
  "dishui-pinkgirl": "DishUI · Pink Girl",
  "dishui-mintgirl": "DishUI · Mint Girl",
  "dishui-wuxing": "DishUI · WuXing",
};

/** Extracted from the installed CSS by Vite; only palette data reaches the browser. */
export const DISHUI_THEMES: readonly DishuiTheme[] = themes.map((theme) => ({
  ...theme,
  label: DISHUI_THEME_LABELS[theme.id] ?? theme.label,
}));
export const DISHUI_THEME_CSS = DISHUI_THEMES.map(
  (theme) => `:root[data-color-theme="${theme.id}"] {\n${theme.declarations}\n}`,
).join("\n");

// Use the existing data-color-theme lifecycle, including boot.js, plugin themes,
// OS preferences and settings windows. No second theme store or observer is needed.
if (typeof document !== "undefined") {
  const id = "thoughtworks-dishui-themes";
  const sheet = document.getElementById(id) ?? document.createElement("style");
  sheet.id = id;
  sheet.textContent = DISHUI_THEME_CSS;
  if (!sheet.isConnected) document.head.appendChild(sheet);
}
