import { StrictMode } from "react";
import { cleanup, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { validateSettings } from "../model/schema";
import { useSettingsDialog } from "../model/staging";
import { DISHUI_THEMES } from "@/platform/dishuiThemes";

const preview = vi.hoisted(() => ({ apply: vi.fn(), restore: vi.fn(), theme: vi.fn() }));
vi.mock(import("@/workbench/quickSwitch"), async (original) => {
  const actual = await original();
  return {
    ...actual,
    themePreview: () => {
      const picker = actual.themePreview();
      return {
        ...picker,
        preview: (id: Parameters<typeof picker.preview>[0]) => {
          preview.apply(id);
          picker.preview(id);
        },
        restore: () => {
          preview.restore();
          picker.restore();
        },
      };
    },
  };
});
vi.mock(import("@/workbench/theme"), async (original) => ({
  ...(await original()),
  currentThemeChoice: () => "light" as const,
  previewTheme: preview.theme,
}));

const { BEHAVIOR_PAGES } = await import("../pages/behavior");
const option = BEHAVIOR_PAGES.find((page) => page.id === "appearance")!
  .sections!.flatMap((section) => section.options)
  .find((item) => item.kind === "custom" && item.label === "Theme")!;
if (option.kind !== "custom") throw new Error("Theme row missing");
const ThemeRow = option.component;
const saved = useSettingsDialog.getState();

beforeEach(() => {
  vi.clearAllMocks();
  const base = validateSettings({ appearance: { theme: "dark", syncWithOs: false } });
  useSettingsDialog.setState({ base, globalBase: base, staged: {} });
});
afterEach(() => {
  cleanup();
  useSettingsDialog.setState(saved);
});

describe("ThemeRow preview lifecycle", () => {
  it("preserves named DishUI theme IDs and displays the selected theme name", () => {
    expect(DISHUI_THEMES.length).toBeGreaterThan(0);
    for (const theme of DISHUI_THEMES) {
      expect(validateSettings({ appearance: { theme: theme.id } }).appearance.theme).toBe(theme.id);
    }
    const theme = DISHUI_THEMES[0]!;
    const base = validateSettings({ appearance: { theme: theme.id, syncWithOs: false } });
    useSettingsDialog.setState({ base, globalBase: base, staged: {} });
    render(<ThemeRow />);
    expect(screen.getByRole("combobox", { name: "Theme" })).toHaveTextContent(theme.label);
  });
  it.each([false, true])("clears preview without reapplying the draft on unmount (StrictMode=%s)", (strict) => {
    const view = render(
      strict ? (
        <StrictMode>
          <ThemeRow />
        </StrictMode>
      ) : (
        <ThemeRow />
      ),
    );
    fireEvent.click(screen.getByRole("combobox", { name: "Theme" }));
    expect(preview.apply).toHaveBeenCalled();
    const restores = preview.restore.mock.calls.length;
    preview.theme.mockClear();
    view.unmount();
    expect(preview.theme).toHaveBeenLastCalledWith(null);
    for (const [theme] of preview.theme.mock.calls) expect(theme).toBeNull();
    expect(preview.restore).toHaveBeenCalledTimes(restores + 1);
  });


  it("still restores the mounted draft on cancellation", () => {
    render(<ThemeRow />);
    const select = screen.getByRole("combobox", { name: "Theme" });
    fireEvent.click(select);
    fireEvent.keyDown(select, { key: "ArrowDown" });
    fireEvent.keyDown(select, { key: "Escape" });
    expect(preview.restore).toHaveBeenCalledTimes(1);
    expect(preview.theme).toHaveBeenLastCalledWith("dark");
  });
});
