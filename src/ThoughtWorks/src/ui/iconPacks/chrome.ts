export default import.meta.glob<string>(
  [
    "../expui/general/**/*.svg",
    "../expui/actions/**/*.svg",
    "../expui/toolwindows/**/*.svg",
    "../expui/inline/**/*.svg",
    "../expui/status/**/*.svg",
    "../expui/ide/**/*.svg",
    "../expui/meetNewUi/**/*.svg",
    "../expui/windows/**/*.svg",
  ],
  { query: "?raw", import: "default", eager: true },
);
