import type { Page } from "@playwright/test";
import { expect, test } from "./fixtures";

// Browser mode has no agents backend (`connect()` returns outside Tauri): the spec seeds the
// agents store with a task and serves its `agent_*` commands, then checks that the session
// view draws with the dishui AI components (`.dishui-ai-*`).

const TASK = "e2e-dishui";

/** Installs the routes and the task; `agent_entries` answers once `window.__releaseEntries()` runs. */
async function seedAgents(page: Page, status: "running" | "needsInput" = "needsInput") {
  await page.evaluate(
    async ({ TASK, status }) => {
      const w = window as unknown as {
        __agentCalls: Array<{ cmd: string; args: unknown }>;
        __releaseEntries: () => void;
      };
      w.__agentCalls = [];
      let release!: () => void;
      const released = new Promise<void>((r) => (release = r));
      w.__releaseEntries = release;
      const entries = [
        { type: "user", text: "Fix the lexer", attachments: [], sentMs: Date.now() - 4000, doneMs: null, steered: false },
        { type: "thought", text: "The lexer drops the last token.\n\nCheck the loop bound." },
        {
          type: "tool",
          id: "read-1",
          title: "Read src/lexer.rs",
          kind: "read",
          status: "completed",
          locations: [],
          output: "fn lex(input: &str) -> Vec<Token> { … }",
          diffs: [],
        },
        { type: "tool", id: "run-1", title: "cargo test", kind: "execute", status: "running", locations: [], output: null, diffs: [] },
        {
          type: "plan",
          items: [
            { content: "Read the lexer", status: "completed" },
            { content: "Fix the loop bound", status: "in_progress" },
            { content: "Run the tests", status: "pending" },
          ],
        },
        { type: "agent", text: "The loop stops one token early; fixing the bound." },
        {
          type: "permission",
          id: 3,
          title: "Edit src/lexer.rs",
          chosen: null,
          options: [
            { id: "allow", name: "Allow", kind: "allow_once" },
            { id: "always", name: "Always Allow", kind: "allow_always" },
            { id: "reject", name: "Reject", kind: "reject_once" },
          ],
        },
      ];
      const { setInvokeRoute } = await import(/* @vite-ignore */ "/src/platform/tauriCore.ts");
      setInvokeRoute((cmd: string, args?: unknown) => {
        if (!cmd.startsWith("agent_") && cmd !== "vcs_branch_info") return null;
        w.__agentCalls.push({ cmd, args });
        switch (cmd) {
          case "agent_entries":
            return released.then(() => entries);
          case "agent_changes":
            return Promise.resolve([
              { path: "/acme-api/src/lexer.rs", relPath: "src/lexer.rs", kind: "modified", added: 3, removed: 1 },
            ]);
          case "agent_commands":
            return Promise.resolve([]);
          case "agent_respond":
            return Promise.resolve(null);
          case "vcs_branch_info":
            return Promise.resolve({ head: "main", headCommit: null });
          default:
            return Promise.resolve(null);
        }
      });
      const { useAgents } = await import(/* @vite-ignore */ "/src/features/agents/store.ts");
      const task: import("../src/bindings").AgentTask = {
        id: TASK,
        title: "Fix the lexer",
        provider: "claude",
        model: "opus",
        status,
        isolation: "local",
        cwd: "/acme-api",
        branch: null,
        base: null,
        baseCommit: null,
        error: null,
        createdMs: Date.now() - 60_000,
        updatedMs: Date.now(),
        config: [],
        commands: [],
        usage: null,
        queue: [],
      };
      useAgents.setState({ loaded: true, error: null, tasks: new Map([[TASK, task]]) });
      const { executeAction } = await import(/* @vite-ignore */ "/src/platform/actions.ts");
      await executeAction("agents.showToolWindow");
    },
    { TASK, status },
  );
}

const releaseEntries = (page: Page) =>
  page.evaluate(() => (window as unknown as { __releaseEntries: () => void }).__releaseEntries());

