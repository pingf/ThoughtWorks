// Regression: dishui once threw at load (GamePro catalog/Sprite import cycle).
import { it, expect } from "vitest";
it("the root dishui entry loads without GamePro init-order errors", async () => {
  const mod = await import("dishui");
  expect(typeof mod.Menu).toBe("function");
  // forwardRef components are objects with a render function.
  expect(typeof mod.CommitLog === "function" || typeof (mod.CommitLog as { render?: unknown }).render === "function").toBe(true);
});
