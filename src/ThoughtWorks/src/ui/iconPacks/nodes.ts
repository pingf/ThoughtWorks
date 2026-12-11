export default import.meta.glob<string>(
  [
    "../expui/nodes/**/*.svg",
    "../expui/kotlin/**/*.svg",
    "../expui/codeInsight/**/*.svg",
    "../expui/bookmarks/**/*.svg",
    "../expui/language/**/*.svg",
    "../expui/objectBrowser/**/*.svg",
    "../thoughtworks/nodes/**/*.svg",
  ],
  { query: "?raw", import: "default", eager: true },
);
