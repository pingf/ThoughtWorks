import assert from "node:assert/strict";
import { test } from "node:test";
import { nextRequestId, RequestRegistry } from "../src/index.ts";

// Ports of the tests in OpenIDEA `crates/ide-host/src/requests.rs`.

test("cancel reaches a running request", () => {
  const r = new RequestRegistry();
  const signal = r.begin(1);
  assert.equal(signal.aborted, false);
  r.cancel(1);
  assert.equal(signal.aborted, true);
  assert.equal((signal.reason as Error).name, "AbortError");
});

test("a cancel before begin cancels the request when it begins, once", () => {
  const r = new RequestRegistry();
  r.cancel(7);
  assert.equal(r.begin(7).aborted, true);
  assert.equal(r.begin(7).aborted, false, "only once: the id is not cancelled for good");
  assert.equal(r.begin(8).aborted, false);
});

test("early cancels are bounded", () => {
  const max = 1024;
  const r = new RequestRegistry();
  for (let i = 0; i < max + 10; i++) r.cancel(i);
  assert.equal(r.earlyCount, max);
  assert.equal(r.begin(0).aborted, false, "the oldest were dropped");
  assert.equal(r.begin(max + 9).aborted, true);
});

test("early cancels expire after the TTL", () => {
  let now = 0;
  const r = new RequestRegistry({ earlyCancelTtlMs: 1000, now: () => now });
  r.cancel(5);
  now = 1001;
  assert.equal(r.begin(5).aborted, false);
});

test("a finished request is not cancelled again", () => {
  const r = new RequestRegistry();
  const signal = r.begin(3);
  r.end(3);
  r.cancel(3);
  assert.equal(signal.aborted, false);
});

test("beginning an id twice cancels the older request", () => {
  const r = new RequestRegistry();
  const first = r.begin(9);
  const second = r.begin(9);
  assert.equal(first.aborted, true);
  assert.equal(second.aborted, false);
});

test("nextRequestId increments from a random start", () => {
  const a = nextRequestId();
  const b = nextRequestId();
  assert.equal(b, a + 1);
  assert.ok(a >= 1 && a < 0x7000_0000 + 1 + 1000);
});
