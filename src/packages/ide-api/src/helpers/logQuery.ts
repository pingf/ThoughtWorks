import type { LogQuery } from "../types/vcs.ts";

/** Commits per page of the Git log in OpenIDEA (`features/vcs/logStore.ts` `PAGE`). */
export const LOG_PAGE = 300;

/**
 * A complete `LogQuery`: required fields default to "no filter" (`null`),
 * `skip: 0`, `limit: LOG_PAGE`; optional ones are only sent when given.
 * `limit: 0` means no limit (backend rule).
 */
export function logQuery(partial: Partial<LogQuery> = {}): LogQuery {
  const q: LogQuery = { branch: null, path: null, author: null, text: null, skip: 0, limit: LOG_PAGE };
  for (const [k, v] of Object.entries(partial)) {
    if (v !== undefined) (q as Record<string, unknown>)[k] = v;
  }
  return q;
}
