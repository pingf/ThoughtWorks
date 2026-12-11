/**
 * Builds the DishUI Flowchart custom editor page into ../web (built by plugins/build.sh).
 * Relative URLs throughout: the IDE serves the page from the plugin package
 * under its own `thoughtworks-plugin` URL scheme.
 */
import path from "node:path";
import react from "@vitejs/plugin-react";
import { defineConfig } from "vitest/config";

export default defineConfig({
  base: "./",
  plugins: [react()],
  resolve: {
    dedupe: [
      "react",
      "react-dom",
      "pixi.js",
      "@codemirror/state",
      "@codemirror/view",
      "@codemirror/language",
      "@codemirror/autocomplete",
      "@codemirror/commands",
      "@codemirror/search",
      "@codemirror/lint",
      "@codemirror/language-data",
      "@lezer/highlight",
    ],
  },
  build: {
    outDir: path.resolve(import.meta.dirname, "../web"),
    emptyOutDir: true,
    target: "es2022",
    sourcemap: false,
    chunkSizeWarningLimit: 4096,
  },
});
