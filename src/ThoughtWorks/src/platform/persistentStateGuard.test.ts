import { readFileSync, readdirSync } from "node:fs";
import { describe, expect, it } from "vitest";
import { join } from "node:path";

describe("persistent state boundary", () => {
  it("keeps browser storage access inside the one-time importer and boot mirror adapter", () => {
    const offenders = readdirSync("src", { recursive: true, encoding: "utf8" })
      .map((path) => join("src", path).replace(/\\/g, "/"))
      .filter(
        (path) =>
          /\.[cm]?[jt]sx?$/.test(path) &&
          !/\.(test|spec)\.[cm]?[jt]sx?$/.test(path) &&
          !path.includes("/test/") &&
          !path.endsWith("/persistentState.ts"),
      )
      .map((path) => [path, readFileSync(path, "utf8")] as const)
      .filter(([, source]) => /\blocalStorage\b|(?:add|remove)EventListener\(\s*["']storage["']/.test(source))
      .map(([path]) => path);
    expect(offenders).toEqual([]);
  });

  it("allows only theme and plugin theme as synchronous boot mirrors", () => {
    const boot = readFileSync("public/boot.js", "utf8");
    expect([...boot.matchAll(/localStorage\.getItem\(["']([^"']+)["']/g)].map((match) => match[1]).sort()).toEqual([
      "thoughtworks.pluginTheme",
      "thoughtworks.theme",
    ]);
    expect(boot).not.toMatch(/localStorage\.(?:setItem|removeItem|clear)/);
  });
});
