/**
 * Raw binary IPC helpers for high-volume payloads (file byte ranges, images, clipboard PNGs).
 *
 * On native desktop Tauri windows, calls the dedicated `tauri::ipc::Response` / raw `Request`
 * commands (`fs_read_range_raw`, `fs_read_image_raw`, `clipboard_image_raw`,
 * `clipboard_write_image_raw`) to eliminate base64's 33% payload inflation and JSON
 * encode/decode copies. In Web mode (`openidea-server --web`), Remote Dev windows, paired
 * mobile routes, and non-Tauri / partial-mock test environments, seamlessly falls back to the
 * existing typed JSON/base64 `commands.*` endpoints.
 */
import { toBase64 } from "./base64";
import { call, commands, IpcError, type IdeError } from "./ipc";
import { isRemoteWindow } from "./remote";
import { hasMachineRoute, invokeLocal } from "./tauriCore";
import { isWebMode } from "./webBridge";
import { registerSvgBlobSize, unregisterSvgBlobSize } from "@/ui/svgSize";

export interface RawByteRange {
  offset: number;
  total: number;
  data: Uint8Array;
}

export interface RawImage {
  mime: string;
  bytes: Uint8Array;
}

export interface ImageUrlHandle {
  url: string;
  /** Releases the underlying `blob:` URL when one was created; idempotent. */
  revoke: () => void;
}

const RAW_RANGE_HEADER_LEN = 16;
const textDecoder = new TextDecoder();
const textEncoder = new TextEncoder();

function hasRawTauriInvoke(): boolean {
  if (typeof window === "undefined") return false;
  const internals = (window as { __TAURI_INTERNALS__?: { invoke?: unknown } }).__TAURI_INTERNALS__;
  return typeof internals?.invoke === "function";
}

/** Whether raw desktop-local binary IPC is available on this process's Tauri runtime. */
export function canUseRawDesktopIpc(): boolean {
  return hasRawTauriInvoke() && !isWebMode() && !hasMachineRoute();
}

/** Whether raw local filesystem binary IPC is available (false in remote-dev windows). */
export function canUseRawLocalFsIpc(): boolean {
  return canUseRawDesktopIpc() && !isRemoteWindow();
}

function asArrayBuffer(raw: unknown): ArrayBuffer | null {
  if (raw instanceof ArrayBuffer) return raw;
  if (ArrayBuffer.isView(raw)) {
    const view = new Uint8Array(raw.buffer, raw.byteOffset, raw.byteLength);
    return view.byteOffset === 0 && view.byteLength === view.buffer.byteLength && view.buffer instanceof ArrayBuffer
      ? view.buffer
      : view.slice().buffer;
  }
  return null;
}

function isMissingCommandError(error: unknown, cmd: string): boolean {
  if (!error || typeof error !== "object") return false;
  const e = error as { kind?: unknown; message?: unknown };
  return e.kind === "notFound" && typeof e.message === "string" && e.message.includes(`no command ${cmd}`);
}

function wrapRawError(error: unknown): unknown {
  if (error && typeof error === "object" && "kind" in error && "message" in error && typeof IpcError === "function") {
    return new IpcError(error as IdeError);
  }
  return error;
}

/** Parses `[offset: u64 LE][total: u64 LE][raw bytes]` returned by `fs_read_range_raw`. */
export function parseRawByteRange(buffer: ArrayBuffer): RawByteRange {
  if (buffer.byteLength < RAW_RANGE_HEADER_LEN) {
    throw new Error("Truncated binary range response");
  }
  const view = new DataView(buffer);
  const offset = Number(view.getBigUint64(0, true));
  const total = Number(view.getBigUint64(8, true));
  return { offset, total, data: new Uint8Array(buffer, RAW_RANGE_HEADER_LEN) };
}

/** Parses `[mime_len: u16 LE][mime UTF-8][raw bytes]` returned by `fs_read_image_raw`. */
export function parseRawImage(buffer: ArrayBuffer): RawImage {
  if (buffer.byteLength < 2) {
    throw new Error("Truncated binary image response");
  }
  const view = new DataView(buffer);
  const mimeLen = view.getUint16(0, true);
  if (2 + mimeLen > buffer.byteLength) {
    throw new Error("Invalid binary image MIME header");
  }
  const mime = textDecoder.decode(new Uint8Array(buffer, 2, mimeLen));
  return { mime, bytes: new Uint8Array(buffer, 2 + mimeLen) };
}

/** Decodes standard base64 into a byte array. */
function decodeBase64(b64: string): Uint8Array {
  if (!b64) return new Uint8Array(0);
  const bin = atob(b64);
  const bytes = new Uint8Array(bin.length);
  for (let i = 0; i < bin.length; i++) bytes[i] = bin.charCodeAt(i);
  return bytes;
}

