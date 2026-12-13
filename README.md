# UnifyZip

ZIP-only archive normalization tool written in Rust. It scans ZIP archives,
filters entries with case-insensitive full-path regular expressions, removes
a redundant wrapper folder hierarchy, and rewrites each archive atomically
with deterministic bytes. Other archive formats (RAR, 7-Zip, tar, LZH) are
treated as ordinary files: they are never opened inside an input ZIP and
never processed as inputs.

## Usage

```bash
unify_zip [OPTIONS] <INPUTS>...

unify_zip archive.zip
unify_zip -n archive.zip            # dry-run: print the plan, change nothing
unify_zip -c custom.ini dir/        # explicit config file
unify_zip -v dir/                   # verbose logging
```

- Inputs may be ZIP files (extension `.zip`, ASCII case-insensitive) or
  directories. Directory inputs are scanned recursively only when
  `SearchSubfolders=1`.
- Non-ZIP files found while scanning a directory are ignored. Explicitly
  named non-ZIP files, missing paths, and symlinks are errors. The same
  real file is processed once even if it is named several times.
- `--help` and `--version` never touch files. The version comes from
  `Cargo.toml`, not from a hard-coded string.
- Without `-c`, the configuration is `unify_zip.ini` next to the executable;
  when that file does not exist, the built-in defaults (identical to the
  shipped `unify_zip.ini`) are used. An explicit `-c` file must exist and
  parse strictly: invalid values abort before any archive is touched.

Exit codes: `0` when every archive converted or was skipped (already
normalized, protected, or empty after filtering), `1` when at least one
input failed or the configuration is invalid, `2` for command-line syntax
errors (clap).

## Processing rules

For each ZIP archive, in order:

1. Validate entry names and kinds. Absolute paths, drive/UNC paths, `.`/`..`
   components, NUL/control characters, empty components, duplicate names,
   file/directory collisions, symlinks and other special entries fail the
   whole archive and leave it untouched. Names are handled as `/`-separated
   UTF-8 strings: backslash separators are normalized to `/`, a valid
   Unicode Path extra field (CRC-checked) wins, UTF-8 names require valid
   UTF-8, other names decode as CP437. No CP932 guessing and no lossy
   conversion.
2. Remarkable-file protection: with `WarningLevel=1`, an archive whose
   regular files all match `RemarkableFile` is left completely unchanged;
   with `WarningLevel=2`, a single match protects it. Matching entries in
   the converted output are reported, never acted on.
3. Filter regular files: `keep = !ExcludeFile && (AppendFile empty ||
   AppendFile matches)`. If no file remains, or the archive had no regular
   files, the archive is left unchanged (no empty ZIP is generated). An
   encrypted file that would be kept fails the archive; an encrypted or
   CRC-broken *excluded* file is simply not read.
4. Directories: explicit directory entries are kept, all ancestors of kept
   files are synthesized, and with `DeletesEmptyFolder=1` directories that
   hold no kept file are dropped (with `0` they are retained). With
   `RemovesRedundantFolder=1` or `2`, the longest common parent path
   (component-wise, including the parents of retained empty folders) is
   stripped; mode `2` also names the output ZIP after the top stripped
   folder. Mode `0` never changes the hierarchy.
5. Timestamps are DOS timestamps with a fixed UTC convention (the host time
   zone never matters): file and folder times follow `FileTimeMode` /
   `FolderTimeMode` (preserve, fixed value, or newest descendant file), the
   empty-folder rules, and the ZIP file's own external mtime is set to the
   newest kept file's normalized time.
6. Attributes are DOS bits: `-1` preserves the stored external attributes
   and creator system; a value combines read-only (1), hidden (2), system
   (4) and archive (32), with the directory bit (16) derived from the entry
   kind. Specified attributes are written with DOS as the creator system on
   every host.
7. Output entries sort by the UTF-8 bytes of their output names (no natural
   sort). Compression: level `0` stores, `-1` deflates at level 6, `1..9`
   deflate at that level; directories are always stored and empty. ZIP64 is
   used when sizes, offsets, or entry counts require it.

Regular expressions use Rust `regex` syntax with case-insensitive,
whole-path matching (`\A(?:pattern)\z`). Patterns are not Boost.Regex:
syntax Rust does not support is a configuration error. Windows-ambiguous
output names (differing only in case, trailing dots, or trailing spaces)
fail instead of overwriting anything. Output name collisions with other
existing files resolve to the smallest free `name_1.zip`, `name_2.zip`, …
suffix, reserved atomically at commit time.

## Safety and recovery

