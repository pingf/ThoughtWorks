import { afterEach, expect, it, vi } from "vitest";

const appInfo = vi.hoisted(() => vi.fn());
vi.mock("@/platform/ipc", () => ({ isTauri: () => true, commands: { appInfo } }));

// The test setup installs DishUI host services, which already loaded the real platform module.
vi.resetModules();
const { loadPlatformInfo, usePlatform } = await import("./platformInfo");

const initialPlatform = usePlatform.getState();
afterEach(() => usePlatform.setState(initialPlatform));

it.each([
  ["windows", 19045],
  ["windows", 22631],
  ["macos", null],
  ["linux", null],
] as const)("loads %s OS build %s separately from the app version", async (platform, windowsBuildNumber) => {
  appInfo.mockResolvedValue({ platform, windowsBuildNumber, version: "0.1.39", wayland: false });
  await loadPlatformInfo();
  expect(usePlatform.getState()).toMatchObject({ os: platform, windowsBuildNumber, version: "0.1.39" });
});

it("keeps platform defaults when the query fails", async () => {
  appInfo.mockRejectedValue(new Error("unavailable"));
  await loadPlatformInfo();
  expect(usePlatform.getState()).toEqual(initialPlatform);
});

it.each([
  [
    { left: ["close", "maximize", "minimize"], right: [] },
    { left: ["close", "maximize", "minimize"], right: [] },
  ],
  [undefined, { left: [], right: ["minimize", "maximize", "close"] }],
])("takes the caption button layout %j from the backend", async (windowButtons, expected) => {
  appInfo.mockResolvedValue({
    platform: "linux",
    windowsBuildNumber: null,
    version: "0.1.46",
    wayland: true,
    windowButtons,
  });
  await loadPlatformInfo();
  expect(usePlatform.getState().windowButtons).toEqual(expected);
});
