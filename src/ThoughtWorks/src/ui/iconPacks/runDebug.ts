export default import.meta.glob<string>(
  [
    "../expui/run/**/*.svg",
    "../expui/runConfigurations/**/*.svg",
    "../expui/debugger/**/*.svg",
    "../expui/breakpoints/**/*.svg",
    "../expui/gutter/**/*.svg",
    "../thoughtworks/debugger/**/*.svg",
    "../thoughtworks/gutter/**/*.svg",
    "../thoughtworks/runConfigurations/**/*.svg",
    "../openidea/debugger/**/*.svg",
    "../openidea/gutter/**/*.svg",
  ],
  { query: "?raw", import: "default", eager: true },
);
