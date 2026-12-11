<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="src-tauri/icons/source/thoughtworks-wordmark-dark.svg">
    <img src="src-tauri/icons/source/thoughtworks-wordmark.svg" alt="ThoughtWorks" height="56">
  </picture>
</p>

<p align="center">
  The IDE you know, rebuilt in Rust.
</p>

<p align="center">English · <a href="README.zh-CN.md">简体中文</a></p>

<p align="center">
  <a href="https://github.com/pingf/ThoughtWorks"><b>Source</b></a>
  &nbsp;·&nbsp;
  <a href="docs/en/index.mdx"><b>Documentation</b></a>
  &nbsp;·&nbsp;
  <a href="CONTRIBUTING.md">Contributing</a>
  &nbsp;·&nbsp;
  <a href="#benchmark">Benchmark</a>
  &nbsp;·&nbsp;
  <a href="#build">Build</a>
</p>

ThoughtWorks brings the IntelliJ IDEA way of working — its keymap, its tool windows,
its search-everything habits — to a native app with a Rust core.

Editor, code insight, debugger, Git, terminal, database and HTTP clients,
for 60+ languages. Builds for macOS, Windows and Linux.

On macOS you can also install it with Homebrew:

```bash
brew install --cask l0ng-ai/tap/openidea
```

## Benchmark

The measurements below are inherited from [OpenIDEA](https://github.com/l0ng-ai/openidea),
not measurements of this DishUI-based fork. They must not be used as ThoughtWorks performance claims.

Opening [freqtrade](https://github.com/freqtrade/freqtrade) (Python, ~770 files)
with warm caches, median of 5 runs:

|                             | OpenIDEA          | IntelliJ IDEA 2026.2.3 |
| --------------------------- | ----------------- | ---------------------- |
| Window with the project     | **0.9 s**         | 3.1 s                  |
| Ready (CPU settled)         | **1.1 s**         | 13.2 s                 |
| Memory (USS, all processes) | **169 MB**        | 2011 MB                |
| CPU time until ready        | **2.4 s**         | 47.9 s                 |
| Idle CPU                    | **4 %** of a core | 7 % of a core          |
| Quit                        | **0.3 s**         | 5.9 s                  |

A release build of upstream OpenIDEA from `main` and IDEA with default settings and plugins, on
Windows 11, 32-core AMD, 62 GB RAM.
IDEA analyses Python more deeply, so "ready" doesn't mean the same work on
both sides. Both are measured from the outside, the same way: see
[`perf/compare`](perf/compare) to run it on your machine and projects.

## Build

This application derives from OpenIDEA, with React UI implemented using DishUI and Rust services.
The integrated reference revision is `0590a255` (plugin API 1.10).
The current DishUI dependency is a local link to `../../references_can_update/dishui`; it requires
this workspace layout and the updated library build. Publish DishUI manually before switching
to a registry version; a standalone checkout is not yet a reproducible release build.
See [release preparation](docs/release-preparation.md) for version, API snapshot and plugin build gates.
See the [integration progress](../../plans/progress/README.md) and bilingual documentation
([English](docs/en/index.mdx) / [中文](docs/zh/index.mdx)); the documentation site configuration
is in `docs/docs.json` and has not been deployed.

```sh
pnpm install
pnpm tauri dev
```

Rust 1.96, Node 22, pnpm and the [Tauri prerequisites](https://v2.tauri.app/start/prerequisites/).

The dev profile uses light optimization (`opt-level = 1`) for workspace crates and
keeps line-table debug information. This reduces the macOS DWARF unwind section
below the compact unwind table's 16 MiB offset limit while retaining panic unwinding.
Dependencies remain at `opt-level = 2`. The first build after changing this profile
recompiles workspace crates.

Native notebook execution tests are opt-in and need two distinct Python environments
with `ipykernel` installed:

```sh
THOUGHTWORKS_TEST_PYTHON=/first/env/bin/python \
THOUGHTWORKS_TEST_PYTHON_SECOND=/second/env/bin/python \
cargo test -p ide-notebook --test kernel_runtime -- --ignored --test-threads=1
```


## License

[Apache 2.0](LICENSE). Bundled third-party assets are listed in [`THIRD_PARTY_LICENSES.md`](THIRD_PARTY_LICENSES.md).

<sub>Not affiliated with JetBrains. IntelliJ IDEA is a trademark of JetBrains s.r.o.</sub>
