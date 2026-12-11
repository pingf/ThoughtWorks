import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { act, cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import type { AgentAuthStatus } from "@/bindings";
import { CursorStatusBar } from "./CursorStatusBar";
import { useAgents } from "./store";

const mockAuthStatus = vi.fn<(provider: string) => Promise<{ status: "ok"; data: AgentAuthStatus }>>();
const mockAuthenticate = vi.fn<
  (provider: string, methodId: string) => Promise<{ status: "ok"; data: AgentAuthStatus }>
>();
const mockLogout = vi.fn<(provider: string) => Promise<{ status: "ok"; data: null }>>();

vi.mock("@/platform/ipc", async () => {
  const actual = await vi.importActual<typeof import("@/platform/ipc")>("@/platform/ipc");
  return {
    ...actual,
    commands: {
      ...actual.commands,
      agentAuthStatus: (provider: string) => mockAuthStatus(provider),
      agentAuthenticate: (provider: string, methodId: string) => mockAuthenticate(provider, methodId),
      agentLogout: (provider: string) => mockLogout(provider),
    },
  };
});

describe("Cursor native support", () => {
  beforeEach(() => {
    mockAuthStatus.mockReset();
    mockAuthenticate.mockReset();
    mockLogout.mockReset();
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

  it("loads Cursor account, tier, and version, and supports refreshing and signing out", async () => {
    const status: AgentAuthStatus = {
      provider: "cursor",
      authenticated: true,
      tier: "Pro",
      account: "alice@example.com",
      version: "2026.11.11-043ef28",
      canLogout: true,
      methods: [{ id: "cursor_login", name: "Log in with Cursor", description: null }],
      limits: [],
    };
    mockAuthStatus.mockResolvedValueOnce({ status: "ok", data: status }).mockResolvedValueOnce({
      status: "ok",
      data: { ...status, tier: "Ultra" },
    });
    mockLogout.mockResolvedValue({ status: "ok", data: null });

    render(<CursorStatusBar />);

    await waitFor(() => expect(screen.getByText("Cursor Pro")).toBeVisible());
    expect(screen.getByText("alice@example.com")).toBeVisible();
    expect(screen.getByText("v2026.11.11-043ef28")).toBeVisible();

    await act(async () => {
      fireEvent.click(screen.getByRole("button", { name: "Refresh account status" }));
    });
    await waitFor(() => expect(screen.getByText("Cursor Ultra")).toBeVisible());

    await act(async () => {
      fireEvent.click(screen.getByRole("button", { name: "Sign Out" }));
    });
    await waitFor(() => expect(screen.getByText("Not signed in")).toBeVisible());
    expect(screen.queryByText("alice@example.com")).toBeNull();
    expect(mockLogout).toHaveBeenCalledWith("cursor");
  });

  it("supports in-IDE sign-in when unauthenticated", async () => {
    mockAuthStatus.mockResolvedValue({
      status: "ok",
      data: {
        provider: "cursor",
        authenticated: false,
        tier: null,
        account: null,
        version: "2026.11.11-043ef28",
        canLogout: true,
        methods: [
          {
            id: "cursor_login",
            name: "Log in with Cursor",
            description: "Sign in with your Cursor account in a browser",
          },
        ],
        limits: [],
      },
    });
    mockAuthenticate.mockResolvedValue({
      status: "ok",
      data: {
        provider: "cursor",
        authenticated: true,
        tier: "Pro",
        account: "bob@example.com",
        version: "2026.11.11-043ef28",
        canLogout: true,
        methods: [{ id: "cursor_login", name: "Log in with Cursor", description: null }],
        limits: [],
      },
    });

    render(<CursorStatusBar />);

    await waitFor(() => expect(screen.getByText("Not signed in")).toBeVisible());
    await act(async () => {
      fireEvent.click(screen.getByRole("button", { name: "Sign In" }));
    });

    expect(mockAuthenticate).toHaveBeenCalledWith("cursor", "cursor_login");
    await waitFor(() => expect(screen.getByText("Cursor Pro")).toBeVisible());
    expect(screen.getByText("bob@example.com")).toBeVisible();
  });
});
