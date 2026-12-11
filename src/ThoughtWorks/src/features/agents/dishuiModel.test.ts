import { describe, expect, it } from "vitest";
import type { AgentPermissionOption } from "@/bindings";
import { permissionChoices, planStatus, runStatus, thoughtSteps } from "./dishuiModel";

const opt = (id: string, kind: string): AgentPermissionOption => ({ id, name: id, kind });

describe("dishui mapping", () => {
  it("splits a thought into reasoning steps, the last one running while it streams", () => {
    expect(thoughtSteps("Read the lexer.\n\n  \n\nThen fix it.", true).map((s) => [s.title, s.status])).toEqual([
      ["Read the lexer.", "completed"],
      ["Then fix it.", "running"],
    ]);
    expect(thoughtSteps("One", false)[0]!.status).toBe("completed");
    expect(thoughtSteps("  ", true)).toEqual([]);
  });

  it("maps plan statuses", () => {
    expect(["pending", "in_progress", "completed", "other"].map(planStatus)).toEqual([
      "pending",
      "running",
      "completed",
      "pending",
    ]);
  });

  it("puts allow options in the card, reject once on the Reject button, allow once preselected", () => {
    const c = permissionChoices([
      opt("always", "allow_always"),
      opt("once", "allow_once"),
      opt("no", "reject_once"),
      opt("never", "reject_always"),
    ]);
    expect(c.choices.map((o) => o.id)).toEqual(["always", "once", "never"]);
    expect(c.reject?.id).toBe("no");
    expect(c.initial).toBe("once");
  });

  it("without a rejecting option Reject cancels; with only reject options the card has none to pick", () => {
    expect(permissionChoices([opt("ok", "allow_always")])).toMatchObject({ reject: null, initial: "ok" });
    const onlyReject = permissionChoices([opt("no", "reject_once")]);
    expect(onlyReject.choices).toEqual([]);
    expect(onlyReject.initial).toBeUndefined();
  });

  it("preserves an opaque reject-always ID on the reject button when it is the only option", () => {
    const never = opt("provider:deny:session-42", "reject_always");
    expect(permissionChoices([never])).toEqual({
      choices: [],
      reject: never,
      initial: undefined,
    });
  });

  it("maps task statuses onto run card statuses", () => {
    expect(runStatus("needsInput")).toBe("waiting");
    expect(runStatus("limited")).toBe("failed");
    expect(runStatus("starting")).toBe("queued");
    expect(runStatus("ready")).toBe("done");
  });
});
