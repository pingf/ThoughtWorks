/**
 * One-line command definitions with the exact calling convention of
 * tauri-specta bindings: positional parameters become a camelCase argument
 * object (`vcsLog(repo, query)` → `invoke("vcs_log", { repo, query })`);
 * fallible commands resolve with `Result<T>`, infallible ones with `T`.
 *
 * Each function also carries metadata (see `COMMANDS`) for contract tests
 * and documentation; generated bindings will not, so nothing at runtime
 * depends on it.
 */
import type { IdeError } from "../types/core.ts";
import { IpcError, isIdeError, typedError, type Result } from "./errors.ts";
import { invoke } from "./invoke.ts";

/** One argument name per positional parameter (length-checked against the tuple). */
export type ParamNames<A extends unknown[]> = { readonly [K in keyof A]: string };

export interface CommandOptions {
  /** Parameters that are `Channel<T>` (streaming). */
  channels?: readonly string[];
}

export interface CommandMeta {
  /** Backend command name (snake_case). */
  readonly cmd: string;
  /** Argument names (camelCase), in parameter order. */
  readonly params: readonly string[];
  /** Returns `IdeResult<T>` in Rust → `Promise<Result<T>>` here. */
  readonly fallible: boolean;
  /** Streaming parameters (`Channel<T>`). */
  readonly channels: readonly string[];
  readonly streaming: boolean;
  /** Takes a UI-allocated `request: RequestId` (cancel with `cancel_request`). */
  readonly cancellable: boolean;
  readonly domain: string;
}

const META = new WeakMap<object, CommandMeta>();

/** The metadata of a command function defined here (undefined for generated bindings). */
export function commandMeta(f: unknown): CommandMeta | undefined {
  return typeof f === "function" ? META.get(f) : undefined;
}

function argsOf(params: readonly string[], values: readonly unknown[]): Record<string, unknown> | undefined {
  if (params.length === 0) return undefined;
  const args: Record<string, unknown> = {};
  params.forEach((name, i) => {
    args[name] = values[i];
  });
  return args;
}

function register<F extends object>(f: F, domain: string, cmd: string, params: readonly string[], fallible: boolean, options: CommandOptions): F {
  const channels = Object.freeze([...(options.channels ?? [])]);
  for (const c of channels) {
    if (!params.includes(c)) throw new Error(`ide-api: ${cmd}: channel ${c} is not a parameter`);
  }
  META.set(
    f,
    Object.freeze({
      cmd,
      params: Object.freeze([...params]),
      fallible,
      channels,
      streaming: channels.length > 0,
      cancellable: params.includes("request"),
      domain,
    }),
  );
  return f;
}

/** A command returning `IdeResult<R>`: resolves with `Result<R>` (`call()` unwraps it). */
export function fallible<A extends unknown[], R>(
  cmd: string,
  params: ParamNames<A>,
  options: CommandOptions = {},
  domain = "misc",
): (...args: A) => Promise<Result<R>> {
  const names = params as readonly string[];
  const f = (...args: A) => typedError<R, IdeError>(invoke<R>(cmd, argsOf(names, args)));
  return register(f, domain, cmd, names, true, options);
}

/**
 * A command returning `R` directly. Over IPC it never fails; transports that
 * can (HTTP: backend unreachable) reject, and that rejection is an `IpcError`.
 */
export function infallible<A extends unknown[], R>(
  cmd: string,
  params: ParamNames<A>,
  options: CommandOptions = {},
  domain = "misc",
): (...args: A) => Promise<R> {
  const names = params as readonly string[];
  const f = (...args: A) =>
    invoke<R>(cmd, argsOf(names, args)).catch((e: unknown) => {
      throw isIdeError(e) ? new IpcError(e) : e;
    });
  return register(f, domain, cmd, names, false, options);
}

/** `fallible` / `infallible` bound to a domain name, for one-line definitions per domain file. */
export function domain(name: string) {
  return {
    fallible: <A extends unknown[], R>(cmd: string, params: ParamNames<A>, options?: CommandOptions) =>
      fallible<A, R>(cmd, params, options, name),
    infallible: <A extends unknown[], R>(cmd: string, params: ParamNames<A>, options?: CommandOptions) =>
      infallible<A, R>(cmd, params, options, name),
  };
}

/** Alias of `fallible`: most commands return `IdeResult<T>`. */
export const defineCommand = fallible;
