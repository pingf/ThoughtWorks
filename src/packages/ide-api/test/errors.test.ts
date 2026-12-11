import assert from "node:assert/strict";
import { test } from "node:test";
import {
  call,
  ERROR_KINDS,
  ideError,
  IpcError,
  isCancelled,
  isIdeError,
  toIdeError,
  typedError,
  unavailableText,
  type Result,
} from "../src/index.ts";

test("call unwraps ok results", async () => {
  const r: Promise<Result<number>> = Promise.resolve({ status: "ok", data: 42 });
  assert.equal(await call(r), 42);
});

test("call throws IpcError with the kind and message of an error result", async () => {
  const r: Promise<Result<number>> = Promise.resolve({ status: "error", error: { kind: "notFound", message: "nope" } });
  await assert.rejects(call(r), (e: unknown) => {
    assert.ok(e instanceof IpcError);
    assert.equal(e.name, "IpcError");
    assert.equal(e.kind, "notFound");
    assert.equal(e.message, "nope");
    return true;
  });
});

test("isCancelled only for IpcError kind cancelled", () => {
  assert.equal(isCancelled(new IpcError({ kind: "cancelled", message: "cancelled" })), true);
  assert.equal(isCancelled(new IpcError({ kind: "io", message: "x" })), false);
  assert.equal(isCancelled({ kind: "cancelled", message: "plain" }), false);
});

test("unavailableText shows the server lacking a feature, else the fallback", () => {
  const lacks = new IpcError({ kind: "unavailable", message: "jdtls doesn't support inline completion" });
  assert.equal(unavailableText(lacks), "jdtls doesn't support inline completion");
  assert.equal(unavailableText(new IpcError({ kind: "unavailable", message: "no server" })), "No language server available");
  assert.equal(unavailableText(new Error("x"), "fallback"), "fallback");
});

test("typedError: plain rejection is the error result, Error propagates", async () => {
  assert.deepEqual(await typedError(Promise.reject({ kind: "io", message: "disk" })), {
    status: "error",
    error: { kind: "io", message: "disk" },
  });
  await assert.rejects(typedError(Promise.reject(new TypeError("bug"))), TypeError);
});

test("toIdeError maps thrown values", () => {
  assert.deepEqual(toIdeError(ideError("outOfSync", "base 1")), { kind: "outOfSync", message: "base 1" });
  assert.deepEqual(toIdeError(new IpcError({ kind: "io", message: "m" })), { kind: "io", message: "m" });
  const abort = new Error("aborted");
  abort.name = "AbortError";
  assert.equal(toIdeError(abort).kind, "cancelled");
  assert.deepEqual(toIdeError(new Error("boom")), { kind: "internal", message: "boom" });
  assert.equal(toIdeError("str").kind, "internal");
});

test("isIdeError checks the kind is known", () => {
  assert.equal(ERROR_KINDS.length, 10);
  for (const kind of ERROR_KINDS) assert.ok(isIdeError({ kind, message: "" }));
  assert.equal(isIdeError({ kind: "weird", message: "" }), false);
  assert.equal(isIdeError({ kind: "io" }), false);
});
