// Pixel diff of two screenshot sets (manual visual check), using a headless Chrome canvas.
// node scripts/dev/diff-shots.mjs <dirA> <dirB> [outDir]
// Prints, per PNG present in both dirs, the share of differing pixels and their bounding box;
// with outDir, also writes <name>-diff.png (differences in red over a faded copy of A).
import { chromium } from "@playwright/test";
import { readdirSync, readFileSync, writeFileSync } from "node:fs";
import { join } from "node:path";

const [dirA, dirB, outDir] = process.argv.slice(2);
const names = readdirSync(dirA).filter((n) => n.endsWith(".png") && readdirSync(dirB).includes(n));
const browser = await chromium.launch({ executablePath: "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome" });
const page = await browser.newPage();
for (const name of names) {
  const a = readFileSync(join(dirA, name)).toString("base64");
  const b = readFileSync(join(dirB, name)).toString("base64");
  const r = await page.evaluate(
    async ([a, b, wantImage]) => {
      const load = (src) =>
        new Promise((ok) => {
          const img = new Image();
          img.onload = () => ok(img);
          img.src = `data:image/png;base64,${src}`;
        });
      const [ia, ib] = await Promise.all([load(a), load(b)]);
      const w = Math.min(ia.width, ib.width);
      const h = Math.min(ia.height, ib.height);
      const px = (img) => {
        const c = new OffscreenCanvas(w, h);
        const g = c.getContext("2d");
        g.drawImage(img, 0, 0);
        return g.getImageData(0, 0, w, h);
      };
      const da = px(ia);
      const db = px(ib).data;
      let n = 0, x0 = w, y0 = h, x1 = -1, y1 = -1;
      const out = new ImageData(w, h);
      for (let i = 0; i < w * h; i++) {
        const o = i * 4;
        const diff =
          Math.abs(da.data[o] - db[o]) + Math.abs(da.data[o + 1] - db[o + 1]) + Math.abs(da.data[o + 2] - db[o + 2]) > 24;
        if (diff) {
          n++;
          const x = i % w, y = (i / w) | 0;
          if (x < x0) x0 = x;
          if (x > x1) x1 = x;
          if (y < y0) y0 = y;
          if (y > y1) y1 = y;
        }
        const grey = (da.data[o] + da.data[o + 1] + da.data[o + 2]) / 3;
        out.data.set(diff ? [255, 0, 0, 255] : [grey, grey, grey, 70], o);
      }
      let image = null;
      if (wantImage && n) {
        const c = new OffscreenCanvas(w, h);
        c.getContext("2d").putImageData(out, 0, 0);
        const blob = await c.convertToBlob({ type: "image/png" });
        const bytes = new Uint8Array(await blob.arrayBuffer());
        let s = "";
        for (const byte of bytes) s += String.fromCharCode(byte);
        image = btoa(s);
      }
      return { size: [ia.width, ia.height, ib.width, ib.height], n, pct: ((100 * n) / (w * h)).toFixed(3), box: n ? [x0, y0, x1, y1] : null, image };
    },
    [a, b, Boolean(outDir)],
  );
  if (r.image) writeFileSync(join(outDir, name.replace(/\.png$/, "-diff.png")), Buffer.from(r.image, "base64"));
  console.log(name.padEnd(28), `${r.pct}%`.padStart(8), r.box ? `box ${r.box.join(",")}` : "identical", r.size[0] !== r.size[2] || r.size[1] !== r.size[3] ? `size ${r.size}` : "");
}
await browser.close();
