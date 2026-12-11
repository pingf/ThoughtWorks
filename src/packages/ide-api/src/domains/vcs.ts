/** Git commands (OpenIDEA `src-tauri/src/commands/vcs.rs`, `ide-host/src/ops/vcs/commands.rs`). */
import { domain } from "../runtime/define.ts";
import type { Branch, BranchInfo_Serialize, ChangedFile, Commit_Serialize, LogQuery, VcsRoot } from "../types/vcs.ts";

const { fallible } = domain("vcs");

export const vcsCommands = {
  /** The project's repositories, the primary one first. */
  vcsRoots: fallible<[], VcsRoot[]>("vcs_roots", []),
  vcsBranchInfo: fallible<[repo: string | null], BranchInfo_Serialize>("vcs_branch_info", ["repo"]),
  vcsLog: fallible<[repo: string | null, query: LogQuery], Commit_Serialize[]>("vcs_log", ["repo", "query"]),
  vcsCommitFiles: fallible<[repo: string | null, commit: string], ChangedFile[]>("vcs_commit_files", ["repo", "commit"]),
  vcsBranches: fallible<[repo: string | null], Branch[]>("vcs_branches", ["repo"]),
  /** `git config --get <key>` in the project repository; `None` when unset. */
  vcsConfigGet: fallible<[repo: string | null, key: string], string | null>("vcs_config_get", ["repo", "key"]),
  vcsTags: fallible<[repo: string | null], string[]>("vcs_tags", ["repo"]),
};
