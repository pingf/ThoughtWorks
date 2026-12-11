# Release preparation and plugin API snapshots

ThoughtWorks keeps the upstream plugin ABI **`openidea:plugin`**. The local product
name and SDK directory name do not rename this wire contract.

## Development versus a release tag

At integration target `047cac20`, the development WIT is **1.4.0**, while
`sdk/rust/thoughtworks-plugin/tests/api/released/` freezes **1.3.0**. This is the
expected development state: SDK compatibility tests compare the new API against
the previous release. Do not overwrite the snapshot merely to make CI pass.

For an actual release, `release:prepare` synchronizes the snapshot only when the
current API is newer. The release workflow checks that the tag contains the
synchronized snapshot **before creating a draft release or uploading assets**.
This is a release-only gate, not a demand to freeze every development commit.

## Preparation safety checks

`scripts/release-prepare.ts` performs all input reads and validation before it
writes any version file or invokes Cargo:

- The requested version must be a stable `x.y.z` (optionally prefixed with `v`)
  and newer than the existing application version. Leading-zero, malformed,
  prerelease and build-metadata inputs are rejected.
- `Cargo.toml`, `package.json` and `src-tauri/tauri.conf.json` must contain valid,
  matching application versions. The lockfile must be present. JSON updates
  replace the top-level version, not similarly named nested fields, and preserve
  formatting, including compact JSON.
- Every top-level `.wit` file in the host, SDK and released snapshot must have
  one valid `package openidea:plugin@x.y.z;` declaration. Files within each WIT
  directory must agree on the version; `plugin.wit` must exist.
- Host `wit/` and `sdk/rust/thoughtworks-plugin/wit/` must match file-for-file.
- The development API cannot be older than the released snapshot. Under the
  same API version, the complete WIT file sets must be byte-identical; the tool
  does not silently overwrite a frozen API, even for comment-only differences.

On a rejected preflight, neither file contents nor mtimes change, and Cargo is
not called. If Cargo or a subsequent snapshot write fails after application
version writes have begun, preparation attempts to restore the original version
files, lockfile and affected snapshot contents. This recovery is not a
filesystem transaction: process termination or persistent filesystem errors can
still require manual recovery.

The TypeScript preflight validates package declarations and file consistency,
not the complete WIT grammar or structural ABI compatibility. Run the SDK's
parser/coverage/frozen-API tests against the **old** snapshot before preparing a
release; replacing the snapshot first would discard that comparison baseline.

## Release-only workflow gate

The `Plugin API snapshot matches wit/` step imports the dependency-free TypeScript
module through `actions/github-script@v8` (Node 24) and calls only the read-only
`checkReleaseSnapshot` function. It does **not** run the release main entry,
update versions, spawn Cargo or copy a snapshot. It rejects missing, rebranded,
inconsistent or unsynchronized WIT rather than accepting two empty parser
results as a match.

The integration changes only this gate in the workflow. ThoughtWorks artifact
names, optional app/plugin signing, and the existing behavior that skips
`latest.json` when no signed bundles exist are preserved.

## Real builds are required before publishing

The integration audit reports **42 stale WASM source fingerprints**. They are
not repaired by release preparation, and this change intentionally leaves both
WASM artifacts and their `.sources` files untouched.

Before a real release:

1. Validate the development API against the existing released snapshot, including
   SDK and host compatibility tests.
2. Intentionally run release preparation for the chosen application version,
   review all resulting version/lockfile/snapshot changes, and verify that the
   snapshot was synchronized only as part of this release preparation.
3. With `wasm32-wasip2` and the plugin build dependencies installed, run
   `plugins/build.sh` to **actually rebuild** the components and generate their
   fingerprints from that build. Do not copy upstream fingerprints, hash sources
   without rebuilding, or merely edit `.sources` files to satisfy CI.
4. Run `plugins/build.sh --check` and the relevant host/SDK tests, review the
   generated artifacts, and only then commit/tag/publish through the normal
   release process.

## Validation performed for this change

- **61 passing tests** in `scripts/release-prepare.test.ts`, using an isolated
  temporary Vitest configuration. All mutable repositories are temporary
  fixtures, and preparation's Cargo callback is mocked.
- The real host/SDK/released WIT is read as a contract fixture; only temporary
  copies are prepared. The real WIT and snapshot are checked again for unchanged
  contents after the test.
- Invalid target/current versions, malformed or inconsistent JSON, missing
  inputs, wrong WIT namespaces, mixed versions, SDK drift, snapshot drift and
  API downgrades are rejected without writes or Cargo invocation.
- A simulated Cargo failure after a simulated lockfile rewrite restores original
  file contents.
- The exact workflow gate script is executed with Node against temporary
  unprepared/prepared repositories; refusal/success and no writes are verified.
- Targeted TypeScript checking uses `tsc --ignoreConfig --noEmit` with NodeNext,
  strict mode and `noUncheckedIndexedAccess`; formatting is checked with oxfmt.

No real release main entry, Cargo update, version write, snapshot synchronization,
plugin rebuild, signing, upload or publication was performed on the checkout.
The workflow's gate was tested locally with Node 26; the hosted Node 24 action
and the complete publishing workflow were not executed.
