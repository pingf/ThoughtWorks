import { createPrivateKey, createPublicKey, generateKeyPairSync, sign, verify, type KeyObject } from "node:crypto";
import {
  closeSync,
  constants,
  fstatSync,
  mkdirSync,
  openSync,
  readFileSync,
  realpathSync,
  writeFileSync,
} from "node:fs";
import { homedir } from "node:os";
import { basename, dirname, isAbsolute, join, relative, sep } from "node:path";
import { fileURLToPath } from "node:url";
import { parseArgs } from "node:util";

const PRODUCT = "thoughtworks.browser-pro";
const maxBytes = 8192;
const dayMs = 86_400_000;
const fingerprint = /^[0-9a-f]{64}$/;
const date = /^\d{4}-\d{2}-\d{2}$/;
const timestamp =
  /^(\d{4}-\d{2}-\d{2})T(?:[01]\d|2[0-3]):[0-5]\d:[0-5]\d(?:\.\d+)?(?:Z|[+-](?:[01]\d|2[0-3]):[0-5]\d)$/;
const defaultKey = join(homedir(), ".thoughtworks/pro/license-signing.key");
const publicKeyFile = new URL("../plugins/pro/browser-pro/license.pub", import.meta.url);
const checkout = fileURLToPath(new URL("../../..", import.meta.url));

export interface License {
  v: 1;
  product: typeof PRODUCT;
  licensee: string;
  issuedAt: string;
  expiresAt: string;
  device?: string;
}

function decodeBase64Url(encoded: string): Buffer {
  const bytes = Buffer.from(encoded, "base64url");
  if (!bytes.length || bytes.toString("base64url") !== encoded) throw new Error("Invalid base64url encoding");
  return bytes;
}

function parseDay(value: string): number {
  const time = Date.parse(value + "T00:00:00Z");
  if (!date.test(value) || !Number.isFinite(time) || new Date(time).toISOString().slice(0, 10) !== value) {
    throw new Error("Expected a valid UTC date in YYYY-MM-DD format");
  }
  return time;
}

function parseTimestamp(value: string): number {
  const match = timestamp.exec(value);
  if (!match?.[1]) throw new Error("Invalid license timestamp");
  parseDay(match[1]);
  return Date.parse(value);
}

export function readLicensePublicKey(encoded: string): KeyObject {
  const raw = decodeBase64Url(encoded.trim());
  if (raw.length !== 32) throw new Error("Expected a 32-byte Ed25519 license public key");
  return createPublicKey({ key: { kty: "OKP", crv: "Ed25519", x: raw.toString("base64url") }, format: "jwk" });
}

export function generateLicenseKey(path: string): string {
  const { privateKey, publicKey } = generateKeyPairSync("ed25519");
  const encoded = publicKey.export({ format: "jwk" }).x!;
  mkdirSync(dirname(path), { recursive: true, mode: 0o700 });
  const directory = realpathSync(dirname(path));
  const fromCheckout = relative(realpathSync(checkout), directory);
  if (fromCheckout !== ".." && !fromCheckout.startsWith(`..${sep}`) && !isAbsolute(fromCheckout)) {
    throw new Error("The license signing key must be stored outside the checkout");
  }
  writeFileSync(join(directory, basename(path)), privateKey.export({ format: "pem", type: "pkcs8" }), {
    mode: 0o600,
    flag: "wx",
  });
  return encoded;
}

export function readSigningKey(path: string): KeyObject {
  const fd = openSync(path, constants.O_RDONLY | (constants.O_NOFOLLOW ?? 0) | (constants.O_NONBLOCK ?? 0));
  try {
    const stat = fstatSync(fd);
    if (!stat.isFile() || stat.size > maxBytes || (process.platform !== "win32" && (stat.mode & 0o777) !== 0o600)) {
      throw new Error("The license signing key must be a regular file with mode 0600");
    }
    const key = createPrivateKey(readFileSync(fd));
    if (key.asymmetricKeyType !== "ed25519") throw new Error("Expected an Ed25519 license signing key");
    return key;
  } finally {
    closeSync(fd);
  }
}

function publicKeyText(key: KeyObject): string {
  return createPublicKey(key).export({ format: "jwk" }).x!;
}

export function getOrCreateLicensePublicKey(path: string): string {
  try {
    return generateLicenseKey(path);
  } catch (error) {
    if ((error as NodeJS.ErrnoException).code !== "EEXIST") throw error;
    return publicKeyText(readSigningKey(path));
  }
}

function configuredPublicKey(): KeyObject {
  try {
    return readLicensePublicKey(readFileSync(publicKeyFile, "utf8"));
  } catch {
    throw new Error(
      "Browser Pro license.pub is missing or invalid. Write the output of pnpm --silent license:keygen to plugins/pro/browser-pro/license.pub.",
    );
  }
}

