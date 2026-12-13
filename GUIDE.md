# UnifyZip guide

## Usage

**Preview the changes first.** The [default settings](unify_zip.ini)
exclude TXT, INI, and other files. After conversion, UnifyZip asks the
operating system to move the original ZIP to the trash. With
`UsesRecycleBin=0`, it deletes the original permanently.

`unify_zip [OPTIONS] <INPUTS>...` accepts ZIP files and directories.

```bash
unify_zip -n archive.zip
unify_zip archive.zip
unify_zip -c custom.ini dir/
unify_zip -v dir/
```

- `-n`, `--dry-run` previews exclusions and their reasons, file counts,
  path and metadata changes, compression, and the planned output name.
  It reads metadata without decompressing files, creating temporary files,
  or running recovery. It cannot verify contents or tell whether the ZIP
  already matches the proposed output.
- `-c`, `--config` selects a [configuration file](#configuration).
- `-v`, `--verbose` sets the default log level to debug. `RUST_LOG` takes precedence.
- `--help` and `--version` exit before loading the configuration.

Directory scans include subfolders by default. Set `SearchSubfolders=0`
to scan only the specified directories. UnifyZip recognizes the `.zip`
extension regardless of case and processes each canonical path once.
Scans skip symlinks and other file formats. Explicit symlinks, non-ZIP
files, and missing inputs cause errors. A normal run can recover a missing
archive if its journal is present. A dry run cannot.

UnifyZip exits with `0` if no input failed, including when it skips all
archives. It exits with `1` for an invalid configuration or any failed
input and `2` for command-line syntax errors.

## Processing rules

1. UnifyZip converts backslashes to `/` in entry names. A valid Unicode
   Path extra field with a matching CRC takes precedence. Otherwise,
   UnifyZip reads names marked as UTF-8 as UTF-8 and all other names as
   CP437, even if the bytes also form valid UTF-8. It does not detect
   CP932. Invalid names marked as UTF-8 always fail validation.
2. Before filtering, UnifyZip rejects symlinks, special entries, absolute
   and drive-letter paths, control characters, and empty, `.`, or `..`
   path components. It rejects duplicate names and file/folder conflicts.
   It also checks for collisions after folding case and trimming trailing
   dots and spaces in each component.
3. `RemarkableFile` protects the original ZIP before filtering.
   `WarningLevel=1` skips the archive if all regular files match.
   Level `2` skips it if any file matches. If the planned output meets
   the same condition, UnifyZip warns and continues.
4. `ExcludeFile` takes precedence over `AppendFile`. If no regular files
   remain, UnifyZip leaves the original ZIP unchanged. It never decompresses
   excluded files. Kept files must use Stored or Deflate compression and
   must be unencrypted.
5. UnifyZip adds missing parent folders and, by default, drops folders
   with no kept files. `DeletesEmptyFolder=0` retains explicit empty
   folders. Modes `1` and `2` of `RemovesRedundantFolder` strip the longest
   parent path shared by kept files and retained empty folders. Mode `2`
   also names the ZIP after the outermost folder it removes. Otherwise,
   the output keeps the original base name and uses the extension `.zip`.
6. UnifyZip treats DOS timestamps as UTC. Invalid timestamps on kept files
   or retained folders fail conversion. The ZIP's modification time is
   the latest output file time. In folder time mode `2`, folders without
   files follow mode `0`. Mode `0` keeps explicit folder times and gives
   generated folders the newest descendant file time, or the newest
   descendant empty folder time if there are no files.
7. UnifyZip sorts entries by the UTF-8 bytes of their output names,
   stores directories without compression, and uses ZIP64 for large
   archives. It discards input comments and arbitrary extra fields.

## Replacement and recovery

UnifyZip streams file contents into a temporary ZIP in the source
directory. It checks entry names, types, timestamps, attributes,
compression, sizes, CRC32 values, and SHA-256 hashes before publishing
the result. The filesystem must support hard links.

With `PreCheck=1`, UnifyZip still builds and verifies the temporary ZIP.
If the bytes and desired name match the original, it updates only the
modification time when needed (`metadata-updated`). If the time also
matches within filesystem precision, it leaves the ZIP alone
(`already-normalized`). A different desired name still triggers replacement.

If another file occupies the output name, UnifyZip tries numbered names
in order, from `name_1.zip` through `name_9999.zip`. It checks availability
again when writing. For a same-name replacement, UnifyZip moves the
original to a backup first. The original path can briefly be absent.

UnifyZip checks the published ZIP before disposing of the original.
On Windows, recycling requires a fixed drive. Whether you can restore
the original depends on the Windows Recycle Bin settings and capacity.
If recycling reports a failure, UnifyZip stops processing that ZIP
without retrying as a permanent deletion.
The new ZIP and the original or backup may both remain.

After an interruption, leave the backup and `<archive>.unify_zip.journal`
in place. Run UnifyZip again on the original path or its directory
without `--dry-run`. It uses the journal to finish or roll back the
operation. If it cannot determine which files belong to the operation,
it reports an error.

A per-archive lock coordinates UnifyZip writes. Avoid changing the input
with another program during conversion. Recovery after power loss depends
on the filesystem. UnifyZip attempts to sync parent directories on Unix
and skips directory sync on Windows.

## Configuration

UnifyZip loads `unify_zip.ini` beside the executable. If absent, it uses
the settings embedded from the [shipped INI](unify_zip.ini). An explicit
`-c` file must exist. An unreadable or invalid configuration stops the
run before processing any archives.

Start with a copy of the shipped INI. To keep all files, clear
`ExcludeFile` and leave `AppendFile` empty. A partial INI uses the
values in the **Omitted** column for missing keys.

| Key | Shipped | Omitted | Meaning |
|---|---|---|---|
| `SearchSubfolders` | `1` | `1` | Include subfolders in directory scans |
| `UsesRecycleBin` | `1` | `1` | Request recycling of originals. `0` deletes them permanently |
| `PreCheck` | `1` | `1` | Compare the verified ZIP with the original |
| `DeletesEmptyFolder` | `1` | `1` | Drop folders without kept files |
| `RemovesRedundantFolder` | `1` | `1` | `0` keep shared parents, `1` strip them, `2` also rename the ZIP |
| `CompressLevel` | `0` | `-1` | `0` store, `-1` Deflate level 6, `1` through `9` Deflate at that level |
| `RemarkableFile` | `.*\.(zip\|lzh\|rar\|7z)` | empty | Protection pattern. Empty disables protection |
| `WarningLevel` | `1` | `0` | `0` off, `1` all files match, `2` any file matches |
| `AppendFile` | empty | empty | Include matching files. Empty includes all |
| `ExcludeFile` | `.*\.(exe\|scr\|com\|vbs\|folder\|jar\|db\|vix\|sue\|ion\|txt\|ini\|url\|jbf\|lst\|pe4)` | empty | Exclude matching files. Empty excludes none |
| `FileTimeMode` | `0` | `0` | `0` preserve, `1` use `FileTime` |
| `FileTime` | empty | empty | Required for `FileTimeMode=1` |
| `FolderTimeMode` | `2` | `2` | `0` preserve, `1` use `FolderTime`, `2` newest descendant file |
| `FolderTime` | empty | empty | Required for `FolderTimeMode=1` |
| `FileAttribute` | `32` | `-1` | File attributes |
| `FolderAttribute` | `0` | `-1` | Folder attributes |
| `ShowsProgress` | `0` | `1` | Show progress. Errors and the summary remain visible at `0` |
| `ExitsImmediately` | `0` | `0` | Skip the Enter prompt |

An interactive run normally waits once for Enter after the summary.
UnifyZip skips the prompt when standard input is not a terminal, when
`CI` is set, during a dry run, or when all inputs are protected.

### Values and syntax

- Use UTF-8. The parser accepts a BOM, CRLF, section headers, and
  full-line comments starting with `;` or `#`. It splits at the first
  `=`. Duplicate and unknown keys, malformed lines, and invalid values
  produce errors with line numbers.
- Key names and boolean values ignore case. Booleans accept `1` or `0`,
  `true` or `false`, `yes` or `no`, and `on` or `off`.
- Patterns use Rust `regex` syntax and match the entire entry path
  case-insensitively. Patterns can contain `=`, `#`, and `;`.
- Enter fixed times in UTC as `YYYY/MM/DD HH:MM:SS` for years 1980 through
  2107. Odd seconds round down to the preceding even second.
- Attribute value `-1` preserves the creator system and stored attributes
  except for the directory bit. Other values use DOS attributes. Add
  read-only (`1`), hidden (`2`), system (`4`), and archive (`32`) as needed.
  UnifyZip always derives the directory bit (`16`) from the entry type.
- UnifyZip ignores the legacy keys `PriorityClass`, `BatchDecompress`,
  `RecyclesIndividualFiles`, and `IgnoresEncryptedFiles` with one warning.

## Builds and packages

### Install or develop with Nix

The flake supports x86-64 and ARM64 Linux and macOS on Apple silicon.
Enable `nix-command` and `flakes` in Nix. The commands below use Nix 2.30
or later.

From the repository root, install UnifyZip in your profile and check the
installed version:

```bash
nix profile add .
unify_zip --version
```

To try UnifyZip without installing it, run `nix run . -- --help`.
For development, run `nix develop` from the repository root. The shell
provides the same Rust toolchain as the package, including rustfmt and
Clippy.

### Build with Cargo

Use the Rust toolchain in `rust-toolchain.toml`.

```bash
cargo test --locked
cargo build --release --locked
```

### CI packages

CI builds and tests `windows-x86_64-gnu`, `windows-aarch64-gnullvm`,
`linux-x86_64-gnu`, `linux-aarch64-gnu`, and `macos-aarch64`. Linux builds
use Ubuntu 22.04. The macOS build targets Apple silicon on macOS 11 or later.

CI compares the SHA-256 hashes of a converted fixture across all five
targets at compression levels `0`, `-1`, `1`, and `9`. Different builds can
produce different ZIP bytes.

Each `unify_zip-<target>.zip` contains the executable, `unify_zip.ini`,
`README.md`, `GUIDE.md`, `LICENSE`, and `fixture-output.sha256`. The separate
`unify_zip-<target>.sha256` file covers the package itself.

To publish a release, set the package version in `Cargo.toml`, run
`cargo update -w` so `Cargo.lock` records the same version, and commit
both files. Then tag `v<version>` and push the tag. The leading `X.Y.Z`
in the tag must match the version in `Cargo.toml`; a `-` anywhere in
the tag name, such as the `-beta.1` suffix, marks the release as a
prerelease. The workflow then builds, tests, and fixture-verifies all
five targets and publishes a GitHub Release containing the five
`unify_zip-<target>.zip` files and their `.sha256` files. Normal branch
pushes, pull requests, and manually started workflow runs do not
publish; they only keep the usual workflow artifacts.
