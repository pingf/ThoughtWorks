import { afterEach, describe, expect, it, vi } from "vitest";
import { clearMocks, mockIPC } from "@tauri-apps/api/mocks";
import { commands, IpcError } from "./ipc";
import { setMachineRoute } from "./tauriCore";
import { useRemote } from "./remote";
import { useWebConnection } from "./webBridge";
import { loadMediaUncached } from "@/features/viewers/previewMedia";
import { osClipboard } from "@/features/project-tree/clipboard";
import { svgDataUrlSize } from "@/ui/svgSize";
import {
  bytesEqual,
  canUseRawDesktopIpc,
  canUseRawLocalFsIpc,
  parseRawByteRange,
  parseRawImage,
  readClipboardImageBytes,
  readFileRange,
  readImageBlob,
  readImageObjectUrl,
  writeClipboardImageBytes,
} from "./binaryIpc";

function makeRangeFrame(offset: number, total: number, bytes: Uint8Array): ArrayBuffer {
  const buf = new ArrayBuffer(16 + bytes.byteLength);
  const view = new DataView(buf);
  view.setBigUint64(0, BigInt(offset), true);
  view.setBigUint64(8, BigInt(total), true);
  new Uint8Array(buf, 16).set(bytes);
  return buf;
}

function makeImageFrame(mime: string, bytes: Uint8Array): ArrayBuffer {
  const mimeBytes = new TextEncoder().encode(mime);
  const buf = new ArrayBuffer(2 + mimeBytes.byteLength + bytes.byteLength);
  const view = new DataView(buf);
  view.setUint16(0, mimeBytes.byteLength, true);
  new Uint8Array(buf, 2, mimeBytes.byteLength).set(mimeBytes);
  new Uint8Array(buf, 2 + mimeBytes.byteLength).set(bytes);
  return buf;
}

afterEach(() => {
  clearMocks();
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
  setMachineRoute(null);
  useRemote.setState({ session: null });
  useWebConnection.setState({ active: false });
});

describe("binaryIpc framing", () => {
  it("parses raw byte range frames without copying payload bytes", () => {
    const payload = new Uint8Array([10, 20, 30, 40]);
    const frame = makeRangeFrame(65536, 1_000_000, payload);
    const parsed = parseRawByteRange(frame);
    expect(parsed.offset).toBe(65536);
    expect(parsed.total).toBe(1_000_000);
    expect([...parsed.data]).toEqual([10, 20, 30, 40]);
    expect(parsed.data.buffer).toBe(frame);
  });

  it("parses raw image frames and rejects truncated headers", () => {
    const png = new Uint8Array([0x89, 0x50, 0x4e, 0x47]);
    const parsed = parseRawImage(makeImageFrame("image/png", png));
    expect(parsed.mime).toBe("image/png");
    expect([...parsed.bytes]).toEqual([0x89, 0x50, 0x4e, 0x47]);
    expect(() => parseRawByteRange(new ArrayBuffer(8))).toThrow("Truncated");
    expect(() => parseRawImage(new ArrayBuffer(1))).toThrow("Truncated");
  });

  it("compares byte arrays accurately", () => {
    expect(bytesEqual(new Uint8Array([1, 2, 3]), new Uint8Array([1, 2, 3]))).toBe(true);
    expect(bytesEqual(new Uint8Array([1, 2, 3]), new Uint8Array([1, 2, 4]))).toBe(false);
    expect(bytesEqual(new Uint8Array([1, 2]), new Uint8Array([1, 2, 3]))).toBe(false);
  });
});

