import { afterEach, describe, expect, it, vi } from "vitest";
import BRIDGE_SOURCE from "../views/frame-bridge.js?raw";
import REGEX_PAGE from "../../../../plugins/official/regex-tester/src/page.html?raw";
import { FRAME_TAG, frameDocument, frameTheme, type FrameTheme } from "../views/frame";

import type { FrameMedia } from "../views/media";

type DocumentState = { version: number; text: string };
interface Bridge {
  readonly media: FrameMedia;
  postMessage(text: string): void;
  onMessage(fn: (text: string) => void): void;
  readonly theme: FrameTheme | null;
  onThemeChange(fn: (theme: FrameTheme) => void): void;
  document: {
    get(): Promise<DocumentState>;
    onChange(fn: (state: DocumentState) => void): void;
  };
}

const frames: HTMLIFrameElement[] = [];
afterEach(() => {
  for (const frame of frames.splice(0)) frame.remove();
  vi.restoreAllMocks();
  vi.useRealTimers();
});

function mount(initial: FrameTheme | null, sidecar = false) {
  const frame = document.createElement("iframe");
  document.body.append(frame);
  frames.push(frame);
  const win = frame.contentWindow!;
  const doc = frame.contentDocument!;
  // Each bridge gets its own window/listeners. jsdom does not execute srcdoc scripts.
  const script = initial
    ? /<script>([\s\S]*)<\/script>/.exec(frameDocument("", initial))![1]!
    : `(${BRIDGE_SOURCE.trim().replace(/;$/, "")})(null);`;
  new Function("window", "document", "location", script)(win, doc, { search: sidecar ? "?thoughtworksMedia=1" : "" });
  const api = win as unknown as { thoughtworks: Bridge; openidea: Bridge; tw: Bridge };
  const parent = win.parent;
  const post = vi.spyOn(parent, "postMessage").mockImplementation(() => {});
  const send = (data: object, source: Window = parent, tag = FRAME_TAG) =>
    win.dispatchEvent(new MessageEvent("message", { source, data: { tag, ...data } }));
  return { thoughtworks: api.thoughtworks, openidea: api.openidea, tw: api.tw, win, doc, send, parent, post };
}

