import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { act, cleanup, fireEvent, render, screen } from "@testing-library/react";
import { usePlatform } from "@/platform/platformInfo";
import { Kbd } from "dishui/host";
import { TOOLTIP_DELAY, TooltipHost, tooltipAttrs } from "dishui/host";

const os = usePlatform.getState().os;
afterEach(() => {
  usePlatform.setState({ os });
  vi.useRealTimers();
});

function hover(el: Element) {
  fireEvent.pointerOver(el);
  act(() => void vi.advanceTimersByTime(TOOLTIP_DELAY));
}

describe("TooltipHost", () => {
  it("shows text and the IDE shortcut label after the delay", () => {
    vi.useFakeTimers();
    usePlatform.setState({ os: "macos" });
    render(
      <>
        <button {...tooltipAttrs("Go to File", "⇧⌘O")}>a</button>
        <TooltipHost />
      </>,
    );
    hover(screen.getByText("a"));
    const tip = screen.getByRole("tooltip");
    expect(tip).toHaveTextContent("Go to File");
    expect(tip.querySelector("kbd [aria-hidden]")).toHaveTextContent(/^⇧⌘O$/);
  });

  it("keeps an IDE label that DishUI's Kbd would format differently (Escape on Windows)", () => {
    vi.useFakeTimers();
    usePlatform.setState({ os: "windows" });
    render(
      <>
        <button {...tooltipAttrs("Hide Tool Window", "Shift+Escape")}>a</button>
        <TooltipHost />
      </>,
    );
    const el = screen.getByText("a");
    hover(el);
    expect(screen.getByRole("tooltip").textContent).toContain("Shift+Escape");
    expect(screen.getByRole("tooltip").textContent).not.toContain("Esc ");
    // Hovering again (the owner didn't re-render) does not stack the label twice.
    fireEvent.pointerOut(el);
    hover(el);
    expect(screen.getByRole("tooltip").textContent!.match(/Shift\+Escape/g)).toHaveLength(1);
  });
});

describe("Kbd", () => {
  it("formats bindings with the IDE keymap", () => {
    usePlatform.setState({ os: "macos" });
    const { container, rerender } = render(<Kbd binding="Meta+Shift+O" />);
    expect(container.querySelector("kbd")).toHaveTextContent(/^⇧⌘O/);
    usePlatform.setState({ os: "windows" });
    rerender(<Kbd binding="Shift+Escape" />);
    expect(container.querySelector("kbd")!.textContent).toBe("Shift+Escape");
    rerender(<Kbd>Custom</Kbd>);
    expect(container.querySelector("kbd")!.textContent).toBe("Custom");
  });
});

describe("TooltipHost on cut-off text", () => {
  beforeEach(() => {
    vi.useFakeTimers();
  });

  afterEach(() => {
    cleanup();
    vi.useRealTimers();
  });

  /** jsdom lays nothing out: give `el` the widths a browser would. */
  const widths = (el: HTMLElement, scroll: number, client: number) => {
    Object.defineProperty(el, "scrollWidth", { configurable: true, value: scroll });
    Object.defineProperty(el, "clientWidth", { configurable: true, value: client });
  };

  const hoverText = (el: Element) => {
    fireEvent.pointerOver(el);
    act(() => {
      vi.advanceTimersByTime(TOOLTIP_DELAY);
    });
    return screen.queryByRole("tooltip")?.textContent ?? null;
  };

  it("shows the whole text only while it is cut off", () => {
    render(
      <>
        <TooltipHost />
        <div style={{ textOverflow: "ellipsis", overflow: "hidden" }} data-testid="row">
          <span>origin/feature/REQ-126-明细汇总多选</span>
        </div>
      </>,
    );
    const row = screen.getByTestId("row");
    widths(row, 300, 120);
    expect(hoverText(row.firstElementChild!)).toBe("origin/feature/REQ-126-明细汇总多选");
    fireEvent.pointerOut(row);

    widths(row, 120, 120);
    expect(hoverText(row.firstElementChild!)).toBeNull();
  });

  it("leaves text with a title alone, and text without an ellipsis; adds its own tooltip beside it", () => {
    render(
      <>
        <TooltipHost />
        <div style={{ textOverflow: "ellipsis" }} title="native" data-testid="titled">
          long name
        </div>
        <div style={{ textOverflow: "clip" }} data-testid="clipped">
          long name
        </div>
        <div style={{ textOverflow: "ellipsis" }} data-testid="own" {...tooltipAttrs("Own tooltip", undefined, true)}>
          long name
        </div>
      </>,
    );
    for (const id of ["titled", "clipped", "own"]) widths(screen.getByTestId(id), 300, 120);
    expect(hoverText(screen.getByTestId("titled"))).toBeNull();
    expect(hoverText(screen.getByTestId("clipped"))).toBeNull();
    expect(hoverText(screen.getByTestId("own"))).toBe("long nameOwn tooltip");
  });
});

it("shows a tab's cut-off title whole, with the tab's own tooltip beside it", () => {
  vi.useFakeTimers();
  render(
    <>
      <TooltipHost />
      <div role="tab" {...tooltipAttrs("/repo/src/history/PscPrinted.js", undefined, true)}>
        <span style={{ textOverflow: "ellipsis" }} data-testid="label">
          历史记录: PscPrinted.js
        </span>
      </div>
    </>,
  );
  const label = screen.getByTestId("label");
  Object.defineProperty(label, "scrollWidth", { configurable: true, value: 300 });
  Object.defineProperty(label, "clientWidth", { configurable: true, value: 100 });
  fireEvent.pointerOver(label);
  act(() => {
    vi.advanceTimersByTime(TOOLTIP_DELAY);
  });
  expect(screen.getByRole("tooltip").textContent).toBe("历史记录: PscPrinted.js/repo/src/history/PscPrinted.js");
  cleanup();
  vi.useRealTimers();
});
