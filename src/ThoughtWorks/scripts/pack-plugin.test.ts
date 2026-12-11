/** @vitest-environment node */
import { mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { inflateRawSync } from "node:zlib";
import { describe, expect, it } from "vitest";
import {
  bumpPluginSemver,
  createMinimalZip,
  defaultPublisherForId,
  detectPackageExtension,
  isPublisherKey,
  parsePackArgs,
  resolveNextPluginVersion,
  resolvePluginLocation,
  syncPluginSourceVersion,
  withCargoPackageVersion,
  withPackageJsonVersion,
  withPackTargets,
  withPackVersion,
} from "./pack-plugin.ts";

const local = "aarch64-apple-darwin";
const other = "x86_64-pc-windows-msvc";
const supported = [local, other];

describe("Plugin pack arguments and helpers", () => {
  it("accepts a package signing seed and rejects base64url and PEM license keys", () => {
    const seed = Buffer.alloc(32, 251);
    expect(isPublisherKey(seed.toString("base64") + "\n")).toBe(true);
    expect(isPublisherKey(seed.toString("base64url"))).toBe(false);
    expect(isPublisherKey("public key: " + seed.toString("base64"))).toBe(false);
    expect(isPublisherKey("-----BEGIN PRIVATE KEY-----\nAA==\n-----END PRIVATE KEY-----")).toBe(false);
    expect(isPublisherKey(Buffer.alloc(31).toString("base64"))).toBe(false);
  });

  it("defaults to the local target and accepts explicit targets, all targets, development mode, and non-Pro plugins", () => {
    expect(parsePackArgs(["browser-pro"], supported)).toEqual({
      plugin: "browser-pro",
      dev: false,
      dist: false,
      target: undefined,
      allTargets: false,
      noIndex: false,
      unsigned: false,
      publisher: undefined,
      license: undefined,
      out: undefined,
      version: undefined,
    });
    expect(parsePackArgs(["--", "browser-pro", "--target", other], supported).target).toBe(other);
    expect(parsePackArgs(["browser-pro", "--all-targets"], supported).allTargets).toBe(true);
    expect(parsePackArgs(["--dev", "browser-pro"], supported).dev).toBe(true);
    expect(parsePackArgs(["--dist"], supported)).toEqual({
      plugin: "browser-pro",
      dev: false,
      dist: true,
      target: undefined,
      allTargets: false,
      noIndex: false,
      unsigned: false,
      publisher: undefined,
      license: undefined,
      out: undefined,
      version: undefined,
    });
    expect(
      parsePackArgs(
        ["--dist", "--", "--license", "studio.twlic", "--no-index", "--out", "release.zip", "--version", "1.2.3-beta.1"],
        supported,
      ),
    ).toEqual({
      plugin: "browser-pro",
      dev: false,
      dist: true,
      target: undefined,
      allTargets: false,
      noIndex: true,
      unsigned: false,
      publisher: undefined,
      license: "studio.twlic",
      out: "release.zip",
      version: "1.2.3-beta.1",
    });
    expect(parsePackArgs(["browser-pro", "--version", "0.2.0"], supported).version).toBe("0.2.0");
    expect(parsePackArgs(["browser-pro", "--version", "patch"], supported).version).toBe("patch");
    expect(parsePackArgs(["browser-pro", "--version", "minor"], supported).version).toBe("minor");
    expect(parsePackArgs(["browser-pro", "--version", "major"], supported).version).toBe("major");
    expect(parsePackArgs(["official/flow", "--unsigned"], [])).toEqual({
      plugin: "official/flow",
      dev: false,
      dist: false,
      target: undefined,
      allTargets: false,
      noIndex: false,
      unsigned: true,
      publisher: undefined,
      license: undefined,
      out: undefined,
      version: undefined,
    });
    expect(parsePackArgs(["--dist", "partner/envision/nova-http-server", "--publisher", "envision"], [])).toEqual({
      plugin: "partner/envision/nova-http-server",
      dev: false,
      dist: true,
      target: undefined,
      allTargets: false,
      noIndex: false,
      unsigned: false,
      publisher: "envision",
      license: undefined,
      out: undefined,
      version: undefined,
    });
  });

  it("rejects conflicting or unsupported arguments", () => {
    for (const args of [
      [],
      ["browser-pro", "extra"],
      ["browser-pro", "--target"],
      ["browser-pro", "--other"],
      ["browser-pro", "--target", "wasm32-wasip2"],
      ["browser-pro", "--target", local, "--target", other],
      ["browser-pro", "--target", local, "--all-targets"],
      ["--dev", "browser-pro", "--all-targets"],
      ["--dev", "browser-pro", "--target", local],
      ["--dev", "--dist", "browser-pro"],
      ["browser-pro", "--no-index"],
      ["browser-pro", "--license", "studio.twlic"],
      ["browser-pro", "--out", "bundle.zip"],
      ["--dist", "--license", "package-signing.key"],
      ["browser-pro", "--version", ""],
      ["browser-pro", "--version", "v1.0.0"],
      ["browser-pro", "--version", "1.0"],
      ["browser-pro", "--version", "1.0.0", "--version", "1.0.1"],
      ["official/flow", "--unsigned", "--publisher", "thoughtworks"],
      ["official/flow", "--publisher", "Bad Publisher"],
    ])
      expect(() => parsePackArgs(args, supported)).toThrow();

    expect(() => parsePackArgs(["official/flow", "--target", local], [])).toThrow();
    expect(() => parsePackArgs(["official/flow", "--all-targets"], [])).toThrow();
  });

  it("resolves pro, official, and nested partner plugins safely", () => {
    const root = mkdtempSync(join(tmpdir(), "tw-pack-test-"));
    try {
      for (const rel of ["pro/browser-pro", "official/flow", "partner/envision/nova-http-server"]) {
        mkdirSync(join(root, "plugins", rel), { recursive: true });
        writeFileSync(join(root, "plugins", rel, "plugin.toml"), 'id = "test.plugin"\nversion = "0.1.0"\n');
      }

      expect(resolvePluginLocation("browser-pro", root)).toMatchObject({
        relPath: "pro/browser-pro",
        tier: "pro",
      });
      expect(resolvePluginLocation("official/flow", root)).toMatchObject({
        relPath: "official/flow",
        tier: "official",
      });
      expect(resolvePluginLocation("flow", root)).toMatchObject({
        relPath: "official/flow",
        tier: "official",
      });
      expect(resolvePluginLocation("partner/envision/nova-http-server", root)).toMatchObject({
        relPath: "partner/envision/nova-http-server",
        tier: "partner",
      });
      expect(resolvePluginLocation("nova-http-server", root)).toMatchObject({
        relPath: "partner/envision/nova-http-server",
        tier: "partner",
      });
      expect(() => resolvePluginLocation("../outside", root)).toThrow();
      expect(() => resolvePluginLocation("non-existent", root)).toThrow();
    } finally {
      rmSync(root, { recursive: true, force: true });
    }
  });

  it("detects package extension and default publisher namespace from manifest", () => {
    expect(detectPackageExtension('engines.openidea = "^1.0"\n')).toBe("oiplugin");
    expect(detectPackageExtension('engines.thoughtworks = "^1.2"\n')).toBe("thoughtplugin");
    expect(detectPackageExtension('engines.openidea = "^1.0"\n[[contributes.sidecars]]\n')).toBe("thoughtplugin");
    expect(defaultPublisherForId("thoughtworks.flow")).toBe("thoughtworks");
    expect(defaultPublisherForId("envision.nova-http-server")).toBe("envision");
  });

  it("overrides only the manifest version line cleanly", () => {
    const manifest = `id = "thoughtworks.browser-pro"
name = "Browser Pro"
version = "0.1.0"
`;
    expect(withPackVersion(manifest, "0.2.0-rc.1")).toContain('version = "0.2.0-rc.1"');
    expect(withPackVersion(manifest, "0.2.0-rc.1")).not.toContain('version = "0.1.0"');
    expect(() => withPackVersion(manifest, "bad")).toThrow();
  });

  it("bumps semantic versions and resolves bump keywords", () => {
    expect(bumpPluginSemver("0.1.2", "patch")).toBe("0.1.3");
    expect(bumpPluginSemver("0.1.2", "minor")).toBe("0.2.0");
    expect(bumpPluginSemver("0.1.2", "major")).toBe("1.0.0");
    expect(bumpPluginSemver("0.2.0-beta.1", "patch")).toBe("0.2.1");
    expect(resolveNextPluginVersion("0.1.2", "patch")).toBe("0.1.3");
    expect(resolveNextPluginVersion("0.1.2", "0.3.0-rc.1")).toBe("0.3.0-rc.1");
    expect(() => resolveNextPluginVersion("0.1.2", "v0.2.0")).toThrow();
  });

  it("updates Cargo.toml [package] version and package.json top-level version without touching dependencies", () => {
    const cargo = `[package]
name = "tw-browser-agent"
version = "0.1.0"
edition = "2024"

[dependencies]
serde = { version = "1", features = ["derive"] }
`;
    const nextCargo = withCargoPackageVersion(cargo, "0.1.3");
    expect(nextCargo).toContain('version = "0.1.3"');
    expect(nextCargo).toContain('serde = { version = "1", features = ["derive"] }');
    expect(withCargoPackageVersion(nextCargo!, "0.1.3")).toBeNull();

    const pkg = `{
  "name": "thoughtworks-plugin-flow-web",
  "version": "0.1.0",
  "dependencies": {
    "react": "^19.1.0"
  }
}
`;
    const nextPkg = withPackageJsonVersion(pkg, "0.2.0");
    expect(nextPkg).toContain('"version": "0.2.0"');
    expect(nextPkg).toContain('"react": "^19.1.0"');
    expect(withPackageJsonVersion('{"name":"no-version"}\n', "0.2.0")).toBeNull();
  });

  it("persists plugin version across source manifests and rolls back on Cargo lock refresh failure", () => {
    const root = mkdtempSync(join(tmpdir(), "tw-pack-sync-"));
    try {
      mkdirSync(join(root, "agent"), { recursive: true });
      mkdirSync(join(root, "wasm"), { recursive: true });
      mkdirSync(join(root, "web-src"), { recursive: true });

      writeFileSync(join(root, "plugin.toml"), 'id = "thoughtworks.demo"\nversion = "0.1.0"\n');
      writeFileSync(join(root, "agent/Cargo.toml"), '[package]\nname = "demo-agent"\nversion = "0.1.0"\n');
      writeFileSync(join(root, "agent/Cargo.lock"), 'name = "demo-agent"\nversion = "0.1.0"\n');
      writeFileSync(join(root, "wasm/Cargo.toml"), '[package]\nname = "demo-wasm"\nversion = "0.1.0"\n');
      writeFileSync(join(root, "web-src/package.json"), '{\n  "name": "demo-web",\n  "version": "0.1.0"\n}\n');

      const refreshed: string[] = [];
      const touched = syncPluginSourceVersion(root, "0.1.3", (crateDir) => {
        refreshed.push(crateDir);
        writeFileSync(join(crateDir, "Cargo.lock"), 'name = "demo-agent"\nversion = "0.1.3"\n');
      });

      expect(touched).toEqual([
        "plugin.toml",
        "agent/Cargo.toml",
        "wasm/Cargo.toml",
        "web-src/package.json",
        "agent/Cargo.lock",
      ]);
      expect(refreshed).toEqual([join(root, "agent")]);
      expect(readFileSync(join(root, "plugin.toml"), "utf8")).toContain('version = "0.1.3"');
      expect(readFileSync(join(root, "agent/Cargo.toml"), "utf8")).toContain('version = "0.1.3"');
      expect(readFileSync(join(root, "wasm/Cargo.toml"), "utf8")).toContain('version = "0.1.3"');
      expect(readFileSync(join(root, "web-src/package.json"), "utf8")).toContain('"version": "0.1.3"');

      // Verify rollback when Cargo lock refresh fails
      expect(() =>
        syncPluginSourceVersion(root, "0.2.0", () => {
          throw new Error("simulated cargo update failure");
        }),
      ).toThrow("simulated cargo update failure");
      expect(readFileSync(join(root, "plugin.toml"), "utf8")).toContain('version = "0.1.3"');
      expect(readFileSync(join(root, "agent/Cargo.toml"), "utf8")).toContain('version = "0.1.3"');
      expect(readFileSync(join(root, "wasm/Cargo.toml"), "utf8")).toContain('version = "0.1.3"');
      expect(readFileSync(join(root, "web-src/package.json"), "utf8")).toContain('"version": "0.1.3"');
    } finally {
      rmSync(root, { recursive: true, force: true });
    }
  });

  it("only includes the selected target programs in a single-target package", () => {
    const manifest = `id = "thoughtworks.browser-pro"
[[contributes.sidecars]]
id = "agent"
program.${local} = "bin/${local}/tw-browser-agent"
program.${other} = "bin/${other}/tw-browser-agent.exe"
args = []
`;
    expect(withPackTargets(manifest, [local])).toContain(`program.${local}`);
    expect(withPackTargets(manifest, [local])).not.toContain(`program.${other}`);
    expect(withPackTargets(manifest, supported)).toBe(manifest);
  });

  it("creates a valid minimal zip choosing deflate for compressible data and store for incompressible data", () => {
    const compressible = Buffer.from('{"publisher":"thoughtworks"}\n'.repeat(40), "utf8");
    const incompressible = Buffer.from([0x1a, 0xf2, 0x89, 0x44, 0xcd, 0x07, 0x91, 0x5b]);
    const zip = createMinimalZip([
      { name: "bundle/marketplace-index.json", data: compressible },
      { name: "bundle/plugin.thoughtplugin", data: incompressible },
    ]);

    // Verify first local file header (DEFLATE = 8)
    expect(zip.readUInt32LE(0)).toBe(0x04034b50);
    const firstMethod = zip.readUInt16LE(8);
    const firstCompSize = zip.readUInt32LE(18);
    const firstNameLen = zip.readUInt16LE(26);
    expect(firstMethod).toBe(8);
    expect(firstCompSize).toBeLessThan(compressible.length);
    const firstDataOffset = 30 + firstNameLen;
    const inflated = inflateRawSync(zip.subarray(firstDataOffset, firstDataOffset + firstCompSize));
    expect(inflated.equals(compressible)).toBe(true);

    // Verify second local file header (STORE = 0)
    const secondOffset = firstDataOffset + firstCompSize;
    expect(zip.readUInt32LE(secondOffset)).toBe(0x04034b50);
    expect(zip.readUInt16LE(secondOffset + 8)).toBe(0);
    const secondCompSize = zip.readUInt32LE(secondOffset + 18);
    const secondNameLen = zip.readUInt16LE(secondOffset + 26);
    const secondDataOffset = secondOffset + 30 + secondNameLen;
    expect(zip.subarray(secondDataOffset, secondDataOffset + secondCompSize).equals(incompressible)).toBe(true);

    // Verify EOCD record
    expect(zip.readUInt32LE(zip.length - 22)).toBe(0x06054b50);
    expect(zip.readUInt16LE(zip.length - 12)).toBe(2);
  });
});
