// Assemble a self-contained musl distribution on a matching Linux runner.
// Dynamic musl is required for dlopen of signed DuckDB extensions; libc++ stays static.
import { execFileSync } from "node:child_process";
import { copyFileSync, existsSync, mkdirSync, mkdtempSync, readFileSync, readdirSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";

const [binaryArg, extensionsArg, outputArg, arch] = process.argv.slice(2);
if (!binaryArg || !extensionsArg || !outputArg || !["x86_64", "aarch64"].includes(arch ?? "")) {
  throw new Error("usage: package-musl.ts <server ELF> <extension directory> <output directory> <x86_64|aarch64>");
}
const binary = resolve(binaryArg);
const extensions = resolve(extensionsArg);
const output = resolve(outputArg);
const scratch = mkdtempSync(join(tmpdir(), "thoughtworks-musl-"));
const runtime = join(output, "runtime");
const loader = `ld-musl-${arch}.so.1`;
const run = (file: string, args: string[]) => execFileSync(file, args, { encoding: "utf8", maxBuffer: 16 * 1024 * 1024 });
mkdirSync(runtime, { recursive: true });
try {
  // Runtime is obtained at build time only. Retain its package versions for release review.
  run("docker", ["run", "--rm", "--volume", `${scratch}:/runtime`, "alpine:3.22", "sh", "-ec", `
    apk add --no-cache libgcc libstdc++
    cp -L /lib/*.so* /usr/lib/*.so* /runtime/
    apk info -v musl libgcc libstdc++ > /runtime/packages.txt
  `]);
  const interpreter = run("readelf", ["-l", binary]);
  if (!interpreter.includes(`/lib/${loader}`)) throw new Error(`server must use dynamic ${loader}`);
  const queue = [binary, ...readdirSync(extensions).filter(n => n.endsWith(".duckdb_extension")).map(n => join(extensions, n))];
  if (queue.length !== 3) throw new Error("musl package requires exactly the locked fts/vss extensions");
  const copied = new Set<string>([loader]);
  copyFileSync(join(scratch, loader), join(runtime, loader));
  queue.push(join(runtime, loader));
  for (let i = 0; i < queue.length; i++) {
    const dynamic = run("readelf", ["-d", queue[i]!]);
    for (const match of dynamic.matchAll(/\(NEEDED\).*\[([^\]]+)\]/g)) {
      const name = match[1]!;
      if (!/^[A-Za-z0-9_+.-]+\.so(?:\.[A-Za-z0-9_.-]+)?$/.test(name)) throw new Error(`unsafe ELF dependency ${name}`);
      if (name.startsWith("libc++")) throw new Error("libc++ must be linked statically");
      if (copied.has(name)) continue;
      // Zig's musl may use libc.so as SONAME; Alpine names the same ABI after the architecture.
      const source = name === "libc.so" ? join(scratch, loader) : join(scratch, name);
      if (!existsSync(source)) throw new Error(`unresolved ELF dependency ${name} required by ${queue[i]}`);
      copyFileSync(source, join(runtime, name));
      copied.add(name);
      queue.push(join(runtime, name));
    }
  }
  copyFileSync(binary, join(output, "thoughtworks-server.bin"));
  copyFileSync(join(scratch, "packages.txt"), join(runtime, "packages.txt"));
  // Retain complete notices with every runtime distribution; fetches fail closed.
  const notices = [
    ["musl-license.txt", "https://git.musl-libc.org/cgit/musl/plain/COPYRIGHT?h=v1.2.5"],
    ["gcc-license.txt", "https://raw.githubusercontent.com/gcc-mirror/gcc/releases/gcc-14.2.0/COPYING3"],
    ["gcc-runtime-exception.txt", "https://raw.githubusercontent.com/gcc-mirror/gcc/releases/gcc-14.2.0/COPYING.RUNTIME"],
  ];
  for (const [name, url] of notices) {
    const text = run("curl", ["--fail", "--silent", "--show-error", "--location", url!]);
    if (!text.includes("Copyright") && !text.includes("COPYRIGHT")) throw new Error(`missing licence text: ${url}`);
    writeFileSync(join(runtime, name!), text);
  }
  writeFileSync(join(output, "thoughtworks-server"), `#!/bin/sh\nset -eu\nroot=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)\nexec "$root/runtime/${loader}" --library-path "$root/runtime" "$root/thoughtworks-server.bin" "$@"\n`, { mode: 0o755 });
  const bytes = [...copied].reduce((sum, name) => sum + readFileSync(join(runtime, name)).byteLength, 0);
  console.log(`musl runtime: ${bytes} bytes; ${[...copied].sort().join(", ")}`);
  console.log(readFileSync(join(runtime, "packages.txt"), "utf8"));
  // Check the executable through the bundled loader; workflows separately exercise extension dlopen.
  console.log(run(join(output, "thoughtworks-server"), ["--version"]));
} finally {
  rmSync(scratch, { recursive: true, force: true });
}