Files are streamed entry by entry with fixed-size buffers; entry data is
never held whole in memory and nothing is extracted to a temporary folder.
The replacement ZIP is built in the archive's own directory under a
non-`.zip` temporary name, fully decoded and compared (names, kinds,
timestamps, attributes, compression, sizes, CRC32, SHA-256) against the
plan, synced, and given its final mtime before it becomes visible.

- Different output name: the verified ZIP is published with a no-replace
  atomic operation, and only then is the original disposed of.
- Same output name: the original is renamed to a backup first, the verified
  ZIP is published, and the backup is disposed of last. A small journal
  file (`<name>.unify_zip.journal`, fsynced at each step) plus a per-archive
  lock file make every intermediate state recoverable: on the next run the
  transaction is completed or rolled back from the recorded hashes. If the
  state is ambiguous, nothing is deleted and the preserved paths are
  reported. A backup needed for recovery is never removed by cleanup code.
- `UsesRecycleBin=1` sends disposed originals to the OS trash/recycle bin.
  If the trash is unavailable the operation fails and keeps both archives;
  it never falls back to permanent deletion. `UsesRecycleBin=0` deletes.
  Disposal is only accepted when the file is actually gone afterwards, so a
  recycle operation that silently aborts (reported as success by some
  platform APIs) is detected and treated as a failure. On Windows the
  recycle operation is issued directly (`SHFileOperationW` with
  `FOF_ALLOWUNDO`, no permanent-delete flag) rather than through a general
  purpose trash crate, and drives without a recycle bin (network or
  removable volumes, per `GetDriveTypeW`) are refused outright so the
  original is preserved instead of being permanently deleted. Per-archive `.unify_zip.lock` files are removed when the lock is released (acquirers re-verify the locked inode, so removal cannot split the lock).
- Sync guarantees depend on the OS and filesystem: file data is synced
  before publication, and parent directories are synced where the OS
  supports it (Unix). Windows has no portable directory sync, so durability
  against sudden power loss there rests on the filesystem journal. A
  network filesystem may weaken atomic rename/link guarantees further.

External process interference cannot be fully prevented; the lock file
excludes concurrent UnifyZip runs on the same archive, and the source
identity (device, inode, length, mtime) is re-verified immediately before
commit.

## Already-normalized check (PreCheck)

With `PreCheck=1`, a fully built and verified candidate is compared byte
for byte with the source. Only when the bytes, the planned output name, and
the external mtime already match is the archive reported
`AlreadyNormalized` and left alone (no replacement, no trash). Identical
bytes with a different planned name are still renamed; identical bytes with
only a wrong mtime get an mtime-only update (`MetadataUpdated`). Anything
short of byte equality reconverts. Because a canonical result may only be
reachable by rewriting (for example when the configured compression level
differs from the stored form), PreCheck cannot always skip the rewrite —
that is expected and safe.

## Dry-run

`-n/--dry-run` performs the same discovery, metadata validation,
protection, filtering, path, time, and attribute planning, and prints kept
and excluded entries with reasons, generated directories, the planned
output name (collision suffixes are re-checked at commit time), and planned
time/attribute changes. It creates no temporary ZIP, journal, or lock, and
changes no file, mtime, or trash state. Entry data is not read, so content
is reported as not verified: a dry-run never claims an archive is already
normalized.

## Configuration

`unify_zip.ini` ships with the binary and defines the 18 effective keys.
The executable uses these same settings when no INI file is present.
The default filter excludes TXT, INI, and other files from the output ZIP.
Run `unify_zip -n archive.zip` to preview exclusions. To keep
all files, clear `ExcludeFile` in the shipped INI.

To customize these defaults, start with a copy of the shipped INI.
UnifyZip does not merge a partial INI with the built-in settings.
Omitting `ExcludeFile` disables exclusions. Omitting `RemarkableFile` or
`WarningLevel` disables archive protection. If omitted, `ShowsProgress`
defaults to `1`, and `CompressLevel`, `FileAttribute`, and `FolderAttribute`
each default to `-1`.

