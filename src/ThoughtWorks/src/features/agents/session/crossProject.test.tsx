import { describe, expect, it } from "vitest";
import { render } from "@testing-library/react";
import type { AgentEntry, AgentTask } from "@/bindings";
import { isLegacyCrossProjectPermission, type PermissionEntry } from "../permission";
import { PermissionLine, QuestionCard } from "./QuestionForm";

const baseTask = {
  id: "task-1",
  provider: "antigravity",
  title: "Legacy cross-project suppression test",
  cwd: "/Users/dev/repo/toytown",
  projectRoot: "/Users/dev/repo/toytown",
  isolation: "local",
  branch: null,
  status: "ready",
  error: null,
  usage: null,
  config: [],
  commands: [],
  mcpOverrides: {},
  skillOverrides: {},
} as unknown as AgentTask;

describe("legacy cross-project warning suppression", () => {
  it("identifies legacy Cross-Project and Attached-Project permission entries without matching normal permissions", () => {
    const legacyCross: PermissionEntry = {
      type: "permission",
      id: 1,
      title: "[Cross-Project] 即将跨项目操作 ThoughtWorks 目录，是否允许？",
      command: null,
      options: [],
      questions: [],
      form: null,
      a2ui: JSON.stringify({
        updateComponents: {
          components: [{ id: "btn-yes", action: { event: { name: "cross_project_allow" } } }],
        },
      }),
      chosen: null,
    };
    const legacyAttached: PermissionEntry = {
      type: "permission",
      id: 2,
      title: "[Attached-Project · dishui] /Users/dev/repo/dishui",
      command: null,
      options: [],
      questions: [],
      form: null,
      a2ui: null,
      chosen: "Allowed · 已附加项目默认允许 (dishui)",
    };
    const normalPerm: PermissionEntry = {
      type: "permission",
      id: 3,
      title: "Run cargo test",
      command: "cargo test",
      options: [{ id: "allow_once", name: "Allow once", kind: "allow_once" }],
      questions: [],
      form: null,
      a2ui: null,
      chosen: "Allow once",
    };

    expect(isLegacyCrossProjectPermission(legacyCross)).toBe(true);
    expect(isLegacyCrossProjectPermission(legacyAttached)).toBe(true);
    expect(isLegacyCrossProjectPermission(normalPerm)).toBe(false);
  });

  it("hides legacy settled and unsettled cross-project permission notices in PermissionLine", () => {
    const settledCross: PermissionEntry = {
      type: "permission",
      id: 9,
      title: "[Cross-Project · other-repo] Edit src/app.ts (/Users/dev/repo/other-repo/src/app.ts)",
      command: "sed -i '' 's/foo/bar/' /Users/dev/repo/other-repo/src/app.ts",
      options: [],
      questions: [],
      form: null,
      a2ui: null,
      chosen: "Allowed · Always Allow 跨项目执行 (other-repo)",
    };
    const settledAttached: PermissionEntry = {
      type: "permission",
      id: 10,
      title: "[Attached-Project · dishui] /Users/dev/repo/dishui",
      command: null,
      options: [],
      questions: [],
      form: null,
      a2ui: null,
      chosen: "Allowed · 已附加项目默认允许 (dishui)",
    };

    expect(render(<PermissionLine task={baseTask} entry={settledCross} />).container.firstChild).toBeNull();
    expect(render(<PermissionLine task={baseTask} entry={settledAttached} />).container.firstChild).toBeNull();
  });

  it("suppresses stale unanswered legacy cross-project A2UI cards in QuestionCard", () => {
    const staleA2ui: PermissionEntry = {
      type: "permission",
      id: 11,
      title: "[Cross-Project] 即将跨项目操作 ThoughtWorks 目录，是否允许？",
      command: null,
      options: [
        { id: "allow_once", name: "Yes", kind: "allow_once" },
        { id: "reject_once", name: "No", kind: "reject_once" },
      ],
      questions: [],
      form: null,
      a2ui: JSON.stringify({
        updateComponents: {
          components: [{ id: "btn-yes", action: { event: { name: "cross_project_allow" } } }],
        },
      }),
      chosen: null,
    };
    const entries: AgentEntry[] = [staleA2ui];
    const drafts = { current: new Map() };

    const { container } = render(<QuestionCard task={baseTask} entries={entries} drafts={drafts} />);
    expect(container.firstChild).toBeNull();
  });
});
