// @vitest-environment node
import { readFileSync } from "node:fs";
import { afterEach, expect, it, vi } from "vitest";

const workflow = readFileSync(new URL("../../../.github/workflows/release.yml", import.meta.url), "utf8").replaceAll("\r\n", "\n");
const job = workflow.split("\n  updater-manifest:")[1]!.split("\n  publish:")[0]!;
const script = job.split("          script: |\n")[1]!.replace(/^ {12}/gm, "");
const run = new Function("github", "context", "core", `return (async () => {${script}\n})();`);
afterEach(() => vi.unstubAllEnvs());

it("publishes a signed portable update with release notes for the supported Windows target", async () => {
  const tag = "v0.1.0";
  vi.stubEnv("TAG", tag);
  vi.stubEnv("RELEASE_ID", "42");
  const bundles = [
    "ThoughtWorks_amd64.AppImage", "ThoughtWorks_amd64.deb", "ThoughtWorks.x86_64.rpm",
    "ThoughtWorks_aarch64.app.tar.gz", "ThoughtWorks_x64.app.tar.gz",
    "ThoughtWorks_x64_en-US.msi", "ThoughtWorks_x64-setup.exe",
    "ThoughtWorks_0.1.0_windows_x64_portable.zip",
  ];
  const assets = bundles.flatMap((name, id) => [{ name, id: id * 2 }, { name: `${name}.sig`, id: id * 2 + 1 }]);
  const upload = vi.fn();
  const failed = vi.fn();
  await run({
    paginate: async () => assets,
    rest: { repos: {
      listReleaseAssets: vi.fn(),
      getRelease: async () => ({ data: { body: "## Download\nInstall links\n### Windows\nLinks\n## What's new\nPortable updates" } }),
      getReleaseAsset: async ({ asset_id }: { asset_id: number }) => ({ data: Buffer.from(`signature-${asset_id}\n`) }),
      uploadReleaseAsset: upload,
    } },
  }, { repo: { owner: "source-owner", repo: "project" } }, { notice: vi.fn(), info: vi.fn(), setFailed: failed });
  expect(failed).not.toHaveBeenCalled();
  const manifest = JSON.parse(upload.mock.calls[0]![0].data);
  const name = "ThoughtWorks_0.1.0_windows_x64_portable.zip";
  const sig = assets.find((asset) => asset.name === `${name}.sig`)!;
  expect(manifest.platforms["windows-x86_64-portable"]).toEqual({
    signature: `signature-${sig.id}`,
    url: `https://github.com/source-owner/project/releases/download/${tag}/${name}`,
  });
  expect(manifest.platforms["windows-x86_64"].url).toContain("_en-US.msi");
  expect(manifest.platforms["windows-x86_64-nsis"].url).toContain("-setup.exe");
  expect(manifest.notes).toBe("## What's new\nPortable updates");
});
