// @vitest-environment jsdom
import { act, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { expect, it, vi } from "vitest";
import type { Bridge } from "./bridge";

it("activates, draws a media frame, displays setup progress, and confirms browser actions", async () => {
  let listen: (text: string) => void;
  let draw: Parameters<NonNullable<Bridge["media"]>["subscribe"]>[1];
  const emit = (data: object) => listen(JSON.stringify(data));
  const forwarded: string[] = [];
  const paint = vi.fn();
  const unload = vi.fn();
  const close = vi.fn();
  vi.spyOn(HTMLCanvasElement.prototype, "getContext").mockReturnValue({ drawImage: paint } as unknown as ReturnType<
    HTMLCanvasElement["getContext"]
  >);
  vi.stubGlobal(
    "ResizeObserver",
    class {
      observe() {}
      disconnect() {}
    },
  );
  window.tw = {
    onMessage(fn) {
      listen = fn;
    },
    media: {
      subscribe(channel, fn) {
        expect(channel).toBe("live");
        draw = fn;
        return unload;
      },
    },
    postMessage(raw) {
      const data = JSON.parse(raw);
      forwarded.push(data.type);
      queueMicrotask(() => {
        if (data.type === "licenseStatus" || data.type === "activateLicense") {
          emit({ type: "license", viewId: data.viewId, valid: data.type === "activateLicense" });
          return;
        }
        if (data.type === "ready") emit({ type: "lock", state: "AgentLocked", holder: "Agent" });
        if (data.type === "forceUnlock") emit({ type: "lock", state: "TakenOver" });
        emit({ type: "controlResult", requestId: data.requestId });
      });
    },
  };

  try {
    vi.resetModules();
    const { App } = await import("./App");
    const mounted = render(<App />);
    const activate = screen.getByRole("button", { name: "Activate" });
    const license = screen.getByRole("textbox", { name: "License key" }) as HTMLTextAreaElement;
    await waitFor(() => expect(license.disabled).toBe(false));
    fireEvent.change(license, { target: { value: "fixture" } });
    fireEvent.click(activate);
    await screen.findByText("Agent in control");

    const bitmap = { width: 960, height: 480, close } as unknown as ImageBitmap;
    act(() => draw(bitmap, { seq: 1, width: 960, height: 480 }));
    expect(paint).toHaveBeenCalledWith(bitmap, 0, 0);
    expect(close).toHaveBeenCalled();

    act(() => emit({ type: "download", stage: "download", received: 25, total: 100 }));
    expect(screen.getByText("25%")).toBeTruthy();
    act(() => emit({ type: "download", stage: "done" }));
    expect(screen.queryByText("25%")).toBeNull();

    fireEvent.click(screen.getByRole("button", { name: "Take control" }));
    fireEvent.click(within(screen.getByRole("dialog")).getByRole("button", { name: "Cancel" }));
    expect(forwarded).not.toContain("forceUnlock");
    fireEvent.click(screen.getByRole("button", { name: "Take control" }));
    fireEvent.click(within(screen.getByRole("dialog")).getByRole("button", { name: "Take control" }));
    await screen.findByText("You’re in control");

    fireEvent.click(screen.getByRole("button", { name: "Clear browsing data" }));
    fireEvent.click(within(screen.getByRole("dialog")).getByRole("button", { name: "Clear browsing data" }));
    await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
    expect(forwarded).toEqual(["licenseStatus", "activateLicense", "ready", "forceUnlock", "clearProfile"]);
    mounted.unmount();
    expect(unload).toHaveBeenCalled();
  } finally {
    delete window.tw;
    vi.restoreAllMocks();
    vi.unstubAllGlobals();
  }
});

it("renders the guide layer for focus, typing, selection, resting, and hides on force takeover", async () => {
  let listen: (text: string) => void;
  let draw: Parameters<NonNullable<Bridge["media"]>["subscribe"]>[1];
  let resizeCb: ResizeObserverCallback | undefined;
  const emit = (data: object) => listen(JSON.stringify(data));
  const paint = vi.fn();
  const close = vi.fn();
  vi.spyOn(HTMLCanvasElement.prototype, "getContext").mockReturnValue({ drawImage: paint } as unknown as ReturnType<
    HTMLCanvasElement["getContext"]
  >);
  vi.stubGlobal(
    "ResizeObserver",
    class {
      constructor(cb: ResizeObserverCallback) {
        resizeCb = cb;
      }
      observe() {}
      disconnect() {}
    },
  );
  window.tw = {
    onMessage(fn) {
      listen = fn;
    },
    media: {
      subscribe(_channel, fn) {
        draw = fn;
        return () => {};
      },
    },
    postMessage(raw) {
      const data = JSON.parse(raw);
      queueMicrotask(() => {
        if (data.type === "licenseStatus") {
          emit({ type: "license", viewId: data.viewId, valid: true });
          return;
        }
        if (data.type === "ready") emit({ type: "lock", state: "AgentLocked", holder: "Agent" });
        if (data.type === "forceUnlock") emit({ type: "lock", state: "TakenOver" });
        emit({ type: "controlResult", requestId: data.requestId });
      });
    },
  };

  try {
    vi.resetModules();
    const { App } = await import("./App");
    const mounted = render(<App />);
    await screen.findByText("Agent in control");

    const bitmap = { width: 960, height: 480, close } as unknown as ImageBitmap;
    act(() => {
      resizeCb?.(
        [{ contentRect: { width: 960, height: 480 } } as ResizeObserverEntry],
        {} as ResizeObserver,
      );
      draw(bitmap, { seq: 1, width: 960, height: 480 });
    });

    // 1. Default fluorescent cursor & floating pill visible immediately on guide layer
    const guideLayer = mounted.container.querySelector('[data-layer="guide"]');
    expect(guideLayer).toBeTruthy();
    expect(mounted.container.querySelector('[data-guide-cursor="true"]')).toBeTruthy();
    expect(mounted.container.querySelector('[data-guide-pill="true"]')).toBeTruthy();

    // 2. Staged click: first `move` glides cursor without firing click press, then `click` plays press + 3s edge glow
    act(() =>
      emit({
        type: "cursor",
        action: "move",
        x: 240,
        y: 180,
        label: "Submit",
        durationMs: 1200,
        box: { x: 200, y: 160, width: 80, height: 40 },
      }),
    );
    expect(mounted.container.querySelector('[data-guide-pressing="true"]')).toBeNull();
    expect(mounted.container.querySelector('[data-guide-highlight="focus"]')).toBeNull();

    act(() =>
      emit({
        type: "cursor",
        action: "click",
        x: 240,
        y: 180,
        label: "Submit",
        box: { x: 200, y: 160, width: 80, height: 40 },
      }),
    );
    expect(mounted.container.querySelector('[data-guide-pressing="true"]')).toBeTruthy();
    const clickHighlight = mounted.container.querySelector('[data-guide-highlight="focus"]');
    expect(clickHighlight).toBeTruthy();
    expect(clickHighlight?.getAttribute("data-guide-edge-fade")).toBe("3s");
    expect(mounted.container.textContent).toContain("Submit");

    // Thinking right after click shows the mini-brain above the pointer while keeping the 3s click edge glow fading
    act(() => emit({ type: "guide", action: "thinking", phase: "thinking" }));
    expect(mounted.container.querySelector('[data-guide-cursor-kind="brain"]')).toBeTruthy();
    expect(mounted.container.querySelector('[data-guide-mini-brain="true"]')).toBeTruthy();
    expect(mounted.container.querySelector('[data-guide-highlight="focus"][data-guide-edge-fade="3s"]')).toBeTruthy();

    // 3. Typing input renders typewriter inside the single unified pill (no duplicate overlapping bubble)
    act(() =>
      emit({
        type: "cursor",
        action: "fill",
        x: 320,
        y: 220,
        label: "Search",
        text: "hello",
        box: { x: 260, y: 204, width: 120, height: 32 },
      }),
    );
    expect(mounted.container.querySelectorAll('[data-guide-pill="true"]').length).toBe(1);
    expect(mounted.container.querySelector('[data-guide-typewriter="true"]')).toBeTruthy();

    // 4. Selecting an element switches to selection highlight; page location change clears it immediately
    act(() =>
      emit({
        type: "location",
        url: "https://example.com/a",
      }),
    );
    act(() =>
      emit({
        type: "cursor",
        action: "select",
        selectable: true,
        x: 420,
        y: 260,
        label: "Plan",
        text: "Pro",
        box: { x: 380, y: 244, width: 90, height: 32 },
      }),
    );
    expect(mounted.container.querySelector('[data-guide-highlight="select"]')).toBeTruthy();
    expect(mounted.container.textContent).toContain("Pro");

    act(() =>
      emit({
        type: "location",
        url: "https://example.com/b",
      }),
    );
    expect(mounted.container.querySelector('[data-guide-highlight]')).toBeNull();

    // 5. Analyzing page structure (`snapshot`) & thinking keep the pointer cursor with a mini-brain on top
    act(() => emit({ type: "guide", action: "snapshot", phase: "active", clearBox: true }));
    expect(mounted.container.querySelector('[data-guide-cursor-kind="brain"]')).toBeTruthy();
    expect(mounted.container.querySelector('[data-guide-mini-brain="true"]')).toBeTruthy();
    act(() => emit({ type: "guide", action: "thinking", phase: "thinking" }));
    expect(mounted.container.querySelector('[data-guide-cursor-kind="brain"]')).toBeTruthy();
    expect(mounted.container.querySelector('[data-guide-mini-brain="true"]')).toBeTruthy();

    // 6. Idle hides the guide layer; re-locking restores it; force takeover hides it immediately
    act(() => emit({ type: "lock", state: "Idle" }));
    expect(mounted.container.querySelector('[data-layer="guide"]')).toBeNull();
    act(() => emit({ type: "lock", state: "AgentLocked", holder: "Agent" }));
    expect(mounted.container.querySelector('[data-layer="guide"]')).toBeTruthy();

    fireEvent.click(screen.getByRole("button", { name: "Take control" }));
    fireEvent.click(within(screen.getByRole("dialog")).getByRole("button", { name: "Take control" }));
    await screen.findByText("You’re in control");
    expect(mounted.container.querySelector('[data-layer="guide"]')).toBeNull();

    mounted.unmount();
  } finally {
    delete window.tw;
    vi.restoreAllMocks();
    vi.unstubAllGlobals();
  }
});

it("records actions, saves .wry.js scripts, and replays with inter-step progress without thinking wait", async () => {
  let listen: (text: string) => void;
  const emit = (data: object) => listen(JSON.stringify(data));
  const forwarded: Array<Record<string, unknown>> = [];
  vi.spyOn(HTMLCanvasElement.prototype, "getContext").mockReturnValue({ drawImage: vi.fn() } as unknown as ReturnType<
    HTMLCanvasElement["getContext"]
  >);
  vi.stubGlobal(
    "ResizeObserver",
    class {
      observe() {}
      disconnect() {}
    },
  );
  window.tw = {
    onMessage(fn) {
      listen = fn;
    },
    media: {
      subscribe(_channel, _fn) {
        return () => {};
      },
    },
    postMessage(raw) {
      const data = JSON.parse(raw) as Record<string, unknown>;
      forwarded.push(data);
      queueMicrotask(() => {
        if (data.type === "licenseStatus") {
          emit({ type: "license", viewId: data.viewId, valid: true });
          return;
        }
        if (data.type === "ready") {
          emit({ type: "lock", state: "Idle" });
          emit({ type: "recording", recording: false, stepCount: 0, pauseMs: 900, steps: [] });
          emit({ type: "recordings", items: [] });
        }
        if (data.type === "recordStart") {
          emit({
            type: "recording",
            recording: true,
            stepCount: 2,
            pauseMs: 900,
            steps: ["打开 cn.bing.com", "点击「图片」"],
          });
        }
        if (data.type === "recordSave") {
          emit({ type: "recording", recording: false, stepCount: 4, pauseMs: 900, steps: ["打开 cn.bing.com", "填写「关键词」: 滴水湖", "勾选「记住我」", "选择「套餐」: Pro"] });
          emit({
            type: "recordings",
            items: [
              {
                id: "rec-1",
                name: String(data.name || "Bing"),
                fileName: "rec-1.wry.js",
                path: "/tmp/rec-1.wry.js",
                stepCount: 4,
                pauseMs: 900,
                createdAt: "2026-12-03T15:00:00Z",
                params: [
                  { key: "step_2", stepIndex: 1, label: "Keyword", control: "text", defaultValue: "滴水湖", options: [] },
                  { key: "step_3", stepIndex: 2, label: "Remember", control: "checkbox", defaultValue: true, options: [] },
                  {
                    key: "step_4",
                    stepIndex: 3,
                    label: "Plan",
                    control: "radio",
                    defaultValue: "pro",
                    options: [
                      { value: "free", label: "Free" },
                      { value: "pro", label: "Pro" },
                    ],
                  },
                  {
                    key: "step_5",
                    stepIndex: 4,
                    label: "Tags",
                    control: "multiselect",
                    defaultValue: ["rust"],
                    options: [
                      { value: "rust", label: "Rust" },
                      { value: "ts", label: "TS" },
                    ],
                  },
                ],
              },
            ],
          });
        }
        if (data.type === "recordReplay") {
          emit({ type: "lock", state: "AgentLocked", holder: "agent" });
          emit({
            type: "replay",
            state: "running",
            id: "rec-1",
            name: "Bing Flow",
            current: 1,
            total: 2,
            stepLabel: "打开 cn.bing.com",
          });
        }
        if (data.type === "recordStopReplay") {
          emit({ type: "replay", state: "stopped", id: "rec-1", name: "Bing Flow", current: 1, total: 2 });
          emit({ type: "lock", state: "Idle" });
        }
        emit({ type: "controlResult", requestId: data.requestId });
      });
    },
  };

  try {
    vi.resetModules();
    const { App } = await import("./App");
    const mounted = render(<App />);
    await screen.findByText("Idle");

    // Idle must hide GuideLayer
    expect(mounted.container.querySelector('[data-layer="guide"]')).toBeNull();

    // Start recording & save a .wry.js script
    fireEvent.click(screen.getByRole("button", { name: "Record" }));
    await screen.findByTestId("script-drawer");
    expect(screen.getByText(/打开 cn\.bing\.com/)).toBeTruthy();

    fireEvent.change(screen.getByLabelText("Script name (e.g. Bing search)"), { target: { value: "Bing Flow" } });
    fireEvent.click(screen.getByRole("button", { name: "Save .wry.js" }));
    await screen.findByText("Bing Flow");

    // Expand dynamic replay parameters and switch text, checkbox, radio, and multiselect values
    fireEvent.click(screen.getByRole("button", { name: "Params (4)" }));
    await screen.findByTestId("script-params-rec-1");
    fireEvent.change(screen.getByLabelText("Keyword"), { target: { value: "外滩" } });
    fireEvent.click(screen.getByLabelText("Remember"));
    fireEvent.click(screen.getByRole("radio", { name: "Free" }));
    fireEvent.click(screen.getByRole("button", { name: "TS" }));

    // Replay saved script and verify overrides are sent + live replay banner + Stop Replay
    fireEvent.click(screen.getByRole("button", { name: "Replay" }));
    const banner = await screen.findByTestId("replay-banner");
    expect(banner.textContent).toContain("1/2");
    expect(banner.textContent).toContain("Bing Flow");

    const replayMsg = forwarded.find((m) => m.type === "recordReplay");
    expect(replayMsg?.overrides).toEqual({
      step_2: "外滩",
      step_3: false,
      step_4: "free",
      step_5: ["rust", "ts"],
    });

    fireEvent.click(screen.getByRole("button", { name: "Stop replay" }));
    await waitFor(() => expect(screen.queryByTestId("replay-banner")).toBeNull());
    expect(forwarded.map((m) => m.type)).toContain("recordStopReplay");
    mounted.unmount();
  } finally {
    delete window.tw;
    vi.restoreAllMocks();
    vi.unstubAllGlobals();
  }
});