export function issueLicense(
  options: { licensee: string; days?: string; until?: string; device?: string },
  key: KeyObject,
  now = new Date(),
): string {
  const licensee = options.licensee.trim();
  if (!licensee) throw new Error("--licensee is required");
  if ((options.days === undefined) === (options.until === undefined)) {
    throw new Error("Specify exactly one of --days or --until");
  }
  if (options.device !== undefined && !fingerprint.test(options.device)) {
    throw new Error("--device must be a SHA-256 fingerprint in lowercase hexadecimal");
  }
  const days = Number(options.days);
  if (options.days !== undefined && (!/^[1-9]\d*$/.test(options.days) || !Number.isSafeInteger(days))) {
    throw new Error("--days must be a positive integer");
  }
  const expiry = options.until === undefined ? +now + days * dayMs : parseDay(options.until) + dayMs;
  if (expiry <= +now || !Number.isFinite(expiry) || expiry > Date.parse("9999-12-31T23:59:59.999Z")) {
    throw new Error("The license expiry must be a future RFC3339 date");
  }
  const license: License = {
    v: 1,
    product: PRODUCT,
    licensee,
    issuedAt: now.toISOString(),
    expiresAt: new Date(expiry).toISOString(),
    ...(options.device !== undefined ? { device: options.device } : {}),
  };
  const payload = Buffer.from(JSON.stringify(license), "utf8");
  const token = `${payload.toString("base64url")}.${sign(null, payload, key).toString("base64url")}`;
  if (token.length > maxBytes) throw new Error("License exceeds the maximum size");
  return token;
}

export function verifyLicense(token: string, key: KeyObject, now = new Date(), device?: string): License {
  token = token.trim();
  const [encoded, signed, ...rest] = token.split(".");
  if (token.length > maxBytes || !encoded || !signed || rest.length) throw new Error("Invalid license file");
  const payload = decodeBase64Url(encoded);
  const signature = decodeBase64Url(signed);
  if (signature.length !== 64 || !verify(null, payload, key, signature)) {
    throw new Error("Invalid license signature");
  }
  let license: Partial<License> | null;
  try {
    license = JSON.parse(new TextDecoder("utf-8", { fatal: true }).decode(payload));
  } catch {
    throw new Error("Invalid license content");
  }
  if (
    license?.v !== 1 ||
    license.product !== PRODUCT ||
    typeof license.licensee !== "string" ||
    !license.licensee.trim() ||
    typeof license.issuedAt !== "string" ||
    typeof license.expiresAt !== "string" ||
    (license.device !== undefined && (typeof license.device !== "string" || !fingerprint.test(license.device)))
  ) {
    throw new Error("Invalid Browser Pro license");
  }
  const issued = parseTimestamp(license.issuedAt);
  const expires = parseTimestamp(license.expiresAt);
  if (issued > +now || expires <= issued) throw new Error("The license validity period is invalid");
  if (expires <= +now) throw new Error("The license has expired");
  if (device !== undefined && license.device !== undefined && device !== license.device) {
    throw new Error("The license belongs to another device");
  }
  return license as License;
}

function main([command, ...args]: string[]) {
  if (args[0] === "--") args.shift();
  switch (command) {
    case "keygen":
      if (args.length) throw new Error("Usage: pnpm license:keygen");
      console.log(getOrCreateLicensePublicKey(defaultKey));
      return;
    case "issue": {
      const { values } = parseArgs({
        args,
        options: {
          licensee: { type: "string" },
          days: { type: "string" },
          until: { type: "string" },
          device: { type: "string" },
          out: { type: "string" },
        },
      });
      if (!values.licensee?.trim()) throw new Error("--licensee is required");
      if ((values.days === undefined) === (values.until === undefined)) {
        throw new Error("Specify exactly one of --days or --until");
      }
      const signingKey = readSigningKey(defaultKey);
      if (publicKeyText(signingKey) !== configuredPublicKey().export({ format: "jwk" }).x) {
        throw new Error("The license signing key does not match Browser Pro license.pub");
      }
      const token = issueLicense({ ...values, licensee: values.licensee }, signingKey);
      if (values.out !== undefined) writeFileSync(values.out, token + "\n", { mode: 0o600, flag: "wx" });
      else console.log(token);
      return;
    }
    case "verify": {
      const [path] = args;
      if (!path || args.length !== 1) throw new Error("Usage: pnpm license:verify -- file.twlic");
      const key = configuredPublicKey();
      console.log(JSON.stringify(verifyLicense(readFileSync(path, "utf8"), key), null, 2));
      return;
    }
    default:
      throw new Error("Choose license:keygen, license:issue or license:verify");
  }
}

if (import.meta.main) {
  try {
    main(process.argv.slice(2));
  } catch (error) {
    console.error(error instanceof Error ? error.message : "License command failed");
    process.exitCode = 1;
  }
}
