import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { act, cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import type { AgentAuthStatus, AgentLimit } from "@/bindings";
import { limitLabel, usageLevel } from "./composerModel";
import { UsageBadge } from "./UsageBadge";
import { AntigravityStatusBar } from "./AntigravityStatusBar";
import { useAgents } from "./store";

const mockAuthStatus = vi.fn<(provider: string) => Promise<{ status: "ok"; data: AgentAuthStatus }>>();
const mockAuthenticate = vi.fn<(provider: string, methodId: string) => Promise<{ status: "ok"; data: AgentAuthStatus }>>();
const mockLogout = vi.fn<(provider: string) => Promise<{ status: "ok"; data: null }>>();
const mockRefreshLimits = vi.fn<(provider: string) => Promise<{ status: "ok"; data: AgentLimit[] }>>();

vi.mock("@/platform/ipc", async () => {
  const actual = await vi.importActual<typeof import("@/platform/ipc")>("@/platform/ipc");
  return {
    ...actual,
    commands: {
      ...actual.commands,
      agentAuthStatus: (provider: string) => mockAuthStatus(provider),
      agentAuthenticate: (provider: string, methodId: string) => mockAuthenticate(provider, methodId),
      agentLogout: (provider: string) => mockLogout(provider),
      agentRefreshLimits: (provider: string) => mockRefreshLimits(provider),
    },
  };
});

describe("Antigravity native support", () => {
  beforeEach(() => {
    mockAuthStatus.mockReset();
    mockAuthenticate.mockReset();
    mockLogout.mockReset();
    mockRefreshLimits.mockReset();
    useAgents.setState({
      authStatus: new Map(),
      authBusy: new Set(),
      authError: new Map(),
      limits: new Map(),
    });
  });

  afterEach(() => {
    cleanup();
  });

  it("formats Antigravity 5-hour and weekly quota windows cleanly", () => {
    const now = Date.UTC(2026, 10, 20, 8, 0, 0);
    const gemini5h = limitLabel(
      { window: "antigravity_gemini_5h", usedPercent: 4.27, resetsMs: now + 2 * 3600_000 + 41 * 60_000 },
      now,
    );
    expect(gemini5h.short).toBe("Gemini 5h 4%");
    expect(gemini5h.percent).toBe(4);
    expect(gemini5h.detail).toContain("Gemini 5-hour limit: 4% used");

    const claudeWeekly = limitLabel(
      { window: "antigravity_3p_weekly", usedPercent: 25, resetsMs: now + 5 * 86_400_000 },
      now,
    );
    expect(claudeWeekly.short).toBe("Claude/GPT 7d 25%");
    expect(claudeWeekly.percent).toBe(25);
  });

  it("loads tier and live quota meters, and supports refreshing quota and signing out", async () => {
    const status: AgentAuthStatus = {
      provider: "antigravity",
      authenticated: true,
      tier: "Google AI Ultra",
      version: "1.5.13",
      canLogout: true,
      methods: [{ id: "oauth-personal", name: "Log in with Google", description: null }],
      limits: [
        { window: "antigravity_gemini_5h", usedPercent: 4, resetsMs: null },
        { window: "antigravity_gemini_weekly", usedPercent: 6, resetsMs: null },
      ],
    };
    mockAuthStatus.mockResolvedValue({ status: "ok", data: status });
    mockRefreshLimits.mockResolvedValue({
      status: "ok",
      data: [{ window: "antigravity_gemini_5h", usedPercent: 12, resetsMs: null }],
    });
    mockLogout.mockResolvedValue({ status: "ok", data: null });

    render(<AntigravityStatusBar />);

    await waitFor(() => expect(screen.getByText("Google AI Ultra")).toBeVisible());
    expect(screen.getByText("v1.5.13")).toBeVisible();
    expect(screen.getByText("Gemini 5h 4%")).toBeVisible();
    expect(screen.getByText("Gemini 7d 6%")).toBeVisible();

    await act(async () => {
      fireEvent.click(screen.getByRole("button", { name: "Refresh quota" }));
    });
    await waitFor(() => expect(screen.getByText("Gemini 5h 12%")).toBeVisible());

    await act(async () => {
      fireEvent.click(screen.getByRole("button", { name: "Sign Out" }));
    });
    await waitFor(() => expect(screen.getByText("Not signed in")).toBeVisible());
    expect(mockLogout).toHaveBeenCalledWith("antigravity");
  });

  it("supports in-IDE sign-in when unauthenticated", async () => {
    mockAuthStatus.mockResolvedValue({
      status: "ok",
      data: {
        provider: "antigravity",
        authenticated: false,
        tier: null,
        version: "1.5.13",
        canLogout: true,
        methods: [
          { id: "oauth-personal", name: "Log in with Google", description: "Google account" },
          { id: "gemini-api-key", name: "Gemini API key", description: "API key" },
        ],
        limits: [],
      },
    });
    mockAuthenticate.mockResolvedValue({
      status: "ok",
      data: {
        provider: "antigravity",
        authenticated: true,
        tier: "Google AI Pro",
        version: "1.5.13",
        canLogout: true,
        methods: [{ id: "oauth-personal", name: "Log in with Google", description: "Google account" }],
        limits: [{ window: "antigravity_gemini_5h", usedPercent: 1, resetsMs: null }],
      },
    });

    render(<AntigravityStatusBar />);

    await waitFor(() => expect(screen.getByText("Not signed in")).toBeVisible());
    await act(async () => {
      fireEvent.click(screen.getByRole("button", { name: "Sign In" }));
    });

    expect(mockAuthenticate).toHaveBeenCalledWith("antigravity", "oauth-personal");
    await waitFor(() => expect(screen.getByText("Google AI Pro")).toBeVisible());
    expect(screen.getByText("Gemini 5h 1%")).toBeVisible();
  });

  it("maps usage percentages to green (<70%), yellow (70-80%), red (80-90%), and crimson (>90%) badges", () => {
    expect(usageLevel(0)).toBe("low");
    expect(usageLevel(69)).toBe("low");
    expect(usageLevel(70)).toBe("medium");
    expect(usageLevel(79)).toBe("medium");
    expect(usageLevel(80)).toBe("high");
    expect(usageLevel(90)).toBe("high");
    expect(usageLevel(91)).toBe("critical");
    expect(usageLevel(100)).toBe("critical");

    const { container } = render(
      <div>
        <UsageBadge percent={42} label="Gemini 5h 42%" />
        <UsageBadge percent={75} label="Gemini 7d 75%" />
        <UsageBadge percent={85} label="Claude/GPT 5h 85%" />
        <UsageBadge percent={95} label="Claude/GPT 7d 95%" />
      </div>,
    );
    const levels = [...container.querySelectorAll("[data-usage-level]")].map((el) =>
      el.getAttribute("data-usage-level"),
    );
    expect(levels).toEqual(["low", "medium", "high", "critical"]);
  });
});
