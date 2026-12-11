import { describe, expect, it } from "vitest";
import { parseMediaFrame } from "./media";

describe("sidecar media format", () => {
  it("decodes the network-byte-order header and exposes the JPEG as a view of the original buffer", () => {
    const bytes = Uint8Array.of(0, 0, 0, 1, 2, 0x02, 0x80, 0x01, 0x68, 0xff, 0xd8, 0xff, 0xd9);
    const { jpeg, meta } = parseMediaFrame(bytes.buffer);
    expect(meta).toEqual({ seq: 258, width: 640, height: 360 });
    expect(jpeg.buffer).toBe(bytes.buffer);
    expect([...jpeg]).toEqual([0xff, 0xd8, 0xff, 0xd9]);
  });

  it.each([
    Uint8Array.of(0),
    Uint8Array.of(0, 0, 0, 0, 0, 0, 0, 0, 1, 0xff),
    Uint8Array.of(1, 0, 0, 0, 0, 0, 1, 0, 1, 0xff),
  ])("rejects an invalid envelope", (bytes) => {
    expect(() => parseMediaFrame(bytes.buffer)).toThrow(/Invalid media frame/);
  });
});
