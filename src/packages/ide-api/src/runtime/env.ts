export function isTauri(): boolean {
  const w = (globalThis as { window?: object }).window;
  return typeof w !== "undefined" && w !== null && "__TAURI_INTERNALS__" in w;
}
