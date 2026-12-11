/** @vitest-environment node */
import { existsSync, mkdirSync, mkdtempSync, rmSync, symlinkSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join } from "node:path";
import { expect, it } from "vitest";
import { buildCatalog, proPluginIds } from "./gen-plugin-catalog.ts";
import { stageBundledPlugins } from "./tauri.ts";

it("excludes pro plugins from Tauri resources and the public plugin catalog", () => {
  const root = mkdtempSync(join(tmpdir(), "tw-bundle-test-"));
  const official = "thoughtworks.flow";
  const commercial = "thoughtworks.browser-pro";
  const otherPro = "private.example";
  function manifest(path: string, id: string) {
    const file = join(root, path, "plugin.toml");
    mkdirSync(dirname(file), { recursive: true });
    writeFileSync(file, `id = "${id}"\n`);
  }
  try {
    manifest("plugins/official/flow", official);
    manifest("plugins/pro/browser-pro", commercial);
    manifest("plugins/pro/example", otherPro);
    manifest(`src-tauri/resources/plugins/${commercial}`, commercial);
    manifest(`src-tauri/resources/plugins/${otherPro}`, otherPro);
    symlinkSync(join(root, "plugins/pro/browser-pro"), join(root, "plugins/official/alias"), "junction");

    stageBundledPlugins(root, [
      { src: "plugins/official/flow", id: official, include: ["plugin.toml"] },
      { src: "plugins/pro/browser-pro", id: commercial, include: ["plugin.toml"] },
      { src: "plugins/official/../pro/browser-pro", id: "escaped", include: ["plugin.toml"] },
      { src: "plugins/official/alias", id: "alias", include: ["plugin.toml"] },
    ]);
    expect(existsSync(join(root, "src-tauri/resources/plugins", official, "plugin.toml"))).toBe(true);
    for (const id of [commercial, otherPro, "escaped", "alias"]) {
      expect(existsSync(join(root, "src-tauri/resources/plugins", id))).toBe(false);
    }

    const catalog = buildCatalog(
      {
        publishers: [],
        plugins: [official, commercial, otherPro].map((id) => ({
          id,
          name: id,
          version: "0.1.0",
          description: "",
          publisher: id.split(".")[0]!,
        })),
      },
      proPluginIds(root),
    );
    expect(catalog.plugins.map((plugin) => plugin.id)).toEqual([official]);
  } finally {
    rmSync(root, { recursive: true, force: true });
  }
});
