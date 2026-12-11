export default import.meta.glob<string>(
  [
    "../thoughtworks/agents/**/*.svg",
    "../thoughtworks/browsers/**/*.svg",
    "../thoughtworks/database/**/*.svg",
    "../thoughtworks/general/**/*.svg",
    "../thoughtworks/inline/**/*.svg",
    "../thoughtworks/python/**/*.svg",
    "../thoughtworks/toolwindows/**/*.svg",
    "../openidea/agents/**/*.svg",
    "../openidea/database/**/*.svg",
    "../openidea/general/**/*.svg",
  ],
  { query: "?raw", import: "default", eager: true },
);
