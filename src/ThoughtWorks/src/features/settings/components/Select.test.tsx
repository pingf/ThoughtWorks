import { afterEach, expect, it, vi } from "vitest";
import { act, fireEvent, render, screen } from "@testing-library/react";
import { useIconRowHeight } from "@/ui/iconAppearance";
import { Select } from "./Select";
import { Select as FormSelect } from "./Form";

const previous = useIconRowHeight.getState();
const options = [
  { value: "a", label: "Alpha" },
  { value: "b", label: "Beta" },
];
afterEach(() => act(() => useIconRowHeight.setState(previous, true)));

it.each([Select, FormSelect])("keeps open settings choices in sync with icon-theme density", (Component) => {
  const change = vi.fn();
  act(() => useIconRowHeight.setState(32, true));
  render(<Component value="a" options={options} onChange={change} aria-label="Choice" />);
  const trigger = screen.getByRole("combobox", { name: "Choice" });
  fireEvent.click(trigger);
  fireEvent.keyDown(trigger, { key: "ArrowDown" });
  for (const height of [32, 40, null]) {
    act(() => useIconRowHeight.setState(height, true));
    for (const option of screen.getAllByRole("option")) expect(option).toHaveStyle({ height: `${height ?? 24}px` });
    expect(screen.getByRole("option", { name: "Beta" }).id).toBe(trigger.getAttribute("aria-activedescendant"));
    expect(change).not.toHaveBeenCalled();
  }
  fireEvent.keyDown(trigger, { key: "Enter" });
  expect(change).toHaveBeenCalledExactlyOnceWith("b");
});

it("respects explicit rowHeight and preserves preview cancellation", () => {
  const change = vi.fn();
  const preview = vi.fn();
  act(() => useIconRowHeight.setState(40, true));
  render(
    <Select value="a" options={options} onChange={change} onPreview={preview} rowHeight={28} aria-label="Choice" />,
  );
  const trigger = screen.getByRole("combobox", { name: "Choice" });
  fireEvent.click(trigger);
  expect(screen.getByRole("option", { name: "Alpha" })).toHaveStyle({ height: "28px" });
  fireEvent.keyDown(trigger, { key: "ArrowDown" });
  expect(preview).toHaveBeenLastCalledWith("b");
  fireEvent.keyDown(trigger, { key: "Escape" });
  expect(preview).toHaveBeenLastCalledWith(null);
  expect(change).not.toHaveBeenCalled();
});
