/**
 * Results and errors of the IPC boundary, as OpenIDEA's `platform/ipc.ts` and
 * the tauri-specta runtime (`typedError`) define them.
 */
import { ERROR_KINDS, type ErrorKind, type IdeError } from "../types/core.ts";

/** A fallible command's result (tauri-specta). */
export type Result<T> = { status: "ok"; data: T } | { status: "error"; error: IdeError };

export class IpcError extends Error {
  readonly kind: IdeError["kind"];
  readonly data?: IdeError["data"];
  constructor(error: IdeError) {
    super(error.message);
    this.name = "IpcError";
    this.kind = error.kind;
    if (error.data !== undefined) this.data = error.data;
  }
}

/** Unwraps a fallible command result: `await call(commands.docOpen(path))`. */
export async function call<T>(result: Promise<Result<T>>): Promise<T> {
  const r = await result;
  if (r.status === "error") throw new IpcError(r.error);
  return r.data;
}

export function isCancelled(e: unknown): boolean {
  return e instanceof IpcError && e.kind === "cancelled";
}

/** Backend `unavailable` message when servers run but none has the feature: "jdtls doesn't support inline completion". */
const LACKS_FEATURE = /^\S.* doesn't support \S.*$/;

/**
 * What to tell the user when a language-server feature is `unavailable`: the
 * running server that lacks it, so a working server doesn't read as missing;
 * `fallback` when no server is running.
 */
export function unavailableText(e: unknown, fallback = "No language server available"): string {
  return e instanceof IpcError && e.kind === "unavailable" && LACKS_FEATURE.test(e.message) ? e.message : fallback;
}

const KINDS = new Set<string>(ERROR_KINDS);

/** Whether `v` has the `IdeError` wire shape (`{ kind, message }` with a known kind). */
export function isIdeError(v: unknown): v is IdeError {
  return (
    typeof v === "object" &&
    v !== null &&
    typeof (v as IdeError).kind === "string" &&
    KINDS.has((v as IdeError).kind) &&
    typeof (v as IdeError).message === "string"
  );
}

export function ideError(kind: ErrorKind, message: string): IdeError {
  return { kind, message };
}

/**
 * The tauri-specta runtime: a rejection with a plain value is the command's
 * `IdeError`; an `Error` is an IPC failure and propagates.
 */
export async function typedError<T, E = IdeError>(
  result: Promise<T>,
): Promise<{ status: "ok"; data: T } | { status: "error"; error: E }> {
  try {
    return { status: "ok", data: await result };
  } catch (e) {
    if (e instanceof Error) throw e;
    return { status: "error", error: e as E };
  }
}

/**
 * What a backend implementation threw, as the `IdeError` that crosses the wire:
 * `IdeError`-shaped values and `IpcError`s keep their kind, an `AbortError`
 * (from `signal.throwIfAborted()`) is `cancelled`, anything else `internal`.
 */
export function toIdeError(e: unknown): IdeError {
  if (e instanceof IpcError) return e.data !== undefined ? { kind: e.kind, message: e.message, data: e.data } : { kind: e.kind, message: e.message };
  if (isIdeError(e)) return e.data !== undefined ? { kind: e.kind, message: e.message, data: e.data } : { kind: e.kind, message: e.message };
  if (typeof e === "object" && e !== null && (e as { name?: unknown }).name === "AbortError") {
    return { kind: "cancelled", message: "cancelled" };
  }
  if (e instanceof Error) return { kind: "internal", message: e.message };
  return { kind: "internal", message: String(e) };
}
