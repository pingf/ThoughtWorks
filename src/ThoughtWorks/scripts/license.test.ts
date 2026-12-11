/** @vitest-environment node */
import { chmodSync, mkdtempSync, rmSync, statSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { generateKeyPairSync, sign } from "node:crypto";
import { describe, expect, it } from "vitest";
import {
  generateLicenseKey,
  getOrCreateLicensePublicKey,
  issueLicense,
  readLicensePublicKey,
  readSigningKey,
  verifyLicense,
} from "./license.ts";

const { privateKey, publicKey } = generateKeyPairSync("ed25519");
const issued = new Date("2026-11-30T13:00:00Z");
const options = { licensee: "Studio", days: "30" };

describe("Browser Pro licenses", () => {
  it("signs the original JSON bytes and verifies the payload using the public key", () => {
    const token = issueLicense(options, privateKey, issued);
    expect(verifyLicense(token, publicKey, issued)).toEqual({
      v: 1,
      product: "thoughtworks.browser-pro",
      licensee: "Studio",
      issuedAt: issued.toISOString(),
      expiresAt: "2026-12-30T13:00:00.000Z",
    });
  });

  it("rejects at the exact expiry time and verifies throughout the specified UTC day", () => {
    const token = issueLicense({ licensee: "Studio", until: "2027-12-31" }, privateKey, issued);
    expect(verifyLicense(token, publicKey, new Date("2027-12-31T23:59:59.999Z")).expiresAt).toBe(
      "2028-01-01T00:00:00.000Z",
    );
    expect(() => verifyLicense(token, publicKey, new Date("2028-01-01T00:00:00Z"))).toThrow(/expired/);
  });

  it("rejects a changed payload, a changed signature, and a different public key", () => {
    const [payload, signature] = issueLicense(options, privateKey, issued).split(".") as [string, string];
    const other = Buffer.from(Buffer.from(payload, "base64url").toString().replace("Studio", "Other")).toString(
      "base64url",
    );
    const corruptedSignature = (signature[0] === "a" ? "b" : "a") + signature.slice(1);
    const wrongKey = generateKeyPairSync("ed25519").publicKey;
    expect(() => verifyLicense(`${other}.${signature}`, publicKey, issued)).toThrow(/signature/);
    expect(() => verifyLicense(`${payload}.${corruptedSignature}`, publicKey, issued)).toThrow(/signature/);
    expect(() => verifyLicense(`${payload}.${signature}`, wrongKey, issued)).toThrow(/signature/);
  });

  it("checks the optional device binding", () => {
    const device = "a".repeat(64);
    const token = issueLicense({ ...options, device }, privateKey, issued);
    expect(verifyLicense(token, publicKey, issued, device).device).toBe(device);
    expect(() => verifyLicense(token, publicKey, issued, "b".repeat(64))).toThrow(/another device/);
  });

  it("requires exactly one valid expiry option", () => {
    expect(() => issueLicense({ ...options, until: "2027-12-31" }, privateKey, issued)).toThrow(/exactly one/);
    expect(() => issueLicense({ licensee: "Studio" }, privateKey, issued)).toThrow(/exactly one/);
    expect(() => issueLicense({ ...options, days: "1.5" }, privateKey, issued)).toThrow(/positive integer/);
    expect(() => issueLicense({ licensee: "Studio", until: "2027-02-30" }, privateKey, issued)).toThrow(
      /valid UTC date/,
    );
  });

  it("rejects invalid validity dates even under a valid signature", () => {
    const bytes = Buffer.from(
      JSON.stringify({
        v: 1,
        product: "thoughtworks.browser-pro",
        licensee: "Studio",
        issuedAt: "2026-11-30T13:00:00Z",
        expiresAt: "2027-02-30T00:00:00Z",
      }),
    );
    const token = `${bytes.toString("base64url")}.${sign(null, bytes, privateKey).toString("base64url")}`;
    expect(() => verifyLicense(token, publicKey, issued)).toThrow(/valid UTC date/);
  });

  it("writes an exclusive private key with mode 0600 and emits a usable public key", () => {
    const dir = mkdtempSync(join(tmpdir(), "tw-license-test-"));
    try {
      const path = join(dir, "license-signing.key");
      const publicBytes = getOrCreateLicensePublicKey(path);
      expect(getOrCreateLicensePublicKey(path)).toBe(publicBytes);
      expect(() => generateLicenseKey(path)).toThrow(/exist/i);
      expect(
        verifyLicense(issueLicense(options, readSigningKey(path), issued), readLicensePublicKey(publicBytes), issued)
          .licensee,
      ).toBe("Studio");
      if (process.platform !== "win32") {
        expect(statSync(path).mode & 0o777).toBe(0o600);
        chmodSync(path, 0o644);
        expect(() => readSigningKey(path)).toThrow(/0600/);
      }
    } finally {
      rmSync(dir, { recursive: true, force: true });
    }
  });
});