describe("upstream frame bridge compatibility", () => {
  it("emits equal colour and font aliases only after resolving and sanitising IDE tokens", () => {
    const root = document.createElement("div");
    document.body.append(root);
    root.dataset.theme = "light";
    root.style.setProperty("--fg", "#112233");
    root.style.setProperty("--font-ui", "Inter, sans-serif");
    root.style.setProperty("--fs-ui", "14px");
    root.style.setProperty("--font-mono", "x}</style><script>alert(1)</script>");
    try {
      const theme = frameTheme(root);
      expect(theme.dark).toBe(false);
      for (const prefix of ["--openidea-", "--thoughtworks-"]) {
        expect(theme.vars[prefix + "fg"]).toBe("rgb(17, 34, 51)");
        expect(theme.vars[prefix + "font-ui"]).toBe("Inter, sans-serif");
        expect(theme.vars[prefix + "font-size"]).toBe("14px");
        expect(theme.vars).not.toHaveProperty(prefix + "font-mono");
      }
    } finally {
      root.remove();
    }
  });

  it.each(["html", "web"] as const)(
    "shares frozen APIs, listeners and concurrent requests in %s frames",
    async (kind) => {
      const { thoughtworks, openidea, send, win, parent, post } = mount(
        kind === "html" ? { dark: true, vars: {} } : null,
      );
      expect(openidea).toBe(thoughtworks);
      expect(Object.isFrozen(openidea)).toBe(true);
      expect(Object.isFrozen(openidea.document)).toBe(true);

      const oldMessages = vi.fn();
      const newMessages = vi.fn();
      openidea.onMessage(oldMessages);
      thoughtworks.onMessage(newMessages);
      openidea.postMessage("upstream");
      thoughtworks.postMessage("branded");
      expect(post.mock.calls).toEqual([
        [{ tag: FRAME_TAG, text: "upstream" }, "*"],
        [{ tag: FRAME_TAG, text: "branded" }, "*"],
      ]);
      send({ text: "forged" }, win);
      send({ text: "wrong tag" }, parent, "openidea-view");
      expect(oldMessages).not.toHaveBeenCalled();
      expect(newMessages).not.toHaveBeenCalled();
      send({ text: "reply" });
      expect(oldMessages.mock.calls).toEqual([["reply"]]);
      expect(newMessages.mock.calls).toEqual([["reply"]]);

      const oldChanges = vi.fn();
      const newChanges = vi.fn();
      openidea.document.onChange(oldChanges);
      thoughtworks.document.onChange(newChanges);
      send({ document: { version: 2, text: "changed" } });
      expect(oldChanges.mock.calls).toEqual([[{ version: 2, text: "changed" }]]);
      expect(newChanges.mock.calls).toEqual(oldChanges.mock.calls);

      post.mockClear();
      const first = openidea.document.get();
      const second = thoughtworks.document.get();
      const calls = post.mock.calls.map(([message]) => message as { call: number; op: string; tag: string });
      expect(calls.map((c) => c.call)).toEqual([1, 2]);
      for (const call of calls) expect(call).toMatchObject({ tag: FRAME_TAG, op: "document.get" });
      send({ reply: 2, value: { version: 2, text: "second" } });
      send({ reply: 1, value: { version: 1, text: "first" } });
      await expect(first).resolves.toEqual({ version: 1, text: "first" });
      await expect(second).resolves.toEqual({ version: 2, text: "second" });
    },
  );

  it.each(["--openidea-", "--thoughtworks-"])(
    "accepts %s themes and replaces both sets of colour/font variables",
    (prefix) => {
      const { thoughtworks, openidea, doc, send } = mount({
        dark: false,
        vars: { [`${prefix}fg`]: "red", [`${prefix}accent`]: "blue", [`${prefix}font-ui`]: "Inter" },
      });
      const oldThemes = vi.fn();
      const newThemes = vi.fn();
      openidea.onThemeChange(oldThemes);
      thoughtworks.onThemeChange(newThemes);
      for (const alias of ["--openidea-", "--thoughtworks-"]) {
        expect(doc.documentElement.style.getPropertyValue(`${alias}fg`)).toBe("red");
        expect(doc.documentElement.style.getPropertyValue(`${alias}font-ui`)).toBe("Inter");
        expect(openidea.theme!.vars[`${alias}font-ui`]).toBe("Inter");
      }
      const previous = openidea.theme;
      send({
        theme: {
          dark: true,
          vars: {
            [`${prefix}fg`]: "green",
            [`${prefix}font-size`]: "14px",
            "--not-ours": "x",
            [`${prefix}border`]: 42,
          },
        },
      });
      for (const alias of ["--openidea-", "--thoughtworks-"]) {
        expect(doc.documentElement.style.getPropertyValue(`${alias}fg`)).toBe("green");
        expect(doc.documentElement.style.getPropertyValue(`${alias}font-size`)).toBe("14px");
        for (const removed of ["accent", "font-ui", "border"]) {
          expect(doc.documentElement.style.getPropertyValue(alias + removed)).toBe("");
          expect(openidea.theme!.vars).not.toHaveProperty(alias + removed);
        }
      }
      expect(doc.documentElement.style.getPropertyValue("--not-ours")).toBe("");
      expect(doc.documentElement.dataset.theme).toBe("dark");
      expect(openidea.theme).toBe(thoughtworks.theme);
      expect(openidea.theme).not.toBe(previous);
      expect(Object.isFrozen(openidea.theme)).toBe(true);
      expect(Object.isFrozen(openidea.theme!.vars)).toBe(true);
      expect(oldThemes.mock.calls).toEqual([[openidea.theme]]);
      expect(newThemes.mock.calls).toEqual(oldThemes.mock.calls);
      send({ theme: { dark: false, vars: {} } });
      expect([...doc.documentElement.style].filter((prop) => prop !== "color-scheme")).toEqual([]);
      expect(doc.documentElement.style.colorScheme).toBe("light");
      expect(openidea.theme!.vars).toEqual({});
    },
  );

  it("uses the branded value for conflicting aliases regardless of input key order", () => {
    const { openidea, doc, send } = mount(null);
    for (const entries of [
      [
        ["--thoughtworks-fg", "red"],
        ["--openidea-fg", "blue"],
      ],
      [
        ["--openidea-fg", "blue"],
        ["--thoughtworks-fg", "red"],
      ],
    ]) {
      send({ theme: { dark: true, vars: Object.fromEntries(entries) } });
      for (const name of ["--thoughtworks-fg", "--openidea-fg"]) {
        expect(openidea.theme!.vars[name]).toBe("red");
        expect(doc.documentElement.style.getPropertyValue(name)).toBe("red");
      }
    }
  });

  it("mirrors headerless corner insets for both brands and keeps zoom across theme updates", () => {
    const { openidea, thoughtworks, doc, send } = mount(null);
    send({
      theme: {
        dark: true,
        vars: { "--thoughtworks-corner-inset-width": "64px", "--thoughtworks-corner-inset-height": "34px" },
      },
    });
    for (const prefix of ["--thoughtworks-", "--openidea-"]) {
      expect(openidea.theme!.vars[`${prefix}corner-inset-width`]).toBe("64px");
      expect(thoughtworks.theme!.vars[`${prefix}corner-inset-height`]).toBe("34px");
    }
    send({ fontZoomDelta: 1 });
    expect(doc.documentElement.style.zoom).toBe("1.08");
    send({ theme: { dark: false, vars: {} } });
    expect(doc.documentElement.style.zoom).toBe("1.08");
    send({ fontZoomDelta: 0 });
    expect(doc.documentElement.style.zoom).toBe("");
  });

  it("accepts zoom only from the parent bridge and clamps it to the supported range", () => {
    const { doc, win, parent, send } = mount(null);
    send({ fontZoomDelta: 1 }, win);
    send({ fontZoomDelta: 1 }, parent, "openidea-view");
    send({ fontZoomDelta: 100 });
    expect(doc.documentElement.style.zoom).toBe("");
    for (let n = 0; n < 100; n++) send({ fontZoomDelta: 1 });
    expect(Number(doc.documentElement.style.zoom)).toBe(2);
    for (let n = 0; n < 100; n++) send({ fontZoomDelta: -1 });
    expect(Number(doc.documentElement.style.zoom)).toBe(0.6);
  });

  it("runs the actual Regex Tester page through the upstream message API", () => {
    vi.useFakeTimers();
    const { openidea, doc, send, post } = mount({ dark: true, vars: { "--thoughtworks-fg": "white" } });
    const pageScript = /<script>([\s\S]*)<\/script>/.exec(REGEX_PAGE)![1]!;
    doc.body.innerHTML = REGEX_PAGE.replace(/<script>[\s\S]*<\/script>/, "");
    new Function("document", "openidea", pageScript)(doc, openidea);
    const pattern = doc.getElementById("pattern") as HTMLInputElement;
    pattern.value = "test";
    send({ text: JSON.stringify({ op: "text", text: "test" }) });
    vi.runOnlyPendingTimers();
    const textMessages = post.mock.calls
      .map((call) => call[0] as { tag: string; text?: string })
      .filter((m) => typeof m.text === "string");
    expect(textMessages).toHaveLength(1);
    const message = textMessages[0] as { tag: string; text: string };
    expect(message.tag).toBe(FRAME_TAG);
    const run = JSON.parse(message.text);
    expect(run).toMatchObject({ op: "run", pattern: "test", text: "test", flags: "m" });
    send({
      text: JSON.stringify({ op: "result", seq: run.seq, count: 1, matches: [{ s: 0, e: 4, groups: [] }], groups: [] }),
    });
    expect(doc.getElementById("status")!.textContent).toBe("1 match");
    expect(doc.querySelector("#backdrop mark")!.textContent).toBe("test");
    expect(doc.querySelectorAll("#list tr.match")).toHaveLength(1);
    expect(doc.documentElement.style.getPropertyValue("--openidea-fg")).toBe("white");
  });

  it("forwards host DishUI colorTheme and --color-* palette tokens to plugin frames", () => {
    const root = document.createElement("div");
    document.body.append(root);
    root.dataset.theme = "light";
    root.dataset.colorTheme = "dishui-retro";
    root.style.setProperty("--color-base-100", "#ece3ca");
    root.style.setProperty("--color-base-200", "#e4d8b4");
    root.style.setProperty("--color-primary", "#ef9995");
    try {
      const hostTheme = frameTheme(root);
      expect(hostTheme.colorTheme).toBe("dishui-retro");
      expect(hostTheme.dishuiVars?.["--color-base-100"]).toBe("#ece3ca");
      expect(hostTheme.dishuiVars?.["--color-base-200"]).toBe("#e4d8b4");
      expect(hostTheme.dishuiVars?.["--color-primary"]).toBe("#ef9995");

      const { doc, send } = mount(hostTheme);
      expect(doc.documentElement.dataset.colorTheme).toBe("dishui-retro");
      expect(doc.documentElement.style.getPropertyValue("--color-base-100")).toBe("#ece3ca");
      expect(doc.documentElement.style.getPropertyValue("--color-base-200")).toBe("#e4d8b4");
      expect(doc.documentElement.style.getPropertyValue("--color-primary")).toBe("#ef9995");

      // Switching to plain dark clears colorTheme and stale DishUI tokens.
      send({ theme: { dark: true, vars: {}, dishuiVars: { "--color-base-100": "#1d232a" } } });
      expect(doc.documentElement.dataset.theme).toBe("dark");
      expect(doc.documentElement.dataset.colorTheme).toBeUndefined();
      expect(doc.documentElement.style.getPropertyValue("--color-base-100")).toBe("#1d232a");
      expect(doc.documentElement.style.getPropertyValue("--color-primary")).toBe("");
    } finally {
      root.remove();
    }
  });
});

