# CLAUDE.md

This file provides guidance to AI assistants working in this repository.

## Overview

UnifyZip (Rust) is a ZIP-only archive normalization utility. It scans ZIP
inputs, filters entries with anchored case-insensitive regexes, removes a
redundant wrapper hierarchy, and atomically rewrites each archive with
deterministic bytes. The full behavior contract is the formal refactor specification the
implementation was built against (an external task attachment, not
vendored in this repository); `README.md` is the user-facing summary.

## Build and checks

The toolchain is pinned by `rust-toolchain.toml` (Rust 1.98.0).

```bash
cargo test --locked
cargo fmt --all -- --check
cargo clippy --locked --all-targets -- -D warnings
cargo build --release --locked
```

CI (`.github/workflows/ci.yml`) runs these on Linux x64 and builds/tests
five native targets: `x86_64-pc-windows-gnu`, `aarch64-pc-windows-gnullvm`,
`x86_64-unknown-linux-gnu`, `aarch64-unknown-linux-gnu`, and
`aarch64-apple-darwin`. Do not invent targets such as
`aarch64-pc-windows-gnu`, which does not exist.

## Layout

- `src/config.rs` — the 18-key strict INI parser. Built-in defaults are
  parsed from the shipped `unify_zip.ini` via `include_str!`, so the file
  and the defaults are the same information source.
- `src/zip_io.rs` — DOS timestamps (UTC convention via the `time` crate),
  CP437 decoding, a streaming central-directory parser (`read_entries`:
  sees duplicate names and encrypted flags that the `zip` crate's index
  hides), streaming write/verify with CRC32 + SHA-256.
- `src/normalize.rs` — pure conversion planning: name validation,
  RemarkableFile protection, filtering, empty-folder handling, common
  prefix stripping, time/attribute assignment, deterministic sorting,
  collision checks.
- `src/transaction.rs` — per-archive lock, exclusive temp files, journaled
  commit/rollback, trash-or-delete disposal.
- `src/processor.rs` — discovery, per-archive pipeline, progress, dry-run,
  batch summary and exit-code accounting.
- `src/main.rs` — clap CLI (`--config`, `--verbose`, `--dry-run`); version
  from Cargo metadata.

## Invariants to preserve

- Only ZIP is opened, input or output. Embedded archives are plain files.
- The original archive is disposed of only after the new ZIP is generated,
  fully verified, and published; same-name replacement goes through a
  journaled backup so the single good copy is never lost.
- Excluded entries are never decompressed. Kept encrypted entries fail the
  archive. Empty-after-filter archives are left untouched.
- No whole-entry buffering: stream with fixed buffers and hash on the fly.
- Identical inputs + settings + release build produce identical ZIP bytes
  on every target (fixed creator system/flags/ZIP64/compression backend).
- Tests use dedicated tempdirs and assert source hashes/mtimes after
  failures; filesystem failure injection belongs at `transaction` boundary
  tests, never behind CLI switches.

## Configuration notes

- Deprecated keys (`PriorityClass`, `BatchDecompress`,
  `RecyclesIndividualFiles`, `IgnoresEncryptedFiles`) are accepted, warned
  about once, and ignored. They must not reappear as fields or options.
- `unify_zip.ini` at the repository root defines the shipped and built-in defaults.
  Keep the README configuration table and default tests in sync with it.
