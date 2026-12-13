# UnifyZip development

See [GUIDE.md](GUIDE.md) for CLI behavior and [unify_zip.ini](unify_zip.ini)
for the shipped settings.

## Build and checks

Use the toolchain in [rust-toolchain.toml](rust-toolchain.toml).

```bash
cargo fmt --all -- --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked
cargo build --release --locked
```

The entry test over 4 GiB runs separately with
`cargo test --locked t19_large_entry_over_4gib -- --ignored`.
The [CI workflow](.github/workflows/ci.yml) also runs `cargo audit` and
compares fixture hashes across native builds. Use its target triples
and linker settings for platform-specific checks. Tag pushes publish
the GitHub Release after `verify-fixture`.

## Invariants

- `src/config.rs` embeds `unify_zip.ini`. Keep the [configuration table](GUIDE.md#configuration)
  and tests in sync with both the shipped values and the defaults for
  omitted keys. Keep deprecated keys out of the active settings.
- `src/normalize.rs` validates entry paths before protection and filtering.
  Leave protected archives and archives with no remaining files untouched.
  Reject encrypted files that pass the filter.
- `src/zip_io.rs` reads the central directory directly to detect duplicate
  names. Stream kept file data through fixed-size buffers. Never decompress
  excluded files or open nested archives as ZIPs. Preserve byte-for-byte
  reproducibility across targets for the same inputs, settings, and build.
- `src/processor.rs` handles discovery and dry runs. Keep dry runs read-only,
  including when a journal exists.
- `src/transaction.rs` handles locking, publication, and recovery. Back up
  the source before replacing it under the same name. Dispose of the
  original only after verifying the published ZIP.

Use dedicated temporary directories for tests. Inject filesystem failures
at the transaction boundary. Check source hashes and modification times
after failures.
