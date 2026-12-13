/// <reference types="vitest/config" />
import { build as viteBuild, defineConfig, searchForWorkspaceRoot, type Plugin } from "vite";
import react from "@vitejs/plugin-react";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { existsSync, realpathSync } from "node:fs";
import { createRequire } from "node:module";
import process from "node:process";
import { dishuiThemesPlugin } from "./scripts/theme/dishui.ts";

const require = createRequire(import.meta.url);
const katexEsmEntry = require.resolve("katex/dist/katex.mjs");
const elkBundledEntry = require.resolve("elkjs/lib/elk.bundled.js");

const host = process.env.TAURI_DEV_HOST;
const webServer = process.env.OPENIDEA_WEB_SERVER;
// The linked dishui resolves to its real path outside this project; its assets (e.g. KaTeX fonts)
// are only served in dev when that directory is allowed.
const dishuiRoot = realpathSync(fileURLToPath(new URL("../../references_can_update/dishui", import.meta.url)));

const VIRTUAL_MDX_GUEST = "virtual:mdx-guest-bundle";
const RESOLVED_MDX_GUEST = `\0${VIRTUAL_MDX_GUEST}`;

function mdxGuestBundlePlugin(): Plugin {
  let cachedBundlePromise: Promise<string> | null = null;
  const guestDir = path.resolve(import.meta.dirname, "src/features/viewers/markdown");
  const guestEntry = path.join(guestDir, "mdxGuest.tsx");

  const buildGuestIife = () => {
    if (!cachedBundlePromise) {
      cachedBundlePromise = viteBuild({
        configFile: false,
        mode: "production",
        logLevel: "silent",
        oxc: {
          jsx: {
            runtime: "automatic",
            development: false,
          },
        },
        define: {
          "process.env.NODE_ENV": JSON.stringify("production"),
        },
        build: {
          write: false,
          target: "safari15.4",
          minify: "oxc",
          sourcemap: false,
          lib: {
            entry: guestEntry,
            name: "__OpenIdeaMdxGuest",
            formats: ["iife"],
            fileName: () => "mdx-guest.js",
          },
        },
      }).then((output) => {
        const roll = Array.isArray(output) ? output[0] : output;
        if (!roll || !("output" in roll)) {
          throw new Error("Failed to bundle mdxGuest.tsx");
        }
        const chunk = roll.output.find((item) => item.type === "chunk");
        if (!chunk) throw new Error("No JS chunk produced for mdxGuest.tsx");
        return `window.__OPENIDEA_MDX_SANDBOX__ = true;\n${chunk.code}`;
      });
    }
    return cachedBundlePromise;
  };

  return {
    name: "openidea:mdx-guest-bundle",
    resolveId(id) {
      if (id === VIRTUAL_MDX_GUEST) return RESOLVED_MDX_GUEST;
      return null;
    },
    handleHotUpdate(ctx) {
      if (ctx.file.startsWith(`${guestDir}${path.sep}`) || ctx.file === guestEntry) {
        cachedBundlePromise = null;
      }
    },
    async load(id) {
      if (id !== RESOLVED_MDX_GUEST) return null;
      const code = await buildGuestIife();
      return `export default ${JSON.stringify(code)};`;
    },
  };
}

/**
 * Unifies dual-format (CJS + ESM) transitive packages such as `acorn` so
 * Rolldown does not bundle both `acorn.js` (via `acorn-jsx`) and `acorn.mjs`
 * (via `micromark-util-events-to-acorn`) into the same chunk.
 */
function dedupeDualFormatPlugin(): Plugin {
  return {
    name: "openidea:dedupe-dual-format",
    enforce: "pre",
    async resolveId(source, importer, options) {
      if (source !== "acorn") return null;
      const resolved = await this.resolve(source, importer, { ...options, skipSelf: true });
      if (!resolved) return null;
      if (/[\\/]acorn[\\/]dist[\\/]acorn\.js$/.test(resolved.id)) {
        const esmId = resolved.id.replace(/\.js$/, ".mjs");
        if (existsSync(esmId)) return { ...resolved, id: esmId };
      }
      return resolved;
    },
  };
}

