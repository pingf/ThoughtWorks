/** Git types (OpenIDEA `bindings.ts`: `VcsRoot`, `BranchInfo`, `Branch`, `LogQuery`, `LogOrder`, `Commit`, `ChangedFile`). */
import type { IpcPath } from "./core.ts";

export type VcsRoot = {
  /** Worktree root. */
  root: IpcPath;
  /** Merge / rebase / cherry-pick / revert in progress. */
  operation: string | null;
  /** Current branch; `None` when HEAD is detached (or unreadable). */
  head: string | null;
  /** HEAD commit; `None` before the first commit. */
  headCommit: string | null;
};

export type BranchInfo = {
  /** `None` when HEAD is detached. */
  head: string | null;
  headCommit: string | null;
  upstream: string | null;
  ahead: number;
  behind: number;
  /** Merge / rebase / cherry-pick in progress. */
  operation: string | null;
};

export type Branch = {
  name: string;
  remote: boolean;
  current: boolean;
  upstream: string | null;
  ahead: number;
  behind: number;
  lastCommitMs: number | null;
  /** Tip commit id. */
  commit?: string;
};

export type LogOrder =
  /** `--topo-order`: lines of history are not intermixed. */
  | "topo"
  /** `--date-order`: commit time, but never a parent before its children. */
  | "date";

export type LogQuery = {
  branch: string | null;
  path: IpcPath | null;
  author: string | null;
  text: string | null;
  /** `skip`/`limit` paginate over the filtered result; `limit == 0` means no limit. */
  skip: number;
  limit: number;
  /**
   * A revision range such as `@{u}..HEAD` (commits reachable from the right side but
   * not the left). Takes precedence over `branch`.
   */
  range?: string | null;
  /** `text` is a regular expression (Log filter `.*`). */
  textRegex?: boolean;
  /** `text` matches case-sensitively (Log filter `Cc`). */
  textMatchCase?: boolean;
  /** More starting revisions next to `branch` (Log Branch filter with several branches). */
  branches?: string[];
  /** More author needles next to `author`; a commit matches any of them (Log User filter). */
  authors?: string[];
  order?: LogOrder;
  /** Follow only the first parent of merges (`--first-parent`). */
  firstParent?: boolean;
  /** Leave out merge commits (`--no-merges`); their children link to their parents. */
  noMerges?: boolean;
  /**
   * Committer time bounds (epoch ms; `since` inclusive, `until` exclusive). Parents
   * outside the range are rewritten to their nearest shown ancestors (or dropped when
   * older), so the graph stays connected.
   */
  sinceMs?: number | null;
  untilMs?: number | null;
};

export type Commit = {
  id: string;
  shortId: string;
  parents: string[];
  author: string;
  email: string;
  timeMs: number | null;
  summary: string;
  message: string;
  refs: string[];
  /** Committer time (Log › View Options › Commit Timestamp). */
  commitTimeMs?: number | null;
};

export type ChangeKind = "added" | "modified" | "deleted" | "renamed" | "untracked" | "ignored" | "conflicted";

export type ChangedFile = {
  path: string;
  kind: ChangeKind;
  oldPath: string | null;
};