describe("sidecar media in a plugin frame", () => {
  it("delivers a bitmap to the subscribed callback and acknowledges it after delivery", () => {
    const { thoughtworks, tw, send, win, post } = mount(null, true);
    expect(tw).toBe(thoughtworks);
    const received = vi.fn();
    const off = tw.media.subscribe("live", received);
    const request = post.mock.calls[0]?.[0] as { call: number; args: { id: number; channel: string }; op: string };
    expect(request).toMatchObject({ op: "media.subscribe", args: { channel: "live" } });
    const { id } = request.args;
    send({ reply: request.call, value: null });
    const bitmap = { close: vi.fn() };
    const meta = { seq: 3, width: 320, height: 180 };
    send({ media: id, delivery: 1, bitmap, meta }, win);
    expect(received).not.toHaveBeenCalled();
    send({ media: id, delivery: 1, bitmap, meta });
    expect(received).toHaveBeenCalledWith(bitmap, meta);
    expect(post).toHaveBeenLastCalledWith({ tag: FRAME_TAG, mediaAck: id, delivery: 1 }, "*");
    expect(bitmap.close).not.toHaveBeenCalled();

    off();
    off();
    expect(post).toHaveBeenLastCalledWith({ tag: FRAME_TAG, mediaUnsubscribe: id }, "*");
    send({ media: id, delivery: 1, bitmap, meta });
    expect(bitmap.close).toHaveBeenCalledOnce();
    expect(received).toHaveBeenCalledOnce();
  });
});