export default defineConfig(() => ({
  // Relative asset URLs keep both desktop bundles and reverse-proxied web deployments subpath-agnostic.
  base: "./",
  // WebKit needs the phone viewport before it paints the splash or measures the safe areas.
  define: {
    "import.meta.env.VITE_VIEWPORT": JSON.stringify(
      process.env.VITE_OPENIDEA_PHONE
        ? "width=device-width, initial-scale=1, maximum-scale=1, user-scalable=no, viewport-fit=cover"
        : "width=device-width, initial-scale=1.0",
    ),
  },
  plugins: [dedupeDualFormatPlugin(), dishuiThemesPlugin(), react(), mdxGuestBundlePlugin()],
  resolve: {
    // dishui is linked from references_can_update/dishui: its own node_modules must not
    // supply a second React, CodeMirror, KaTeX, or ELK copy.
    dedupe: [
      "react",
      "react-dom",
      "@codemirror/state",
      "@codemirror/view",
      "@codemirror/language",
      "@codemirror/autocomplete",
      "@codemirror/commands",
      "@codemirror/search",
      "@codemirror/lint",
      "@codemirror/language-data",
      "@lezer/common",
      "@lezer/highlight",
      "@lezer/lr",
      "katex",
      "elkjs",
      "acorn",
      "mdast-util-from-markdown",
      "mdast-util-to-markdown",
    ],
    alias: [
      { find: "@", replacement: fileURLToPath(new URL("./src", import.meta.url)) },
      // Unify KaTeX across DishUI (CJS/ESM 0.16 & 0.18) and ThoughtWorks (ESM 0.19) to a single ESM copy.
      { find: /^katex$/, replacement: katexEsmEntry },
      // Unify ELK across DishUI's mermaid elk adapter and ThoughtWorks's database diagram layout.
      { find: /^elkjs\/lib\/elk\.bundled\.js$/, replacement: elkBundledEntry },
      // `invoke` with remote-development routing (src/platform/tauriCore.ts).
      {
        find: /^@tauri-apps\/api\/core$/,
        replacement: fileURLToPath(new URL("./src/platform/tauriCore.ts", import.meta.url)),
      },
    ],
  },
  // Tauri: keep Rust errors visible, fixed port, don't watch the backend.
  clearScreen: false,
  server: {
    port: 1420,
    strictPort: true,
    host: host || false,
    hmr: host ? { protocol: "ws", host } : undefined,
    ...(webServer
      ? {
          proxy: {
            "/api": {
              target: webServer,
              ws: true,
            },
          },
        }
      : {}),
    watch: {
      ignored: [
        "**/src-tauri/**",
        "**/crates/**",
        "**/target/**",
        // The packages' sources and builds (not `src/features/plugins`).
        `${fileURLToPath(new URL("./plugins", import.meta.url))}/**`,
      ],
    },
    fs: { allow: [searchForWorkspaceRoot(process.cwd()), dishuiRoot] },
  },
  // The app's own entry only: plugins' web pages (`plugins/**/web-src`) are
  // separate projects with their own dependencies, never part of this bundle.
  optimizeDeps: { entries: ["index.html"] },
  build: {
    target: "safari15.4",
    // Never bundle .js.map files into production DMG/installer binaries unless explicitly requested.
    sourcemap: process.env.TAURI_SOURCEMAP === "1",
    // Desktop app assets load from local disk; individual lazy vendor/i18n chunks (e.g. elkjs,
    // icon sprites, locale dicts) can legitimately exceed Vite's default 500 kB web threshold.
    chunkSizeWarningLimit: 1600,
    rolldownOptions: {
      onwarn(warning, defaultHandler) {
        // @mdx-js/mdx and hast-util-to-estree intentionally include bare `''` statements after
        // JSDoc @typedef blocks as a VS Code workaround; Rolldown flags them as unknown directives.
        if (
          warning.code === "MODULE_LEVEL_DIRECTIVE" &&
          warning.message.includes('directive ""') &&
          (warning.id ?? warning.loc?.file ?? warning.message).includes("node_modules")
        ) {
          return;
        }
        defaultHandler(warning);
      },
      output: {
        // Hash-only output filenames avoid leaking internal feature/component names in dist/.
        entryFileNames: "assets/[hash].js",
        chunkFileNames: "assets/[hash].js",
        assetFileNames: "assets/[hash][extname]",
        codeSplitting: {
          includeDependenciesRecursively: false,
          groups: [
            {
              name: "vendor-katex",
              test: /node_modules[/\\]katex[/\\]/,
              priority: 20,
            },
            {
              name: "vendor-elk",
              test: /node_modules[/\\]elkjs[/\\]/,
              priority: 20,
            },
            {
              name: "vendor-syntax-highlight",
              test: /node_modules[/\\](?:refractor|prismjs|react-syntax-highlighter)[/\\]/,
              priority: 20,
            },
          ],
        },
      },
    },
  },
  test: {
    pool: "threads",
    environment: "jsdom",
    globals: false,
    setupFiles: ["./src/test/setup.ts"],
    include: ["src/**/*.test.{ts,tsx}", "perf/**/*.test.ts", "evals/**/*.test.ts", "scripts/**/*.test.ts"],
  },
}));
