export default import.meta.glob<string>(
  [
    "../expui/build/**/*.svg",
    "../expui/docker/**/*.svg",
    "../expui/externalSystem/**/*.svg",
    "../expui/flutter/**/*.svg",
    "../expui/gradle/**/*.svg",
    "../expui/maven/**/*.svg",
    "../expui/image/**/*.svg",
  ],
  { query: "?raw", import: "default", eager: true },
);
