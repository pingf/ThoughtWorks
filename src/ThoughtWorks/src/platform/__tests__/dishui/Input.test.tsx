import { describe, expect, it, vi } from "vitest";
import { act, fireEvent, render, screen } from "@testing-library/react";
import { useState } from "react";
import { getContext } from "@/platform/context";
import { runSearchFieldCommand, SearchField, type SearchFieldProps } from "dishui/host";

function Field(props: Partial<SearchFieldProps>) {
  const [value, setValue] = useState(props.value ?? "");
  return <SearchField aria-label="Find" {...props} value={value} onChange={setValue} />;
}

const flush = () => act(() => Promise.resolve());

describe("SearchField", () => {
  it("leaves ⇧↵ to the host (find previous) and inserts a line break on ⇧⌘↵", () => {
    const onKeyDown = vi.fn();
    render(<Field multiline value="ab" onKeyDown={onKeyDown} />);
    const field = screen.getByRole("textbox", { name: "Find" }) as HTMLTextAreaElement;
    field.focus();
    field.setSelectionRange(1, 1);
    fireEvent.keyDown(field, { key: "Enter", shiftKey: true });
    expect(onKeyDown).toHaveBeenCalledTimes(1);
    expect(field.value).toBe("ab");
    fireEvent.keyDown(field, { key: "Enter", shiftKey: true, metaKey: true });
    expect(onKeyDown).toHaveBeenCalledTimes(1);
    expect((screen.getByRole("textbox", { name: "Find" }) as HTMLTextAreaElement).value).toBe("a\nb");
  });

  it("publishes the shortcut contexts while focused and runs Recent Searches / New Line", async () => {
    const onHistory = vi.fn();
    const { unmount } = render(<Field multiline onHistory={onHistory} value="x" />);
    const field = screen.getByRole("textbox", { name: "Find" });
    act(() => field.focus());
    (field as HTMLTextAreaElement).setSelectionRange(1, 1);
    expect(getContext().searchFieldNewLine).toBe(true);
    expect(getContext().searchFieldHistory).toBe(true);

    expect(runSearchFieldCommand("history")).toBe(true);
    expect(onHistory).toHaveBeenCalledTimes(1);
    fireEvent.click(screen.getByRole("button", { name: "Recent Searches" }));
    expect(onHistory).toHaveBeenCalledTimes(2);

    act(() => void runSearchFieldCommand("newLine"));
    expect((screen.getByRole("textbox", { name: "Find" }) as HTMLTextAreaElement).value).toBe("x\n");
    await flush();
    expect(getContext().searchFieldNewLine).toBe(true);

    unmount();
    expect(getContext().searchFieldNewLine).toBe(false);
    expect(getContext().searchFieldHistory).toBe(false);
    expect(runSearchFieldCommand("history")).toBe(false);
  });

  it("keeps the contexts when a one-line field turns into a text area", async () => {
    const ui = (value: string) => (
      <SearchField aria-label="Find" value={value} onChange={() => {}} onHistory={() => {}} />
    );
    const { rerender } = render(ui("a"));
    const input = screen.getByRole("textbox", { name: "Find" });
    expect(input.tagName).toBe("INPUT");
    act(() => input.focus());
    // Find with a multi-line selection: the query arrives through `value`.
    rerender(ui("a\nb"));
    await flush();
    const area = screen.getByRole("textbox", { name: "Find" });
    expect(area.tagName).toBe("TEXTAREA");
    expect(document.activeElement).toBe(area);
    expect(getContext().searchFieldHistory).toBe(true);
    act(() => area.blur());
    await flush();
    expect(getContext().searchFieldHistory).toBe(false);
  });

  it("renders IDE toggles as pressed buttons that keep the focus in the field", () => {
    const onToggle = vi.fn();
    render(
      <Field
        toggles={[{ id: "case", icon: "case", title: "Match Case", shortcut: "⌥C", pressed: true, onToggle }]}
      />,
    );
    const toggle = screen.getByRole("button", { name: "Match Case" });
    expect(toggle.getAttribute("aria-pressed")).toBe("true");
    expect(fireEvent.mouseDown(toggle)).toBe(false);
    fireEvent.click(toggle);
    expect(onToggle).toHaveBeenCalledWith(false);
  });
});
