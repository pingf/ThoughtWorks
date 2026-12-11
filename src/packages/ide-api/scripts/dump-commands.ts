/**
 * Prints `COMMANDS` as JSON (for backend contract tests: e.g. a Rust test
 * that checks every `cmd` is registered and takes exactly `params`).
 *
 *   npm run commands:json > commands.json
 */
import { COMMANDS } from "../src/index.ts";

process.stdout.write(`${JSON.stringify(COMMANDS, null, 2)}\n`);