test("agent session renders thinking, tool calls, plan, approval and loading with DishUI AI components", async ({
  workbench: page,
}) => {
  await seedAgents(page);
  // The Agents tool window lists the task; activating it opens the session tab.
  await page.getByRole("tree", { name: "Agent tasks" }).getByText("Fix the lexer").click();
  // Only the session tab draws these components.
  const session = page.locator("body");

  // Loading: the conversation is fetched.
  const loading = session.locator(".dishui-ai-loading").first();
  await expect(loading).toBeVisible();
  await expect(loading).toHaveAttribute("role", "status");
  await releaseEntries(page);

  // Thinking: collapsed reasoning trace; opening it shows its steps.
  const thinking = session.locator(".dishui-ai-thinking");
  await expect(thinking).toHaveCount(1);
  await thinking.locator(".dishui-ai-thinking__header").click();
  await expect(thinking.locator(".dishui-ai-thinking__step")).toHaveCount(2);
  await expect(thinking).toContainText("Check the loop bound.");

  // Tool calls: a chip per call with its status; the output opens under it.
  const chips = session.locator(".dishui-ai-tool-chips__item");
  await expect(chips).toHaveCount(2);
  await expect(chips.nth(0)).toHaveClass(/dishui-ai-tool-chips__item--completed/);
  await expect(chips.nth(1)).toHaveClass(/dishui-ai-tool-chips__item--running/);
  await chips.nth(0).locator(".dishui-ai-tool-chips__chip").click();
  await expect(chips.nth(0).locator(".dishui-ai-tool-chips__detail")).toBeVisible();
  await expect(chips.nth(0).locator(".dishui-ai-tool-chips__detail")).toContainText("fn lex");

  // Plan: task rows with one row per entry and its status.
  const plan = session.locator(".dishui-ai-task-rows");
  await expect(plan.locator(".dishui-ai-task-rows__task")).toHaveCount(3);
  await expect(plan.locator(".dishui-ai-task-rows__task--running")).toContainText("Fix the loop bound");

  // Reply in the streaming shell.
  await expect(session.locator(".dishui-ai-streaming")).toContainText("one token early");

  // Permission: approval card; picking an option and approving answers the backend.
  const card = page.getByRole("alert", { name: "Edit src/lexer.rs" }).locator(".dishui-ai-approval-card");
  await expect(card).toBeVisible();
  await expect(card.getByRole("radio", { name: /^Allow/ })).toHaveAttribute("aria-checked", "true");
  await card.getByRole("radio", { name: /Always Allow/ }).click();
  await card.getByRole("button", { name: "Always Allow" }).click();
  await expect
    .poll(() =>
      page.evaluate(() =>
        (window as unknown as { __agentCalls: Array<{ cmd: string; args: unknown }> }).__agentCalls.filter(
          (c) => c.cmd === "agent_respond",
        ),
      ),
    )
    .toEqual([{ cmd: "agent_respond", args: { task: TASK, permission: 3, option: "always" } }]);
});

test("a running agent task shows the DishUI working state and a live reply", async ({ workbench: page }) => {
  await seedAgents(page, "running");
  await page.getByRole("tree", { name: "Agent tasks" }).getByText("Fix the lexer").click();
  await releaseEntries(page);
  // The open permission keeps the working row away; once answered (entry updated), it shows.
  await page.evaluate(async (TASK) => {
    const { useAgents } = await import(/* @vite-ignore */ "/src/features/agents/store.ts");
    const s = useAgents.getState();
    const entries = s.entries.get(TASK)!.filter((e: { type: string }) => e.type !== "permission");
    useAgents.setState({ entries: new Map(s.entries).set(TASK, entries) });
  }, TASK);
  await expect(page.locator(".dishui-ai-streaming--live")).toContainText("one token early");
  const working = page.locator(".dishui-ai-loading", { hasText: "Working…" });
  await expect(working).toBeVisible();
  await expect(working.locator(".dishui-ai-loading__elapsed")).toHaveText(/\d/);
  await expect(page.locator(".dishui-ai-approval-card")).toHaveCount(0);
});
