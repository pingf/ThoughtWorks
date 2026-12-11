/**
 * `commands`: the hand-written core subset of OpenIDEA's generated bindings
 * (same names, parameters, order and result types). Replace this module with
 * a tauri-specta `bindings.ts` once the Rust backend exists.
 */
import { commandMeta, type CommandMeta } from "../runtime/define.ts";
import { appCommands } from "./app.ts";
import { dbCommands } from "./db.ts";
import { docCommands } from "./doc.ts";
import { fsCommands } from "./fs.ts";
import { searchCommands } from "./search.ts";
import { vcsCommands } from "./vcs.ts";

export const commands = {
  ...appCommands,
  ...fsCommands,
  ...docCommands,
  ...vcsCommands,
  ...dbCommands,
  ...searchCommands,
};

export type Commands = typeof commands;
export type CommandName = keyof Commands;

export type CommandInfo = CommandMeta & {
  /** Frontend function name (camelCase key of `commands`). */
  readonly name: string;
};

/**
 * Metadata of every command: backend name, argument names in order,
 * fallible / streaming / cancellable. For backend contract tests and docs.
 */
export const COMMANDS: readonly CommandInfo[] = Object.freeze(
  Object.entries(commands).map(([name, f]) => {
    const meta = commandMeta(f);
    if (!meta) throw new Error(`ide-api: ${name} has no metadata`);
    return Object.freeze({ name, ...meta });
  }),
);

/** `COMMANDS` by backend command name. */
export const COMMANDS_BY_CMD: ReadonlyMap<string, CommandInfo> = new Map(COMMANDS.map((c) => [c.cmd, c]));
