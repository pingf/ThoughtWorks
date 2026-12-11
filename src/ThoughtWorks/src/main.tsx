import { bootstrapInitialPersistentState } from "./platform/persistentState";

await bootstrapInitialPersistentState();
// A static import would initialize feature stores before the asynchronous database
// snapshot arrives. This loading boundary guarantees synchronous cache reads at startup.
const [{ auxiliaryWindow }, { initWebRuntime }, { installCommonWindowBoot }] = await Promise.all([
  import("./platform/auxWindow"),
  import("./platform/webBridge"),
  import("./windowBoot"),
]);

await initWebRuntime();
await installCommonWindowBoot();

// Auxiliary windows (`settings-<parent>`, `comparison-<parent>-<n>`, `diff-<parent>-<n>`,
// `editor-<parent>-<n>`, `deployment-<parent>`, `new-project-<parent>`, `clone-<parent>`,
// `connect-<parent>`) load only their own module graph, without Workbench or CodeMirror
// when not needed.
const aux = auxiliaryWindow();

if (import.meta.env.VITE_OPENIDEA_PHONE) {
  // The phone app (`mobile/`): a client of a paired desktop.
  const { bootPhone } = await import("./phone/boot");
  bootPhone();
} else if (aux) {
  const { bootAuxiliaryWindow } = await import("./auxiliaryBoot");
  await bootAuxiliaryWindow(aux);
} else {
  const { bootWorkbenchWindow } = await import("./workbenchBoot");
  await bootWorkbenchWindow();
}
