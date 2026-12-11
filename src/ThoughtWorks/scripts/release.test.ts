// @vitest-environment node
import { mkdtempSync, mkdirSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { describe, expect, it } from "vitest";
import {
  auditHardening,
  buildTauriBuildEnv,
  buildTauriReleaseArgs,
  bumpSemver,
  bundleDirFor,
  isTransientNotaryError,
  parseReleaseArgs,
  resolveNextVersion,
  targetTripleForArch,
} from "./release.ts";

describe("release CLI helpers", () => {
  it("bumps semver versions and accepts explicit versions", () => {
    expect(bumpSemver("0.1.0", "patch")).toBe("0.1.1");
    expect(bumpSemver("0.1.9", "minor")).toBe("0.2.0");
    expect(bumpSemver("0.1.9", "major")).toBe("1.0.0");
    expect(resolveNextVersion("0.1.0", "patch")).toBe("0.1.1");
    expect(resolveNextVersion("0.1.0", "v0.2.5")).toBe("0.2.5");
  });

  it("parses standard and quick release options", () => {
    const standard = parseReleaseArgs([], "darwin", {});
    expect(standard).toMatchObject({
      fast: false,
      arch: "host",
      bundles: "dmg",
      updater: false,
      notarize: false,
      verify: true,
      dryRun: false,
    });

    const quick = parseReleaseArgs(["--", "--quick", "--arm64", "--version", "patch", "--open"], "darwin", {});
    expect(quick).toMatchObject({
      fast: true,
      arch: "arm64",
      version: "patch",
      open: true,
      bundles: "dmg",
    });

    const withSigningKey = parseReleaseArgs([], "darwin", { TAURI_SIGNING_PRIVATE_KEY: "secret" });
    expect(withSigningKey.updater).toBe(true);
  });

  it("rejects invalid flag combinations", () => {
    expect(() => parseReleaseArgs(["--push"], "darwin", {})).toThrow(/--push requires --tag/);
    expect(() => parseReleaseArgs(["--tag"], "darwin", {})).toThrow(/--tag requires --version/);
    expect(() => parseReleaseArgs(["--arch", "mips"], "darwin", {})).toThrow(/--arch/);
    expect(() => parseReleaseArgs(["--unknown"], "darwin", {})).toThrow(/Unknown release option/);
  });

  it("builds exact tauri.ts invocation arguments and bundle directories", () => {
    const quickArm = parseReleaseArgs(["--fast", "--arm64"], "darwin", {});
    expect(buildTauriReleaseArgs(quickArm, "darwin")).toEqual([
      "scripts/tauri.ts",
      "build",
      "--fast",
      "--apple-silicon",
      "--bundles",
      "dmg",
      "--config",
      JSON.stringify({ bundle: { createUpdaterArtifacts: false } }),
    ]);
    expect(targetTripleForArch("arm64", "darwin")).toBe("aarch64-apple-darwin");
    expect(targetTripleForArch("universal", "darwin")).toBe("universal-apple-darwin");
    expect(bundleDirFor("/tmp/target", "arm64", "darwin")).toBe("/tmp/target/aarch64-apple-darwin/release/bundle");
    expect(bundleDirFor("/tmp/target", "host", "darwin")).toBe("/tmp/target/release/bundle");
  });

  it("audits dist/ for source maps and hashed asset names", () => {
    const dir = mkdtempSync(join(tmpdir(), "thoughtworks-release-audit-"));
    try {
      mkdirSync(join(dir, "dist", "assets"), { recursive: true });
      writeFileSync(join(dir, "dist", "assets", "0G0n_VoM.js"), "console.log(1);");
      writeFileSync(join(dir, "dist", "assets", "1NBf9dL9.css"), "body{}");
      const clean = auditHardening(dir, join(dir, "bundle"), "linux");
      expect(clean.ok).toBe(true);
      expect(clean.checks.find((c) => c.name === "frontend-no-sourcemaps")?.status).toBe("pass");
      expect(clean.checks.find((c) => c.name === "frontend-hashed-chunks")?.status).toBe("pass");

      writeFileSync(join(dir, "dist", "assets", "0G0n_VoM.js.map"), "{}");
      const leaked = auditHardening(dir, join(dir, "bundle"), "linux");
      expect(leaked.ok).toBe(false);
      expect(leaked.checks.find((c) => c.name === "frontend-no-sourcemaps")?.status).toBe("fail");
    } finally {
      rmSync(dir, { recursive: true, force: true });
    }
  });

  it("strips Tauri auto-notary and sourcemap env vars from tauri build env while keeping signing and proxy vars", () => {
    const clean = buildTauriBuildEnv({
      TAURI_SOURCEMAP: "1",
      APPLE_SIGNING_IDENTITY: "Apple Development: Test (TEAM123)",
      APPLE_ID: "dev@example.com",
      APPLE_PASSWORD: "secret",
      APPLE_TEAM_ID: "TEAM123",
      APPLE_API_KEY: "key",
      HTTPS_PROXY: "http://127.0.0.1:7890",
    });
    expect(clean.TAURI_SOURCEMAP).toBeUndefined();
    expect(clean.APPLE_ID).toBeUndefined();
    expect(clean.APPLE_PASSWORD).toBeUndefined();
    expect(clean.APPLE_TEAM_ID).toBeUndefined();
    expect(clean.APPLE_API_KEY).toBeUndefined();
    expect(clean.APPLE_SIGNING_IDENTITY).toBe("Apple Development: Test (TEAM123)");
    expect(clean.HTTPS_PROXY).toBe("http://127.0.0.1:7890");
  });

  it("identifies transient Apple notarization 5xx and network errors for retry", () => {
    expect(
      isTransientNotaryError("Error: HTTP status code: 500. Internal Server Error\nRequest ID: ABC.0.0"),
    ).toBe(true);
    expect(isTransientNotaryError("NSURLErrorDomain timed out")).toBe(true);
    expect(isTransientNotaryError("Invalid credentials")).toBe(false);
  });
});
