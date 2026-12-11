/** Git types (ThoughtWorks `bindings.ts`: `VcsRoot`, `BranchInfo`, `Branch`, `LogQuery`, `LogOrder`, `Commit`, `ChangedFile`). */
import type { IpcPath, RequestId } from "./core.ts";

export type VcsKind = "git" | "perforce" | "subversion";

export type VcsRoot = {
  /** Worktree root. */
  root: IpcPath;
  /** Root owning branch / repository metadata. */
  branchRoot: IpcPath;
  kind: VcsKind;
  /** Merge / rebase / cherry-pick / revert in progress. */
  operation: string | null;
  interactiveRebase?: boolean;
  /** Current branch; `None` when HEAD is detached (or unreadable). */
  head: string | null;
  /** HEAD commit; `None` before the first commit. */
  headCommit: string | null;
  shallow?: boolean;
  lfs?: boolean;
  uninitializedSubmodules?: string[];
  hasRemotes?: boolean | null;
  resolvedConflicts?: IpcPath[];
  unavailable?: boolean;
};

export type UpstreamTracking = {
  remote: string;
  branch: string;
};

export type TrackedTip = {
  tracking: UpstreamTracking;
  commit: string;
};

export type OutgoingCommits = {
  remote: string;
  branch: string;
  reference: string;
  count: number;
};

export type HistoryTip = {
  branch: string | null;
  commit: string;
};

export type RebaseState = {
  original: HistoryTip;
  onto: string;
};

export type BranchInfo_Serialize = {
  /** `None` when HEAD is detached. */
  head: string | null;
  headCommit: string | null;
  upstream: string | null;
  upstreamTracking?: UpstreamTracking | null;
  trackedTip?: TrackedTip | null;
  ahead: number;
  behind: number;
  outgoing?: OutgoingCommits | null;
  /** Merge / rebase / cherry-pick in progress. */
  operation: string | null;
  rebase?: RebaseState | null;
};

export type BranchInfo_Deserialize = {
  head: string | null;
  headCommit: string | null;
  upstream: string | null;
  upstreamTracking?: UpstreamTracking | null;
  trackedTip?: TrackedTip | null;
  ahead: number;
  behind: number;
  outgoing?: OutgoingCommits | null;
  operation: string | null;
  rebase?: RebaseState | null;
};

export type BranchInfo = BranchInfo_Serialize | BranchInfo_Deserialize;

export type Branch = {
  name: string;
  remote: boolean;
  current: boolean;
  upstream: string | null;
  trackedTip?: TrackedTip | null;
  ahead: number;
  behind: number;
  outgoing?: OutgoingCommits | null;
  lastCommitMs: number | null;
  /** Tip commit id. */
  commit?: string;
};

export type LogOrder =
  /** `--topo-order`: lines of history are not intermixed. */
  | "topo"
  /** `--date-order`: commit time, but never a parent before its children. */
  | "date"
  | "standard";

export type LogQuery = {
  speedSearch?: string | null;
  searchFields?: string[];
  seek?: string | null;
  retainUntil?: string | null;
  branch: string | null;
  path: IpcPath | null;
  paths?: IpcPath[];
  follow?: boolean;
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
  ranges?: string[];
  /** `text` is a regular expression (Log filter `.*`). */
  textRegex?: boolean;
  /** `text` matches case-sensitively (Log filter `Cc`). */
  textMatchCase?: boolean;
  /** More starting revisions next to `branch` (Log Branch filter with several branches). */
  branches?: string[];
  /** More author needles next to `author`; a commit matches any of them (Log User filter). */
  authors?: string[];
  authorsExact?: boolean;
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
  request?: RequestId | null;
  summaryOnly?: boolean;
  stopAt?: string | null;
};

export type Commit_Serialize = {
  id: string;
  shortId: string;
  parents: string[];
  graphParents?: string[] | null;
  graphDashed?: boolean[];
  historyPath?: string | null;
  logPosition?: number | null;
  logTotal?: number | null;
  logMergeTimeMs?: number | null;
  graphBoundaryParents?: string[];
  onCurrentBranch?: boolean | null;
  author: string;
  email: string;
  committer: string;
  committerEmail: string;
  timeMs: number | null;
  summary: string;
  message: string;
  messageTruncated: boolean;
  refs: string[];
  /** Committer time (Log › View Options › Commit Timestamp). */
  commitTimeMs: number | null;
  dashed?: boolean[];
};

export type Commit_Deserialize = {
  id: string;
  shortId: string;
  parents: string[];
  graphParents?: string[] | null;
  graphDashed?: boolean[];
  historyPath?: string | null;
  logPosition?: number | null;
  logTotal?: number | null;
  logMergeTimeMs?: number | null;
  graphBoundaryParents?: string[];
  onCurrentBranch?: boolean | null;
  author: string;
  email: string;
  committer?: string;
  committerEmail?: string;
  timeMs: number | null;
  summary: string;
  message: string;
  messageTruncated?: boolean;
  refs: string[];
  commitTimeMs?: number | null;
  dashed?: boolean[];
};

export type Commit = Commit_Serialize | Commit_Deserialize;

export type ChangeKind = "added" | "modified" | "deleted" | "renamed" | "untracked" | "ignored" | "conflicted";

export type LinkTarget = "dir" | "file" | "unresolved";

export type ChangedFile = {
  path: string;
  kind: ChangeKind;
  oldPath: string | null;
  link?: LinkTarget | null;
};