/** Decodes a `data:` URL into raw bytes and its MIME type. */
export function decodeDataUrl(dataUrl: string): RawImage {
  const comma = dataUrl.indexOf(",");
  if (!dataUrl.startsWith("data:") || comma < 0) {
    throw new Error("Invalid data URL");
  }
  const header = dataUrl.slice(5, comma);
  const mime = header.split(";")[0] ?? "";
  const body = dataUrl.slice(comma + 1);
  const bytes = /;base64$/i.test(header) ? decodeBase64(body) : textEncoder.encode(decodeURIComponent(body));
  return { mime, bytes };
}

/** Reads a bounded byte range using raw binary IPC on local desktop, else JSON/base64. */
export async function readFileRange(path: string, offset: number, len: number): Promise<RawByteRange> {
  if (canUseRawLocalFsIpc()) {
    try {
      const buffer = asArrayBuffer(await invokeLocal<unknown>("fs_read_range_raw", { path, offset, len }));
      if (buffer) return parseRawByteRange(buffer);
    } catch (error) {
      if (!isMissingCommandError(error, "fs_read_range_raw")) throw wrapRawError(error);
    }
  }
  const chunk = await call(commands.fsReadRange(path, offset, len));
  return { offset: chunk.offset, total: chunk.total, data: decodeBase64(chunk.data) };
}

/** Reads raw image bytes + MIME type on local desktop, else falls back to `fs_read_image`. */
export async function readImageRaw(path: string): Promise<RawImage> {
  if (canUseRawLocalFsIpc()) {
    try {
      const buffer = asArrayBuffer(await invokeLocal<unknown>("fs_read_image_raw", { path }));
      if (buffer) return parseRawImage(buffer);
    } catch (error) {
      if (!isMissingCommandError(error, "fs_read_image_raw")) throw wrapRawError(error);
    }
  }
  return decodeDataUrl(await call(commands.fsReadImage(path)));
}

/** Reads an image as a `Blob` directly from raw IPC bytes when available. */
export async function readImageBlob(path: string): Promise<Blob> {
  const { mime, bytes } = await readImageRaw(path);
  return new Blob([bytes as Uint8Array<ArrayBuffer>], { type: mime });
}

/**
 * Reads an image as a displayable URL: on local desktop creates a `blob:` URL directly from raw
 * IPC bytes (avoiding base64 inflation and huge V8 strings), with a `revoke()` cleanup handle.
 * Falls back to `fs_read_image` `data:` URLs on Web / Remote / tests.
 */
export async function readImageObjectUrl(path: string): Promise<ImageUrlHandle> {
  if (canUseRawLocalFsIpc() && typeof URL !== "undefined" && typeof URL.createObjectURL === "function") {
    try {
      const buffer = asArrayBuffer(await invokeLocal<unknown>("fs_read_image_raw", { path }));
      if (buffer) {
        const { mime, bytes } = parseRawImage(buffer);
        const url = URL.createObjectURL(new Blob([bytes as Uint8Array<ArrayBuffer>], { type: mime }));
        if (mime === "image/svg+xml") registerSvgBlobSize(url, bytes);
        let revoked = false;
        return {
          url,
          revoke: () => {
            if (revoked) return;
            revoked = true;
            if (mime === "image/svg+xml") unregisterSvgBlobSize(url);
            URL.revokeObjectURL(url);
          },
        };
      }
    } catch (error) {
      if (!isMissingCommandError(error, "fs_read_image_raw")) throw wrapRawError(error);
    }
  }
  const url = await call(commands.fsReadImage(path));
  return { url, revoke: () => {} };
}

/** Reads the OS clipboard's PNG image as raw bytes (null when absent). */
export async function readClipboardImageBytes(): Promise<Uint8Array | null> {
  if (canUseRawDesktopIpc()) {
    try {
      const buffer = asArrayBuffer(await invokeLocal<unknown>("clipboard_image_raw"));
      if (buffer) return buffer.byteLength === 0 ? null : new Uint8Array(buffer);
    } catch (error) {
      if (!isMissingCommandError(error, "clipboard_image_raw")) throw wrapRawError(error);
    }
  }
  const url = await call(commands.clipboardImage());
  if (!url) return null;
  const comma = url.indexOf(",");
  return decodeBase64(comma >= 0 ? url.slice(comma + 1) : url);
}

/** Writes raw PNG bytes to the OS clipboard without base64 overhead on desktop. */
export async function writeClipboardImageBytes(bytes: Uint8Array): Promise<void> {
  if (canUseRawDesktopIpc()) {
    try {
      await invokeLocal<unknown>("clipboard_write_image_raw", bytes);
      return;
    } catch (error) {
      if (!isMissingCommandError(error, "clipboard_write_image_raw")) throw wrapRawError(error);
    }
  }
  await call(commands.clipboardWriteImage(toBase64(bytes)));
}

/** Constant-allocation byte equality check for binary block comparisons. */
export function bytesEqual(a: Uint8Array, b: Uint8Array): boolean {
  if (a.byteLength !== b.byteLength) return false;
  for (let i = 0; i < a.byteLength; i++) {
    if (a[i] !== b[i]) return false;
  }
  return true;
}
