export default import.meta.glob<string>(
  ["../expui/fileTypes/**/*.svg", "../thoughtworks/fileTypes/**/*.svg", "../openidea/fileTypes/**/*.svg"],
  { query: "?raw", import: "default", eager: true },
);
