// @vitest-environment node
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { mkdtempSync, readFileSync, readdirSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import {
  API_TIMEOUT_MS,
  UPLOAD_TIMEOUT_MS,
  KEEP,
  cnbApiUrl,
  mirrorManifest,
  parseArgs,
  releasesToPrune,
  runMirror,
} from "./cnb-mirror.ts";

const repos = { githubRepo: "source-owner/project", cnbRepo: "mirror-owner/group/project" };
const env = { GITHUB_REPO: repos.githubRepo, CNB_REPO: repos.cnbRepo, CNB_TOKEN: "mock-token-never-network" };
const tag = "v0.1.38";
const gh = `https://github.com/${repos.githubRepo}/releases/download/${tag}`;
const api = `https://api.cnb.cool/${repos.cnbRepo}`;
const manifest = {
  version: "0.1.38",
  notes: "release notes",
  pub_date: "2026-11-06T00:00:00Z",
  platforms: {
    "darwin-aarch64": { signature: "sig-mac", url: `${gh}/ThoughtWorks_aarch64.app.tar.gz` },
    "windows-x86_64-nsis": { signature: "sig-win", url: `${gh}/ThoughtWorks_0.1.38_x64-setup.exe` },
    "windows-x86_64-portable": { signature: "sig-portable", url: `${gh}/ThoughtWorks_0.1.38_windows_x64_portable.zip` },
    "windows-aarch64-portable": { signature: "sig-portable-arm", url: `${gh}/ThoughtWorks_0.1.38_windows_arm64_portable.zip` },
  },
};
const dirs: string[] = [];
beforeEach(() => {
  vi.stubGlobal(
    "fetch",
    vi.fn(() => {
      throw new Error("real fetch forbidden in unit tests");
    }),
  );
});
afterEach(() => {
  dirs.splice(0).forEach((dir) => rmSync(dir, { recursive: true, force: true }));
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
});

function fixture(): string {
  const dir = mkdtempSync(join(tmpdir(), "cnb-mirror-test-"));
  dirs.push(dir);
  writeFileSync(join(dir, "release.json"), JSON.stringify({ body: "release notes", isPrerelease: false }));
  writeFileSync(join(dir, "latest.json"), JSON.stringify(manifest));
  writeFileSync(join(dir, "ThoughtWorks_aarch64.app.tar.gz"), "mock mac asset");
  writeFileSync(join(dir, "ThoughtWorks_0.1.38_x64-setup.exe"), "mock windows asset");
  writeFileSync(join(dir, "ThoughtWorks_0.1.38_windows_x64_portable.zip"), "mock portable x64");
  writeFileSync(join(dir, "ThoughtWorks_0.1.38_windows_arm64_portable.zip"), "mock portable arm64");
  return dir;
}

const release = (n: number) => ({
  id: String(n),
  tag_name: `v0.1.${n}`,
  created_at: `2026-11-${String(n).padStart(2, "0")}T00:00:00Z`,
});
const json = (value: unknown) => new Response(JSON.stringify(value), { status: 200 });
const localBytes = (dir: string) =>
  Object.fromEntries(readdirSync(dir).map((name) => [name, readFileSync(join(dir, name)).toString("base64")]));
const options = (dir: string, ...flags: string[]) => parseArgs([tag, dir, ...flags], env);

/** Every URL is handled in memory. Any unexpected request fails rather than reaching fetch. */
function network(
  overrides: {
    existing?: boolean;
    verifyUrl?: string;
    uploadUrl?: string;
    list?: unknown;
    putStatus?: number;
    verifyStatus?: number;
  } = {},
) {
  const calls: { url: string; init: RequestInit }[] = [];
  const uploaded: { name: string; text: string }[] = [];
  const fetchMock = vi.fn<typeof fetch>(async (input, init = {}) => {
    const url = String(input);
    calls.push({ url, init });
    if (url === `${api}/-/releases/tags/${tag}` && init.method === "GET") {
      return overrides.existing === false ? new Response(null, { status: 404 }) : json({ id: "38" });
    }
    if (url === `${api}/-/releases` && init.method === "POST") return json({ id: "38" });
    if (url === `${api}/-/releases/38/asset-upload-url` && init.method === "POST") {
      const body = JSON.parse(String(init.body)) as { asset_name: string };
      const name = encodeURIComponent(body.asset_name);
      return json({
        upload_url: overrides.uploadUrl ?? `https://storage.example.test/upload/${name}?signed=mock`,
        verify_url: overrides.verifyUrl ?? `${api}/-/releases/38/verify/${name}?ticket=mock`,
      });
    }
    if (url.startsWith("https://storage.example.test/") && init.method === "PUT") {
      const name = decodeURIComponent(new URL(url).pathname.split("/").at(-1)!);
      uploaded.push({ name, text: await (init.body as Blob).text() });
      return new Response(null, { status: overrides.putStatus ?? 200 });
    }
    if (url.startsWith(`${api}/-/releases/38/verify/`) && init.method === "POST") {
      return new Response(null, { status: overrides.verifyStatus ?? 204 });
    }
    if (url === `${api}/-/releases?page_size=100` && init.method === "GET") {
      return json(overrides.list ?? Array.from({ length: KEEP + 3 }, (_, i) => release(i + 1)));
    }
    if (url.startsWith(`${api}/-/`) && init.method === "DELETE") return new Response(null, { status: 204 });
    throw new Error("Unexpected mock request");
  });
  return { fetchMock, calls, uploaded };
}

function dependencies(mock: ReturnType<typeof network>) {
  return { fetch: mock.fetchMock, sleep: vi.fn(async () => {}), log: vi.fn() };
}

describe("explicit repositories and confirmation flags", () => {
  it("defaults to local dry-run without requiring or retaining a token", () => {
    const parsed = parseArgs([tag, "/fixtures"], { ...env, CNB_TOKEN: undefined });
    expect(parsed).toEqual({ ...repos, tag, dir: "/fixtures", apply: false, prune: false });
    expect(parseArgs([tag, "/fixtures"], env).token).toBeUndefined();
  });

  it("accepts upload-only and separately confirmed pruning", () => {
    expect(parseArgs([tag, "/fixtures", "--apply"], env)).toMatchObject({ apply: true, prune: false });
    expect(parseArgs(["--prune", tag, "--apply", "/fixtures"], env)).toMatchObject({ apply: true, prune: true });
    expect(parseArgs([tag, "/fixtures", "--dry-run"], env).apply).toBe(false);
  });

  it.each(
    [
      ["--prune"],
      ["--dry-run", "--prune"],
      ["--apply", "--dry-run"],
      ["--apply", "--apply"],
      ["--unknown"],
      ["extra"],
    ].map((flags) => ({ flags })),
  )("rejects ambiguous or insufficient confirmations $flags", ({ flags }) => {
    expect(() => parseArgs([tag, "/fixtures", ...flags], env)).toThrow();
  });

  it.each(["CNB_REPO", "GITHUB_REPO"])("requires explicit %s instead of a renamed default", (key) => {
    expect(() => parseArgs([tag, "/fixtures"], { ...env, [key]: undefined })).toThrow(key);
  });

  it.each([
    "https://cnb.cool/owner/repo",
    "/owner/repo",
    "owner/repo/",
    "owner/../repo",
    "owner/repo?x",
    "owner%2frepo",
    "owner\\repo",
    "owner/repo\n",
  ])("rejects unsafe repo path %s", (repo) =>
    expect(() => parseArgs([tag, "/fixtures"], { ...env, CNB_REPO: repo })).toThrow(),
  );

  it("requires exactly owner/repo for GitHub and a token only for apply", () => {
    expect(() => parseArgs([tag, "/fixtures"], { ...env, GITHUB_REPO: "one/two/three" })).toThrow();
    expect(() => parseArgs([tag, "/fixtures", "--apply"], { ...env, CNB_TOKEN: undefined })).toThrow("CNB_TOKEN");
    expect(() => parseArgs([tag, "/fixtures", "--apply"], { ...env, CNB_TOKEN: "one\ntwo" })).toThrow("CNB_TOKEN");
    expect(() => parseArgs(["../tag", "/fixtures"], env)).toThrow();
  });
});

describe("token URL boundary", () => {
  it("accepts only the configured repository API, including query-bearing verification URLs", () => {
    expect(cnbApiUrl(repos.cnbRepo, "/-/releases")).toBe(`${api}/-/releases`);
    expect(cnbApiUrl(repos.cnbRepo, `${api}/-/verify?ticket=one`)).toBe(`${api}/-/verify?ticket=one`);
  });

  it.each([
    "http://api.cnb.cool/mirror-owner/group/project/-/verify",
    "https://api.cnb.cool.evil.test/mirror-owner/group/project/-/verify",
    "https://api.cnb.cool@evil.test/mirror-owner/group/project/-/verify",
    "https://api.cnb.cool:444/mirror-owner/group/project/-/verify",
    "https://user:password@api.cnb.cool/mirror-owner/group/project/-/verify",
    "https://api.cnb.cool/other/project/-/verify",
    "https://api.cnb.cool/mirror-owner/group/project-extra/-/verify",
    "https://api.cnb.cool/mirror-owner/group/project/verify",
    `${api}/-/verify#fragment`,
    `${api}/-/../../other/-/verify`,
    `${api}/-/%252e%252e/verify`,
    `${api}/-/%2f..%2fother/verify`,
    `${api}/-/%5c..%5cother/verify`,
    `${api}/-/%zz`,
    "//evil.test/verify",
    "/other/project/-/verify",
    "javascript:alert(1)",
  ])("rejects token URL %s", (url) => expect(() => cnbApiUrl(repos.cnbRepo, url)).toThrow());
});

describe("manifest and retention", () => {
  it("uses explicit upstream repos while keeping ThoughtWorks asset names and signatures", () => {
    const cnb = `https://cnb.cool/${repos.cnbRepo}/-/releases/download/${tag}`;
    expect(mirrorManifest(manifest, tag, repos)).toEqual({
      ...manifest,
      platforms: {
        "darwin-aarch64": { signature: "sig-mac", url: `${cnb}/ThoughtWorks_aarch64.app.tar.gz` },
        "windows-x86_64-nsis": { signature: "sig-win", url: `${cnb}/ThoughtWorks_0.1.38_x64-setup.exe` },
        "windows-x86_64-portable": {
          signature: "sig-portable",
          url: `${cnb}/ThoughtWorks_0.1.38_windows_x64_portable.zip`,
        },
        "windows-aarch64-portable": {
          signature: "sig-portable-arm",
          url: `${cnb}/ThoughtWorks_0.1.38_windows_arm64_portable.zip`,
        },
      },
    });
  });

  it("rejects another source repository or release", () => {
    expect(() => mirrorManifest(manifest, "v0.1.39", repos)).toThrow(/darwin-aarch64/);
    expect(() => mirrorManifest(manifest, tag, { ...repos, githubRepo: "other/repo" })).toThrow();
  });

  it.each(["../secret", "%2fsecret", "bundle?token=one", "bundle#one", "", "%00"])(
    "rejects unsafe asset suffix %s",
    (suffix) => {
      expect(() =>
        mirrorManifest({ ...manifest, platforms: { test: { signature: "sig", url: `${gh}/${suffix}` } } }, tag, repos),
      ).toThrow();
    },
  );

  it("keeps the newest releases and never deletes the current tag", () => {
    const releases = Array.from({ length: KEEP + 3 }, (_, i) => release(i + 1)).reverse();
    expect(releasesToPrune(releases, `v0.1.${KEEP + 3}`).map((r) => r.tag_name)).toEqual([
      "v0.1.3",
      "v0.1.2",
      "v0.1.1",
    ]);
    expect(releasesToPrune([release(1), release(2)], "v0.1.2")).toEqual([]);
    expect(releasesToPrune([release(1), release(2), release(3)], "v0.1.1", 2)).toEqual([]);
    expect(() => releasesToPrune([{ ...release(1), created_at: "invalid" }], tag)).toThrow();
    expect(() => releasesToPrune([{ ...release(1), id: "../other" }], tag)).toThrow();
    expect(() => releasesToPrune([], tag, 0)).toThrow();
  });
});

describe("mock-only mirror execution", () => {
  it("refuses an API redirect without following it or creating a release", async () => {
    const fetchMock = vi.fn<typeof fetch>(
      async () =>
        new Response(null, {
          status: 302,
          headers: { location: "https://evil.test/collect" },
        }),
    );
    await expect(
      runMirror(options(fixture(), "--apply", "--prune"), {
        fetch: fetchMock,
        log: vi.fn(),
      }),
    ).rejects.toThrow("HTTP 302");
    expect(fetchMock).toHaveBeenCalledOnce();
    expect(fetchMock.mock.calls[0]![0]).toBe(`${api}/-/releases/tags/${tag}`);
    expect(fetchMock.mock.calls[0]![1]?.redirect).toBe("error");
  });

  it("keeps the API timeout active while reading the response body", async () => {
    const fetchMock = vi.fn<typeof fetch>(
      async (_input, init) =>
        new Response(
          new ReadableStream({
            start(controller) {
              init!.signal!.addEventListener("abort", () => controller.error(init!.signal!.reason), { once: true });
            },
          }),
        ),
    );
    await expect(
      runMirror(options(fixture(), "--apply"), {
        fetch: fetchMock,
        log: vi.fn(),
        apiTimeoutMs: 10,
      }),
    ).rejects.toThrow();
    expect(fetchMock).toHaveBeenCalledOnce();
    expect(fetchMock.mock.calls[0]![1]?.signal?.aborted).toBe(true);
  });
  it("dry-run makes no network calls, writes no local files and needs no token", async () => {
    const dir = fixture();
    const before = localBytes(dir);
    const globalFetch = vi.fn(() => {
      throw new Error("real fetch forbidden");
    });
    vi.stubGlobal("fetch", globalFetch);
    const mock = network();
    const deps = dependencies(mock);
    await runMirror(parseArgs([tag, dir], { ...env, CNB_TOKEN: undefined }), deps);
    expect(mock.fetchMock).not.toHaveBeenCalled();
    expect(globalFetch).not.toHaveBeenCalled();
    expect(localBytes(dir)).toEqual(before);
    expect(deps.log.mock.calls.flat().join("\n")).toContain("DRY-RUN");
    expect(deps.log.mock.calls.flat().join("\n")).toContain("prune disabled");
  });

  it("validates all local asset references before any request", async () => {
    const dir = fixture();
    rmSync(join(dir, "ThoughtWorks_aarch64.app.tar.gz"));
    const mock = network();
    await expect(runMirror(options(dir, "--apply"), dependencies(mock))).rejects.toThrow("missing local asset");
    expect(mock.fetchMock).not.toHaveBeenCalled();
  });

  it("enforces the prune confirmation even for programmatic callers", async () => {
    const mock = network();
    await expect(runMirror({ ...options(fixture()), prune: true }, dependencies(mock))).rejects.toThrow("--apply");
    expect(mock.fetchMock).not.toHaveBeenCalled();
  });

  it("apply uploads and verifies assets first, manifest last, without pruning or rewriting local files", async () => {
    const dir = fixture();
    const before = localBytes(dir);
    const mock = network({ existing: false });
    const timeout = vi.spyOn(AbortSignal, "timeout");
    await runMirror(options(dir, "--apply"), dependencies(mock));
    expect(mock.uploaded.map((file) => file.name).at(-1)).toBe("latest.json");
    expect(mock.uploaded).toHaveLength(5);
    expect(JSON.parse(mock.uploaded.at(-1)!.text)).toEqual(mirrorManifest(manifest, tag, repos));
    const manifestIssue = mock.calls.findIndex((call) => String(call.init.body).includes('"asset_name":"latest.json"'));
    const assetVerifications = mock.calls
      .map((call, index) => ({ call, index }))
      .filter(({ call }) => call.url.includes("/verify/") && !call.url.includes("latest.json"));
    expect(assetVerifications).toHaveLength(4);
    expect(assetVerifications.every(({ index }) => index < manifestIssue)).toBe(true);
    expect(mock.calls.some((call) => call.init.method === "DELETE" || call.url.includes("page_size="))).toBe(false);
    for (const call of mock.calls) {
      expect(call.init.redirect).toBe("error");
      expect(call.init.signal).toBeInstanceOf(AbortSignal);
      const headers = new Headers(call.init.headers);
      if (call.init.method === "PUT") expect(headers.has("authorization")).toBe(false);
      else {
        expect(call.url.startsWith(`${api}/-/`)).toBe(true);
        expect(headers.get("authorization")).toBe(`Bearer ${env.CNB_TOKEN}`);
      }
    }
    expect(timeout.mock.calls.some(([ms]) => ms === API_TIMEOUT_MS)).toBe(true);
    expect(timeout.mock.calls.filter(([ms]) => ms === UPLOAD_TIMEOUT_MS)).toHaveLength(5);
    expect(localBytes(dir)).toEqual(before);
  });

  it("reuses existing releases and preserves prerelease creation behavior", async () => {
    const existing = network();
    await runMirror(options(fixture(), "--apply"), dependencies(existing));
    expect(existing.calls.some((call) => call.url === `${api}/-/releases`)).toBe(false);
    const dir = fixture();
    writeFileSync(join(dir, "release.json"), JSON.stringify({ body: "pre", isPrerelease: true }));
    const prerelease = network({ existing: false });
    await runMirror(options(dir, "--apply"), dependencies(prerelease));
    const created = prerelease.calls.find((call) => call.url === `${api}/-/releases`)!;
    expect(JSON.parse(String(created.init.body))).toMatchObject({
      body: "pre",
      prerelease: true,
      make_latest: "false",
      target_commitish: "main",
    });
  });

  it("prunes releases and tags only with both confirmations, after manifest verification", async () => {
    const mock = network();
    await runMirror(options(fixture(), "--apply", "--prune"), dependencies(mock));
    const deleted = mock.calls.filter((call) => call.init.method === "DELETE");
    expect(deleted.map((call) => call.url)).toEqual(
      [3, 2, 1].flatMap((n) => [`${api}/-/releases/${n}`, `${api}/-/git/tags/v0.1.${n}`]),
    );
    const verified = mock.calls.findIndex((call) => call.url.includes("/verify/latest.json"));
    expect(mock.calls.findIndex((call) => call.init.method === "DELETE")).toBeGreaterThan(verified);
  });

  it.each([
    "https://evil.test/verify",
    `${api}-other/-/verify`,
    "http://api.cnb.cool/mirror-owner/group/project/-/verify",
  ])("rejects untrusted verify_url before uploading any bytes: %s", async (verifyUrl) => {
    const mock = network({ verifyUrl });
    await expect(runMirror(options(fixture(), "--apply", "--prune"), dependencies(mock))).rejects.toThrow(
      "CNB token URL",
    );
    expect(mock.calls.some((call) => call.init.method === "PUT" || call.init.method === "DELETE")).toBe(false);
    expect(mock.calls.every((call) => call.url.startsWith(`${api}/-/`))).toBe(true);
  });

  it.each(["http://storage.example.test/upload", "https://user:pass@storage.example.test/upload"])(
    "refuses unsafe upload URL %s",
    async (uploadUrl) => {
      const mock = network({ uploadUrl });
      await expect(runMirror(options(fixture(), "--apply"), dependencies(mock))).rejects.toThrow(
        "upload URL must be HTTPS",
      );
      expect(mock.calls.some((call) => call.init.method === "PUT")).toBe(false);
    },
  );

  it.each([{ putStatus: 302 }, { verifyStatus: 307 }, { putStatus: 500 }, { verifyStatus: 500 }])(
    "never publishes a manifest or prunes after upload/verification failure: %j",
    async (failure) => {
      const mock = network(failure);
      const deps = dependencies(mock);
      await expect(runMirror(options(fixture(), "--apply", "--prune"), deps)).rejects.toThrow();
      expect(mock.uploaded.some((file) => file.name === "latest.json")).toBe(false);
      expect(mock.calls.some((call) => call.init.method === "DELETE")).toBe(false);
      expect(mock.calls.every((call) => call.init.redirect === "error")).toBe(true);
      // One release lookup; at most three attempts of issue/upload/verify per asset.
      expect(mock.calls.length).toBeLessThanOrEqual(1 + Object.keys(manifest.platforms).length * 3 * 3);
      expect(deps.log.mock.calls.flat().join("\n")).not.toContain(env.CNB_TOKEN);
      expect(deps.log.mock.calls.flat().join("\n")).not.toContain("signed=mock");
    },
  );

  it("fails closed on a malformed pruning list", async () => {
    const mock = network({ list: { not: "a list" } });
    await expect(runMirror(options(fixture(), "--apply", "--prune"), dependencies(mock))).rejects.toThrow(
      "refusing to prune",
    );
    expect(mock.calls.some((call) => call.init.method === "DELETE")).toBe(false);
  });

  it.each(["API", "upload"])("aborts a stalled %s request and bounds retries", async (kind) => {
    const mock = network();
    const original = mock.fetchMock.getMockImplementation()!;
    const signals: AbortSignal[] = [];
    mock.fetchMock.mockImplementation(async (input, init = {}) => {
      const stalls = kind === "API" ? init.method === "GET" : init.method === "PUT";
      if (!stalls) return original(input, init);
      const signal = init.signal!;
      signals.push(signal);
      return new Promise<Response>((_resolve, reject) => {
        signal.addEventListener("abort", () => reject(signal.reason), { once: true });
      });
    });
    await expect(
      runMirror(options(fixture(), "--apply", "--prune"), {
        ...dependencies(mock),
        apiTimeoutMs: 10,
        uploadTimeoutMs: 10,
      }),
    ).rejects.toThrow();
    expect(signals.length).toBeGreaterThan(0);
    expect(signals.every((signal) => signal.aborted)).toBe(true);
    expect(signals.length).toBeLessThanOrEqual(kind === "API" ? 3 : Object.keys(manifest.platforms).length * 3);
    expect(mock.uploaded.some((file) => file.name === "latest.json")).toBe(false);
    expect(mock.calls.some((call) => call.init.method === "DELETE")).toBe(false);
  });
});