describe("binaryIpc transport routing", () => {
  it("disables raw local fs IPC in web mode, remote dev windows, and paired mobile", () => {
    mockIPC(() => null);
    expect(canUseRawDesktopIpc()).toBe(true);
    expect(canUseRawLocalFsIpc()).toBe(true);

    useRemote.setState({ session: { target: { kind: "ssh", config: "dev" }, root: "/srv", host: "h", os: "linux", commands: [], capabilities: [], idlePolicy: null } as never });
    expect(canUseRawDesktopIpc()).toBe(true);
    expect(canUseRawLocalFsIpc()).toBe(false);
    useRemote.setState({ session: null });

    useWebConnection.setState({ active: true });
    expect(canUseRawDesktopIpc()).toBe(false);
    expect(canUseRawLocalFsIpc()).toBe(false);
    useWebConnection.setState({ active: false });

    setMachineRoute(() => Promise.resolve(null));
    expect(canUseRawDesktopIpc()).toBe(false);
    expect(canUseRawLocalFsIpc()).toBe(false);
  });

  it("reads file ranges via raw binary IPC on desktop and propagates real backend errors", async () => {
    const raw = new Uint8Array([1, 2, 3, 4, 5]);
    const seen: string[] = [];
    mockIPC((cmd, args) => {
      seen.push(cmd);
      if (cmd === "fs_read_range_raw") {
        const { path, offset, len } = args as { path: string; offset: number; len: number };
        if (path === "/missing.bin") {
          throw { kind: "notFound", message: "No such file", data: null };
        }
        return makeRangeFrame(offset, 100, raw.subarray(0, len));
      }
      return null;
    });

    const fallback = vi.spyOn(commands, "fsReadRange");
    const chunk = await readFileRange("/app/video.mp4", 32, 5);
    expect(seen).toEqual(["fs_read_range_raw"]);
    expect(fallback).not.toHaveBeenCalled();
    expect(chunk.offset).toBe(32);
    expect(chunk.total).toBe(100);
    expect([...chunk.data]).toEqual([1, 2, 3, 4, 5]);

    await expect(readFileRange("/missing.bin", 0, 10)).rejects.toBeInstanceOf(IpcError);
    expect(fallback).not.toHaveBeenCalled();
  });

  it("falls back to JSON fs_read_range in remote windows and outside Tauri", async () => {
    const fallback = vi.spyOn(commands, "fsReadRange").mockResolvedValue({
      status: "ok",
      data: { offset: 0, total: 3, data: btoa("abc") },
    });
    const r1 = await readFileRange("/a.bin", 0, 3);
    expect([...r1.data]).toEqual([97, 98, 99]);
    expect(fallback).toHaveBeenCalledTimes(1);

    mockIPC(() => {
      throw new Error("should not call raw command in remote window");
    });
    useRemote.setState({ session: { target: { kind: "ssh", config: "dev" }, root: "/srv", host: "h", os: "linux", commands: [], capabilities: [], idlePolicy: null } as never });
    const r2 = await readFileRange("/srv/a.bin", 0, 3);
    expect([...r2.data]).toEqual([97, 98, 99]);
    expect(fallback).toHaveBeenCalledTimes(2);
  });

  it("reads images via raw binary IPC into revocable blob URLs and preserves SVG intrinsic sizing", async () => {
    const svgText = '<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 640 360"></svg>';
    const svgBytes = new TextEncoder().encode(svgText);
    const created: Blob[] = [];
    const revoked: string[] = [];
    vi.spyOn(URL, "createObjectURL").mockImplementation((blob) => {
      created.push(blob as Blob);
      return `blob:test/${created.length}`;
    });
    vi.spyOn(URL, "revokeObjectURL").mockImplementation((url) => {
      revoked.push(url);
    });

    mockIPC((cmd) => {
      if (cmd === "fs_read_image_raw") return makeImageFrame("image/svg+xml", svgBytes);
      return null;
    });

    const handle = await readImageObjectUrl("/p/diagram.svg");
    expect(handle.url).toBe("blob:test/1");
    expect(created[0]?.type).toBe("image/svg+xml");
    expect(svgDataUrlSize(handle.url)).toEqual({ w: 640, h: 360 });

    handle.revoke();
    handle.revoke(); // idempotent
    expect(revoked).toEqual(["blob:test/1"]);
    expect(svgDataUrlSize(handle.url)).toBeNull();

    const blob = await readImageBlob("/p/diagram.svg");
    expect(blob.type).toBe("image/svg+xml");
    expect(await blob.text()).toBe(svgText);
  });

  it("transfers clipboard PNG bytes raw in both directions and handles empty clipboard", async () => {
    const written: Uint8Array[] = [];
    let current: ArrayBuffer = new Uint8Array([0x89, 0x50, 0x4e, 0x47]).buffer;
    mockIPC((cmd, args) => {
      if (cmd === "clipboard_image_raw") return current;
      if (cmd === "clipboard_write_image_raw") {
        written.push(new Uint8Array(args as ArrayBuffer | Uint8Array));
        return null;
      }
      return null;
    });

    const bytes = await readClipboardImageBytes();
    expect([...bytes!]).toEqual([0x89, 0x50, 0x4e, 0x47]);

    current = new ArrayBuffer(0);
    expect(await readClipboardImageBytes()).toBeNull();

    await writeClipboardImageBytes(new Uint8Array([1, 2, 3, 4]));
    expect(written).toHaveLength(1);
    expect([...written[0]!]).toEqual([1, 2, 3, 4]);
  });

  it("falls back cleanly when a mock or older runtime lacks raw commands", async () => {
    mockIPC((cmd) => {
      if (cmd === "clipboard_write_image_raw") {
        throw { kind: "notFound", message: "no command clipboard_write_image_raw", data: null };
      }
      if (cmd === "fs_read_image_raw") return null;
      return null;
    });
    const fallbackWrite = vi.spyOn(commands, "clipboardWriteImage").mockResolvedValue({ status: "ok", data: null });
    const fallbackRead = vi
      .spyOn(commands, "fsReadImage")
      .mockResolvedValue({ status: "ok", data: "data:image/png;base64,iVBORw==" });

    await writeClipboardImageBytes(new Uint8Array([137, 80, 78, 71]));
    expect(fallbackWrite).toHaveBeenCalledExactlyOnceWith("iVBORw==");

    const handle = await readImageObjectUrl("/p/a.png");
    expect(handle.url).toBe("data:image/png;base64,iVBORw==");
    expect(fallbackRead).toHaveBeenCalledExactlyOnceWith("/p/a.png");
  });

  it("streams preview media bytes and project-tree clipboard images via raw IPC without base64", async () => {
    const mediaPayload = new Uint8Array([0x00, 0x01, 0x02, 0x66, 0x74, 0x79, 0x70, 0xff]);
    const clipPng = new Uint8Array([0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a]);
    const seen: string[] = [];
    mockIPC((cmd, args) => {
      seen.push(cmd);
      if (cmd === "fs_probe") {
        return { size: mediaPayload.byteLength, binary: true, tooLarge: false };
      }
      if (cmd === "fs_read_range_raw") {
        const { offset, len } = args as { offset: number; len: number };
        return makeRangeFrame(offset, mediaPayload.byteLength, mediaPayload.subarray(offset, offset + len));
      }
      if (cmd === "clipboard_image_raw") {
        return clipPng.buffer.slice(0);
      }
      return null;
    });

    const fallbackRange = vi.spyOn(commands, "fsReadRange");
    const fallbackClip = vi.spyOn(commands, "clipboardImage");

    const media = await loadMediaUncached("/p/demo.mp4");
    expect(media.mime).toBe("video/mp4");
    expect([...media.bytes]).toEqual([...mediaPayload]);
    expect(fallbackRange).not.toHaveBeenCalled();

    const pasted = await osClipboard().image();
    expect([...pasted!]).toEqual([...clipPng]);
    expect(fallbackClip).not.toHaveBeenCalled();
    expect(seen).toEqual(["fs_probe", "fs_read_range_raw", "clipboard_image_raw"]);
  });
});