| Key | Default | Values |
|---|---|---|
| `SearchSubfolders` | `1` | bool |
| `DeletesEmptyFolder` | `1` | bool |
| `UsesRecycleBin` | `1` | bool |
| `RemovesRedundantFolder` | `1` | `0`, `1`, `2` |
| `ShowsProgress` | `0` | bool |
| `CompressLevel` | `0` | `-1`, `0..9` |
| `AppendFile` | empty | regex or empty (empty keeps all) |
| `ExcludeFile` | `.*\.(exe\|scr\|com\|vbs\|folder\|jar\|db\|vix\|sue\|ion\|txt\|ini\|url\|jbf\|lst\|pe4)` | regex or empty |
| `FileTimeMode` | `0` | `0` preserve, `1` use `FileTime` |
| `FolderTimeMode` | `2` | `0` preserve, `1` use `FolderTime`, `2` newest descendant file |
| `FileTime` | empty | `YYYY/MM/DD HH:MM:SS`, required when `FileTimeMode=1` |
| `FolderTime` | empty | same format, required when `FolderTimeMode=1` |
| `FileAttribute` | `32` | `-1` or DOS bits `1, 2, 4, 32` (legacy `16` accepted, re-derived) |
| `FolderAttribute` | `0` | same |
| `RemarkableFile` | `.*\.(zip\|lzh\|rar\|7z)` | regex or empty (empty disables protection) |
| `WarningLevel` | `1` | `0` off, `1` all match, `2` any match |
| `ExitsImmediately` | `0` | bool |
| `PreCheck` | `1` | bool |

Booleans accept `0/1`, `true/false`, `yes/no`, `on/off` (case-insensitive).
The parser accepts any `[section]` header, `;`/`#` full-line comments, a
UTF-8 BOM, and CRLF. `=` splits only once, so regexes may contain `=`, `#`,
and `;`. Duplicate keys, unknown keys, malformed lines, out-of-range
numbers, invalid dates (leap years are honored, DOS range is
1980-01-01 00:00:00 to 2107-12-31 23:59:58, odd seconds round down), and
invalid regexes are configuration errors with line numbers.

Removed keys `PriorityClass`, `BatchDecompress`, `RecyclesIndividualFiles`,
and `IgnoresEncryptedFiles` are still accepted in old files, ignored, and
reported with one warning. In particular, `IgnoresEncryptedFiles=1` does
not exclude encrypted files: a kept encrypted entry fails the archive.

`ExitsImmediately=0` waits once for Enter at the end of an interactive
terminal run. It never waits when stdin is not a terminal, in dry-run, or
for `--help`/`--version`. `ShowsProgress=0` suppresses per-archive progress
but keeps errors and the final summary.

## Determinism guarantees

Given the same normalized entries (names, data, times, attributes, kinds),
the same configuration, and the same release build (locked dependencies),
the output ZIP bytes are identical on all five distribution targets:
creator system and version, flags, ZIP64 use, compression backend and
level, entry order, and comment/extra-field policy are all fixed. Input
comments, arbitrary extra fields, input entry order, working paths, and
execution time are not carried into the output. Byte equality with older
Rust builds or the original C++ UnifyZip is not guaranteed.

## Building

Requires the pinned Rust toolchain from `rust-toolchain.toml` (1.98.0):

```bash
cargo test --locked
cargo build --release --locked
```

## Distribution targets

CI builds and tests five artifacts on native runners (see
`.github/workflows/ci.yml`): `windows-x86_64-gnu` (MinGW-w64 GCC, static
CRT, no MinGW runtime DLLs), `windows-aarch64-gnullvm` (LLVM-MinGW target
via `rust-lld`; there is no official GCC/Binutils target for Windows
ARM64), `linux-x86_64-gnu` and `linux-aarch64-gnu` (GCC; the GNU binaries
require glibc 2.35 or newer, as built on Ubuntu 22.04), and `macos-aarch64`
(Apple Clang/Xcode SDK; requires macOS 11 or newer on ARM64). Each artifact
zip (`unify_zip-<target>.zip`) contains the single binary under its
platform name (executable bit preserved on Unix), `unify_zip.ini`, this
README, and the LICENSE, plus a sibling `.sha256` file. On every target the
same fixture bytes are converted with the same smoke configuration; an
aggregating job requires all five output hashes to be identical.

## Limitations

- Input and output archives are ZIP files only; encrypted entries that pass
  the filter fail the archive (no password support).
- Supported compression for reading is Stored and Deflate. Other methods
  fail the archive when kept.
- Timestamps are DOS timestamps (2-second resolution, years 1980–2107);
  invalid stored timestamps fail affected entries instead of being replaced
  with the current time.
- File names declared as UTF-8 must be valid UTF-8, and undecodable-special
  names fail rather than being lossily rewritten. CP932 names are decoded
  as CP437 when they are not valid UTF-8; fixing such mojibake is out of
  scope.
- The >4 GiB entry test is prepared but marked `#[ignore]`; run it
  explicitly with `cargo test -- --ignored` where resources allow. ZIP64
  behavior is covered by forced-ZIP64 and >65535-entry tests.
- Directory sync is best-effort on Unix and unavailable on Windows (see
  Safety above).

## License

MIT. See `LICENSE`. This implementation was written from the behavior of
the original UnifyZip (C++) as a reference; no original code is included.
