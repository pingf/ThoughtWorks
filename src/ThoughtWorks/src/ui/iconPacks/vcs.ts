export default import.meta.glob<string>(
  [
    "../expui/vcs/**/*.svg",
    "../expui/diff/**/*.svg",
    "../expui/github/**/*.svg",
    "../thoughtworks/vcs/**/*.svg",
    "../openidea/vcs/**/*.svg",
  ],
  { query: "?raw", import: "default", eager: true },
);
