export default import.meta.glob<string>(["../brands/*.svg", "../openidea/projects/**/*.svg"], {
  query: "?raw",
  import: "default",
  eager: true,
});
