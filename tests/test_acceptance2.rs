//! Acceptance tests T15-T26 (see unify_zip_refactor_spec.md section 9).
//! T01-T14 live in tests/test_acceptance.rs.

use std::collections::BTreeMap;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use tempfile::TempDir;
use unify_zip::config::Config;
use unify_zip::processor::{ArchiveProcessor, ArchiveStatus, BatchSummary};
use unify_zip::zip_io::{crc32_of, hash_file, read_entries, DosDateTime};
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, ZipWriter};

const T2024: DosDateTime = DosDateTime {
    year: 2024,
    month: 1,
    day: 2,
    hour: 3,
    minute: 4,
    second: 6,
};

fn cfg_from(text: &str) -> Config {
    let lower = text.to_ascii_lowercase();
    let mut full = String::new();
    if !lower.contains("usesrecyclebin") {
        full.push_str("UsesRecycleBin=0\n");
    }
    if !lower.contains("exitsimmediately") {
        full.push_str("ExitsImmediately=1\n");
    }
    full.push_str(text);
    Config::parse_str(&full, "test").unwrap()
}

fn process(inputs: &[PathBuf], ini: &str) -> BatchSummary {
    ArchiveProcessor::new(cfg_from(ini), false).process_inputs(inputs)
}

fn process_dry(inputs: &[PathBuf], ini: &str) -> BatchSummary {
    ArchiveProcessor::new(cfg_from(ini), true).process_inputs(inputs)
}

fn write_zip(path: &Path, items: &[(&str, &[u8])]) {
    let file = fs::File::create(path).unwrap();
    let mut w = ZipWriter::new(file);
    for (name, data) in items {
        let opts = SimpleFileOptions::default()
            .compression_method(CompressionMethod::Stored)
            .last_modified_time(T2024.to_zip());
        if name.ends_with('/') {
            w.add_directory(name.to_string(), opts).unwrap();
        } else {
            w.start_file(name.to_string(), opts).unwrap();
            w.write_all(data).unwrap();
        }
    }
    w.finish().unwrap();
}

fn write_zip_full(path: &Path, items: &[(&str, &[u8], u32)]) {
    let file = fs::File::create(path).unwrap();
    let mut w = ZipWriter::new(file);
    for (name, data, external) in items {
        let opts = SimpleFileOptions::default()
            .compression_method(CompressionMethod::Stored)
            .last_modified_time(T2024.to_zip())
            .system(zip::System::Unix)
            .external_attributes(*external);
        if name.ends_with('/') {
            w.add_directory(name.to_string(), opts).unwrap();
        } else {
            w.start_file(name.to_string(), opts).unwrap();
            w.write_all(data).unwrap();
        }
    }
    w.finish().unwrap();
}

fn read_map(path: &Path) -> BTreeMap<String, Vec<u8>> {
    let file = fs::File::open(path).unwrap();
    let mut archive = zip::ZipArchive::new(file).unwrap();
    let mut out = BTreeMap::new();
    for i in 0..archive.len() {
        let mut f = archive.by_index(i).unwrap();
        let name = f.name().unwrap().into_owned();
        let mut data = Vec::new();
        std::io::Read::read_to_end(&mut f, &mut data).unwrap();
        out.insert(name, data);
    }
    out
}

fn dir_listing(dir: &Path) -> Vec<String> {
    let mut v: Vec<String> = fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    v.sort();
    v
}

fn set_mtime_unix(path: &Path, secs: i64) {
    filetime::set_file_mtime(path, filetime::FileTime::from_unix_time(secs, 0)).unwrap();
}

fn mtime_unix(path: &Path) -> i64 {
    fs::metadata(path)
        .unwrap()
        .modified()
        .unwrap()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs() as i64
}

// ---------- raw ZIP builder for hostile fixtures ----------
#[derive(Clone)]
struct RawEntry {
    name: Vec<u8>,
    flags: u16,
    method: u16,
    dos_time: u16,
    dos_date: u16,
    external: u32,
    made_by: u16,
    data: Vec<u8>,
    zip64: bool,
}

impl RawEntry {
    fn new(name: &[u8], data: &[u8]) -> Self {
        // 2024-02-29 12:00:00 packed
        let (date, time) = (((2024u16 - 1980) << 9) | (2 << 5) | 29, 12u16 << 11);
        Self {
            name: name.to_vec(),
            flags: 0,
            method: 0,
            dos_time: time,
            dos_date: date,
            external: 0o100644 << 16,
            made_by: (3u16 << 8) | 20,
            data: data.to_vec(),
            zip64: false,
        }
    }
}

fn build_raw(entries: &[RawEntry]) -> Vec<u8> {
    let mut out: Vec<u8> = Vec::new();
    let mut centrals: Vec<Vec<u8>> = Vec::new();
    for e in entries {
        let offset = out.len() as u64;
        let crc = crc32_of(&e.data);
        let (csize_field, usize_field) = if e.zip64 {
            (0xFFFF_FFFFu32, 0xFFFF_FFFFu32)
        } else {
            (e.data.len() as u32, e.data.len() as u32)
        };
        let mut extra64: Vec<u8> = Vec::new();
        if e.zip64 {
            extra64.extend_from_slice(&1u16.to_le_bytes());
            extra64.extend_from_slice(&16u16.to_le_bytes());
            extra64.extend_from_slice(&(e.data.len() as u64).to_le_bytes());
            extra64.extend_from_slice(&(e.data.len() as u64).to_le_bytes());
        }
        // local header
        out.extend_from_slice(b"PK\x03\x04");
        out.extend_from_slice(&(if e.zip64 { 45u16 } else { 20u16 }).to_le_bytes());
        out.extend_from_slice(&e.flags.to_le_bytes());
        out.extend_from_slice(&e.method.to_le_bytes());
        out.extend_from_slice(&e.dos_time.to_le_bytes());
        out.extend_from_slice(&e.dos_date.to_le_bytes());
        out.extend_from_slice(&crc.to_le_bytes());
        out.extend_from_slice(&csize_field.to_le_bytes());
        out.extend_from_slice(&usize_field.to_le_bytes());
        out.extend_from_slice(&(e.name.len() as u16).to_le_bytes());
        out.extend_from_slice(&(extra64.len() as u16).to_le_bytes());
        out.extend_from_slice(&e.name);
        out.extend_from_slice(&extra64);
        out.extend_from_slice(&e.data);
        // central header
        let mut c: Vec<u8> = Vec::new();
        c.extend_from_slice(b"PK\x01\x02");
        c.extend_from_slice(&e.made_by.to_le_bytes());
        c.extend_from_slice(&(if e.zip64 { 45u16 } else { 20u16 }).to_le_bytes());
        c.extend_from_slice(&e.flags.to_le_bytes());
        c.extend_from_slice(&e.method.to_le_bytes());
        c.extend_from_slice(&e.dos_time.to_le_bytes());
        c.extend_from_slice(&e.dos_date.to_le_bytes());
        c.extend_from_slice(&crc.to_le_bytes());
        c.extend_from_slice(&csize_field.to_le_bytes());
        c.extend_from_slice(&usize_field.to_le_bytes());
        c.extend_from_slice(&(e.name.len() as u16).to_le_bytes());
        c.extend_from_slice(&(extra64.len() as u16).to_le_bytes());
        c.extend_from_slice(&0u16.to_le_bytes()); // comment
        c.extend_from_slice(&0u16.to_le_bytes()); // disk
        c.extend_from_slice(&0u16.to_le_bytes()); // internal attrs
        c.extend_from_slice(&e.external.to_le_bytes());
        // The offset always fits in these fixtures; when ZIP64 sizes are
        // forced, the extra field above carries only the two size values,
        // which readers apply to the 0xFFFFFFFF size fields.
        c.extend_from_slice(&(offset as u32).to_le_bytes());
        c.extend_from_slice(&e.name);
        c.extend_from_slice(&extra64);
        centrals.push(c);
    }
    let cd_start = out.len() as u64;
    for c in &centrals {
        out.extend_from_slice(c);
    }
    let cd_size = out.len() as u64 - cd_start;
    out.extend_from_slice(b"PK\x05\x06");
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&(entries.len() as u16).to_le_bytes());
    out.extend_from_slice(&(entries.len() as u16).to_le_bytes());
    out.extend_from_slice(&(cd_size as u32).to_le_bytes());
    out.extend_from_slice(&(cd_start as u32).to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out
}

fn write_raw(path: &Path, entries: &[RawEntry]) {
    fs::write(path, build_raw(entries)).unwrap();
}

fn expect_failed_unchanged(dir: &Path, zip: &Path, ini: &str) -> BatchSummary {
    let sha = hash_file(zip).unwrap();
    let mt = mtime_unix(zip);
    let listing: Vec<String> = dir_listing(dir)
        .into_iter()
        .filter(|n| !n.ends_with(".unify_zip.lock"))
        .collect();
    let s = process(&[zip.to_path_buf()], ini);
    assert_eq!(s.failed, 1, "{:?}", s.results);
    assert_eq!(s.converted, 0);
    assert_eq!(
        hash_file(zip).unwrap(),
        sha,
        "source bytes must be unchanged"
    );
    assert_eq!(mtime_unix(zip), mt, "source mtime must be unchanged");
    // The persistent lock file may remain (by design); no journal, temp, or
    // partial output may appear.
    let listing_after: Vec<String> = dir_listing(dir)
        .into_iter()
        .filter(|n| !n.ends_with(".unify_zip.lock"))
        .collect();
    assert_eq!(listing_after, listing, "no partial output may appear");
    s
}

// ---------- T15 ----------
#[test]
fn t15_corrupt_encrypted_unsupported_fail() {
    let dir = TempDir::new().unwrap();

    // CRC-corrupt kept file (Stored content byte flipped after writing).
    let z = dir.path().join("crc.zip");
    write_zip(&z, &[("a.txt", b"UNIQUECONTENT12345"), ("b.txt", b"ok")]);
    let mut bytes = fs::read(&z).unwrap();
    let pos = bytes
        .windows(8)
        .position(|w| w == b"UNIQUECO")
        .expect("stored content present");
    bytes[pos] ^= 0xFF;
    fs::write(&z, &bytes).unwrap();
    expect_failed_unchanged(dir.path(), &z, "RemovesRedundantFolder=0\n");

    // Broken ZIP (garbage).
    let z2 = dir.path().join("broken.zip");
    fs::write(&z2, b"this is not a zip archive at all").unwrap();
    expect_failed_unchanged(dir.path(), &z2, "");

    // Encrypted flag on a kept entry.
    let z3 = dir.path().join("enc.zip");
    let mut e = RawEntry::new(b"secret.txt", b"data");
    e.flags = 0x0001;
    write_raw(&z3, &[e, RawEntry::new(b"ok.txt", b"ok")]);
    expect_failed_unchanged(dir.path(), &z3, "RemovesRedundantFolder=0\n");

    // Deprecated IgnoresEncryptedFiles=1 must NOT auto-exclude the
    // encrypted entry: it is kept by the filter and therefore fails.
    let z3b = dir.path().join("enc-deprecated.zip");
    let mut e3 = RawEntry::new(b"secret.txt", b"data");
    e3.flags = 0x0001;
    write_raw(&z3b, &[e3]);
    expect_failed_unchanged(
        dir.path(),
        &z3b,
        "RemovesRedundantFolder=0\nIgnoresEncryptedFiles=1\n",
    );

    // Unsupported compression method (99) on a kept entry.
    let z4 = dir.path().join("method.zip");
    let mut e2 = RawEntry::new(b"a.txt", b"data");
    e2.method = 99;
    write_raw(&z4, &[e2]);
    expect_failed_unchanged(dir.path(), &z4, "RemovesRedundantFolder=0\n");

    // Data-descriptor flag set in local+central but no descriptor present
    // between data and the next local header: structural corruption.
    {
        let z = dir.path().join("dd.zip");
        let mut e1 = RawEntry::new(b"a.txt", b"hello");
        e1.flags = 0x0008;
        let e2 = RawEntry::new(b"b.txt", b"world");
        write_raw(&z, &[e1, e2]);
        expect_failed_unchanged(dir.path(), &z, "RemovesRedundantFolder=0\n");
    }
}

// ---------- T16 ----------
#[test]
fn t16_excluded_corrupt_and_encrypted_are_ignored() {
    let dir = TempDir::new().unwrap();
    // Excluded corrupt file + excluded encrypted file; kept file converts.
    let z = dir.path().join("mix.zip");
    let mut bad = RawEntry::new(b"bad.tmp", b"CORRUPTCONTENT!");
    bad.data = b"CORRUPTCONTENT!".to_vec();
    let mut enc = RawEntry::new(b"enc.bin", b"hidden");
    enc.flags = 0x0001;
    write_raw(
        &z,
        &[RawEntry::new(b"keep.txt", b"keepme"), bad.clone(), enc],
    );
    // Corrupt the stored bad.tmp content in place.
    let mut bytes = fs::read(&z).unwrap();
    let pos = bytes.windows(7).position(|w| w == b"CORRUPT").unwrap();
    bytes[pos] ^= 0xFF;
    fs::write(&z, &bytes).unwrap();

    let s = process(
        std::slice::from_ref(&z),
        "RemovesRedundantFolder=0\nExcludeFile=.*\\.(tmp|bin)\n",
    );
    assert_eq!(s.converted, 1, "{:?}", s.results);
    let got = read_map(&z);
    assert_eq!(got.len(), 1);
    assert_eq!(got["keep.txt"], b"keepme");
}

// ---------- T17 ----------
#[test]
fn t17_dangerous_names_fail() {
    let dir = TempDir::new().unwrap();
    let cases: Vec<(&str, Vec<RawEntry>)> = vec![
        ("parent", vec![RawEntry::new(b"../evil.txt", b"x")]),
        ("absolute", vec![RawEntry::new(b"/abs.txt", b"x")]),
        ("drive", vec![RawEntry::new(b"C:\\evil.txt", b"x")]),
        (
            "unc",
            vec![RawEntry::new(b"\\\\server\\share\\x.txt", b"x")],
        ),
        ("nul", vec![RawEntry::new(b"a\0b.txt", b"x")]),
        ("emptycomp", vec![RawEntry::new(b"a//b.txt", b"x")]),
        ("dotcomp", vec![RawEntry::new(b"a/./b.txt", b"x")]),
        (
            "duplicate",
            vec![
                RawEntry::new(b"dup.txt", b"1"),
                RawEntry::new(b"dup.txt", b"2"),
            ],
        ),
        (
            "folded",
            vec![
                RawEntry::new(b"Name.txt", b"1"),
                RawEntry::new(b"name.txt", b"2"),
            ],
        ),
        (
            "trailingdot",
            vec![
                RawEntry::new(b"a.txt", b"1"),
                RawEntry::new(b"a.txt.", b"2"),
            ],
        ),
        (
            "filechild",
            vec![RawEntry::new(b"a", b"1"), RawEntry::new(b"a/b.txt", b"2")],
        ),
    ];
    for (name, entries) in cases {
        let z = dir.path().join(format!("{name}.zip"));
        write_raw(&z, &entries);
        expect_failed_unchanged(dir.path(), &z, "RemovesRedundantFolder=0\n");
    }

    // NTFS sigma folding: U+03C2 (final sigma) collides with U+03A3 parent.
    {
        let z = dir.path().join("sigmafold.zip");
        let mut e1 = RawEntry::new("Σ".as_bytes(), b"1");
        e1.flags = 0x800;
        let mut e2 = RawEntry::new("ς/x.txt".as_bytes(), b"2");
        e2.flags = 0x800;
        write_raw(&z, &[e1, e2]);
        expect_failed_unchanged(dir.path(), &z, "RemovesRedundantFolder=0\n");
    }
    // Symlink named like a directory (trailing slash) still fails.
    {
        let z = dir.path().join("symlinkslash.zip");
        let mut e = RawEntry::new(b"link/", b"target");
        e.external = 0o120777u32 << 16;
        write_raw(&z, &[e, RawEntry::new(b"ok.txt", b"ok")]);
        expect_failed_unchanged(dir.path(), &z, "RemovesRedundantFolder=0\n");
    }
    // DOS directory bit without a trailing slash is a directory entry.
    {
        let z = dir.path().join("dosdir.zip");
        let mut e = RawEntry::new(b"dosdir", b"");
        e.external = 0x10;
        e.made_by = 20;
        write_raw(&z, &[e, RawEntry::new(b"dosdir/inner.txt", b"in")]);
        let s = process(std::slice::from_ref(&z), "RemovesRedundantFolder=0\n");
        assert_eq!(s.converted, 1, "{:?}", s.results);
        assert!(read_entries(&z)
            .unwrap()
            .iter()
            .any(|e| e.name == "dosdir/"));
    }

    // Symlink and FIFO entries: whole-archive failure.
    for (label, mode) in [("symlink", 0o120777u32), ("fifo", 0o010644u32)] {
        let z = dir.path().join(format!("{label}.zip"));
        let mut e = RawEntry::new(b"link", b"target");
        e.external = mode << 16;
        write_raw(&z, &[e, RawEntry::new(b"ok.txt", b"ok")]);
        expect_failed_unchanged(dir.path(), &z, "RemovesRedundantFolder=0\n");
    }

    // A dangerous entry even when it would be excluded still fails the
    // archive on validation (name safety precedes filtering).
    let z = dir.path().join("danger_excluded.zip");
    write_raw(
        &z,
        &[
            RawEntry::new(b"keep.txt", b"ok"),
            RawEntry::new(b"../evil.tmp", b"x"),
        ],
    );
    expect_failed_unchanged(dir.path(), &z, "ExcludeFile=.*\\.tmp\n");
}

// ---------- T18 ----------
#[test]
fn t18_name_encodings() {
    let dir = TempDir::new().unwrap();

    // UTF-8 Japanese name preserved.
    let z = dir.path().join("jp.zip");
    write_zip(&z, &[("日本語ファイル.txt", b"jp".as_slice())]);
    let s = process(std::slice::from_ref(&z), "RemovesRedundantFolder=0\n");
    assert_eq!(s.converted, 1, "{:?}", s.results);
    assert!(read_map(&z).contains_key("日本語ファイル.txt"));

    // CP437 name: 0x82 is 'é' in CP437.
    let z2 = dir.path().join("cp437.zip");
    write_raw(&z2, &[RawEntry::new(b"caf\x82.txt", b"cp")]);
    let s = process(std::slice::from_ref(&z2), "RemovesRedundantFolder=0\n");
    assert_eq!(s.converted, 1, "{:?}", s.results);
    let got = read_map(&z2);
    assert!(got.contains_key("café.txt"), "{got:?}");

    // UTF-8 flag set but bytes are not valid UTF-8: explicit failure.
    let z3 = dir.path().join("badflag.zip");
    let mut e = RawEntry::new(b"bad\x82name.txt", b"x");
    e.flags = 0x800;
    write_raw(&z3, &[e]);
    expect_failed_unchanged(dir.path(), &z3, "RemovesRedundantFolder=0\n");

    // Unflagged names are CP437 even when the bytes also parse as UTF-8:
    // C3 A9 is U+251C U+2310 in CP437, not U+00E9.
    let z5 = dir.path().join("cp437utf8.zip");
    write_raw(&z5, &[RawEntry::new(b"\xc3\xa9.txt", b"cp")]);
    let s = process(std::slice::from_ref(&z5), "RemovesRedundantFolder=0\n");
    assert_eq!(s.converted, 1, "{:?}", s.results);
    assert!(
        read_map(&z5).contains_key("\u{251c}\u{2310}.txt"),
        "{:?}",
        read_map(&z5).keys().collect::<Vec<_>>()
    );

    // Backslash separators normalize to '/'.
    let z4 = dir.path().join("bs.zip");
    write_raw(&z4, &[RawEntry::new(b"dir\\sub\\file.txt", b"bs")]);
    let s = process(std::slice::from_ref(&z4), "RemovesRedundantFolder=0\n");
    assert_eq!(s.converted, 1, "{:?}", s.results);
    assert!(read_map(&z4).contains_key("dir/sub/file.txt"));
}

// ---------- T19 ----------
#[test]
fn t19_zip64_forced_and_many_entries() {
    let dir = TempDir::new().unwrap();

    // Small fixture with forced ZIP64 extra fields.
    let z = dir.path().join("z64.zip");
    let mut e = RawEntry::new(b"a.txt", b"zip64-forced-content");
    e.zip64 = true;
    write_raw(&z, &[e]);
    // Sanity: our reader sees it as a normal entry.
    assert_eq!(read_entries(&z).unwrap().len(), 1);
    let s = process(std::slice::from_ref(&z), "RemovesRedundantFolder=0\n");
    assert_eq!(s.converted, 1, "{:?}", s.results);
    assert_eq!(read_map(&z)["a.txt"], b"zip64-forced-content");

    // >65535 entries forces ZIP64 central directory in the output.
    let big = dir.path().join("many.zip");
    {
        let file = fs::File::create(&big).unwrap();
        let mut w = ZipWriter::new(file);
        let opts = SimpleFileOptions::default()
            .compression_method(CompressionMethod::Stored)
            .last_modified_time(T2024.to_zip())
            .large_file(true);
        for i in 0..65_537u32 {
            w.start_file(format!("f{i:06}.txt"), opts).unwrap();
            w.write_all(i.to_string().as_bytes()).unwrap();
        }
        w.finish().unwrap();
    }
    let s = process(
        std::slice::from_ref(&big),
        "RemovesRedundantFolder=0\nCompressLevel=0\n",
    );
    assert_eq!(s.converted, 1, "{:?}", s.results);
    let entries = read_entries(&big).unwrap();
    assert_eq!(entries.len(), 65_537);
    let got = read_map(&big);
    assert_eq!(got["f000000.txt"], b"0");
    assert_eq!(got["f065536.txt"], b"65536");

    // Exactly 65,535 entries in plain ZIP32 (count field 0xFFFF, no ZIP64
    // locator) must be read literally.
    let z32 = dir.path().join("count65535.zip");
    let many: Vec<RawEntry> = (0..65_535u32)
        .map(|i| RawEntry::new(format!("f{i:05}").as_bytes(), b"x"))
        .collect();
    write_raw(&z32, &many);
    assert_eq!(read_entries(&z32).unwrap().len(), 65_535);
}

/// Large-entry (>4 GiB) test: prepared but only run explicitly because of
/// its resource use (streamed zeros, ~4.5 GiB logical content).
#[test]
#[ignore = "large-entry resource test; run with --ignored"]
fn t19_large_entry_over_4gib() {
    let dir = TempDir::new().unwrap();
    let z = dir.path().join("huge.zip");
    {
        let file = fs::File::create(&z).unwrap();
        let mut w = ZipWriter::new(file);
        let opts = SimpleFileOptions::default()
            .compression_method(CompressionMethod::Deflated)
            .compression_level(Some(1))
            .last_modified_time(T2024.to_zip())
            .large_file(true);
        w.start_file("zeros.bin", opts).unwrap();
        let zeros = vec![0u8; 1024 * 1024];
        for _ in 0..4608 {
            w.write_all(&zeros).unwrap(); // 4.5 GiB of zeros
        }
        w.finish().unwrap();
    }
    let s = process(
        std::slice::from_ref(&z),
        "RemovesRedundantFolder=0\nCompressLevel=1\n",
    );
    assert_eq!(s.converted, 1, "{:?}", s.results);
    let entries = read_entries(&z).unwrap();
    assert_eq!(entries[0].size, 4608 * 1024 * 1024);
}

// ---------- T20 ----------
#[test]
fn t20_output_name_collisions() {
    let dir = TempDir::new().unwrap();
    // Mode-2 desired name wrapper.zip is taken, then wrapper_1.zip too.
    let existing = dir.path().join("wrapper.zip");
    fs::write(&existing, b"pre-existing").unwrap();
    let existing1 = dir.path().join("wrapper_1.zip");
    fs::write(&existing1, b"pre-existing-1").unwrap();

    let src = dir.path().join("book.zip");
    write_zip(
        &src,
        &[
            ("wrapper/a.txt", b"a".as_slice()),
            ("wrapper/b.txt", b"b".as_slice()),
        ],
    );
    let s = process(std::slice::from_ref(&src), "RemovesRedundantFolder=2\n");
    assert_eq!(s.converted, 1, "{:?}", s.results);
    assert!(!src.exists(), "source disposed after successful conversion");
    assert_eq!(fs::read(&existing).unwrap(), b"pre-existing");
    assert_eq!(fs::read(&existing1).unwrap(), b"pre-existing-1");
    let out2 = dir.path().join("wrapper_2.zip");
    assert!(out2.exists(), "minimal free suffix _2 must be used");
    assert!(read_map(&out2).contains_key("a.txt"));

    // Concurrent creator: another process grabs the planned name while the
    // conversion runs; commit must pick the next suffix and never overwrite.
    let sub2 = dir.path().join("race");
    fs::create_dir(&sub2).unwrap();
    let src2 = sub2.join("book.zip");
    let mut big = Vec::with_capacity(8 * 1024 * 1024);
    let mut state = 0x1234_5678u32;
    for _ in 0..(8 * 1024 * 1024) {
        state ^= state << 13;
        state ^= state >> 17;
        state ^= state << 5;
        big.push((state >> 24) as u8);
    }
    write_zip(
        &src2,
        &[
            ("wrapper/big.bin", big.as_slice()),
            ("wrapper/a.txt", b"a".as_slice()),
        ],
    );
    let grabbed = sub2.join("wrapper.zip");
    let grabber = {
        let grabbed = grabbed.clone();
        std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(50));
            std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&grabbed)
                .map(|mut f| {
                    f.write_all(b"racer-content").unwrap();
                    true
                })
                .unwrap_or(false)
        })
    };
    let s = process(
        std::slice::from_ref(&src2),
        "RemovesRedundantFolder=2\nCompressLevel=9\n",
    );
    let grabbed_ok = grabber.join().unwrap();
    assert_eq!(s.converted, 1, "{:?}", s.results);
    if grabbed_ok {
        assert_eq!(
            fs::read(&grabbed).unwrap(),
            b"racer-content",
            "racer file must be intact"
        );
        let ours = sub2.join("wrapper_1.zip");
        assert!(ours.exists(), "our output must use the next suffix");
        assert!(read_map(&ours).contains_key("a.txt"));
    } else {
        assert!(
            read_map(&grabbed).contains_key("a.txt"),
            "we won the race; output is ours"
        );
    }
}

// ---------- T21 ----------
#[test]
fn t21_write_failure_preserves_source() {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let dir = TempDir::new().unwrap();
        let ro = dir.path().join("ro");
        fs::create_dir(&ro).unwrap();
        let z = ro.join("a.zip");
        write_zip(&z, &[("x.txt", b"data".as_slice())]);
        let sha = hash_file(&z).unwrap();
        fs::set_permissions(&ro, fs::Permissions::from_mode(0o555)).unwrap();
        let s = process(std::slice::from_ref(&z), "RemovesRedundantFolder=0\n");
        fs::set_permissions(&ro, fs::Permissions::from_mode(0o755)).unwrap();
        assert_eq!(s.failed, 1, "{:?}", s.results);
        assert_eq!(hash_file(&z).unwrap(), sha);
        assert_eq!(dir_listing(&ro), vec!["a.zip".to_string()]);
    }
}

// ---------- T22 (integration-level journal recovery) ----------
fn hex_encode(text: &str) -> String {
    text.as_bytes().iter().map(|b| format!("{b:02x}")).collect()
}

fn write_journal_manual(
    source: &Path,
    state: &str,
    temp: Option<&Path>,
    output: Option<&Path>,
    backup: Option<&Path>,
    source_sha: &str,
    output_sha: &str,
) {
    let enc = |p: Option<&Path>| {
        p.map(|p| hex_encode(&p.to_string_lossy()))
            .unwrap_or_default()
    };
    let text = format!(
        "state={state}\nsource={}\ntemp={}\noutput={}\nbackup={}\nsource_sha256={source_sha}\noutput_sha256={output_sha}\nzip_unix_time=0\n",
        hex_encode(&source.to_string_lossy()),
        enc(temp),
        enc(output),
        enc(backup),
    );
    let journal = source.with_file_name(format!(
        "{}.unify_zip.journal",
        source.file_name().unwrap().to_string_lossy()
    ));
    fs::write(journal, text).unwrap();
}

#[test]
fn t22_recovery_prepared_and_backed_up_via_processor() {
    let dir = TempDir::new().unwrap();

    // Prepared: stale temp present; processing proceeds normally.
    let z = dir.path().join("prep.zip");
    write_zip(&z, &[("a.txt", b"hello".as_slice())]);
    let sha = hash_file(&z).unwrap();
    let temp = dir.path().join(".unify_zip-stale.tmp");
    fs::write(&temp, b"partial garbage").unwrap();
    write_journal_manual(
        &z,
        "Prepared",
        Some(&temp),
        Some(&z),
        Some(&z),
        &sha,
        &"0".repeat(64),
    );
    let s = process(std::slice::from_ref(&z), "RemovesRedundantFolder=0\n");
    assert_eq!(s.converted + s.already_normalized, 1, "{:?}", s.results);
    assert!(!temp.exists());
    assert_eq!(read_map(&z)["a.txt"], b"hello");

    // BackedUp with a valid temp: recovery completes the transaction.
    let z2 = dir.path().join("backed.zip");
    write_zip(&z2, &[("a.txt", b"original".as_slice())]);
    let orig_sha = hash_file(&z2).unwrap();
    // Build the verified new archive bytes in a temp file.
    let newzip = dir.path().join("newbuild.zip");
    write_zip(&newzip, &[("a.txt", b"normalized".as_slice())]);
    let temp2 = dir.path().join(".unify_zip-ready.tmp");
    fs::copy(&newzip, &temp2).unwrap();
    let out_sha = hash_file(&temp2).unwrap();
    let backup = dir.path().join(".backed.zip.unify_zip-backup-x.bak");
    fs::rename(&z2, &backup).unwrap();
    write_journal_manual(
        &z2,
        "BackedUp",
        Some(&temp2),
        Some(&z2),
        Some(&backup),
        &orig_sha,
        &out_sha,
    );
    let s = process(std::slice::from_ref(&z2), "RemovesRedundantFolder=0\n");
    assert_eq!(s.converted, 1, "{:?}", s.results);
    assert_eq!(read_map(&z2)["a.txt"], b"normalized");
    assert!(!backup.exists());
    assert!(!temp2.exists());

    // Ambiguous journal (unknown state): failure, everything preserved.
    let z3 = dir.path().join("amb.zip");
    write_zip(&z3, &[("a.txt", b"x".as_slice())]);
    let sha3 = hash_file(&z3).unwrap();
    write_journal_manual(
        &z3,
        "Bogus",
        None,
        Some(&z3),
        Some(&z3),
        &sha3,
        &"0".repeat(64),
    );
    let s = process(std::slice::from_ref(&z3), "RemovesRedundantFolder=0\n");
    assert_eq!(s.failed, 1, "{:?}", s.results);
    assert_eq!(hash_file(&z3).unwrap(), sha3);
}

#[cfg(unix)]
#[test]
fn t22_kill_mid_conversion_then_rerun_recovers() {
    use std::process::{Command as StdCommand, Stdio};
    use std::time::{Duration, Instant};
    let dir = TempDir::new().unwrap();
    // ~24 MiB of incompressible data makes the debug build spend seconds
    // writing the candidate, giving a reliable kill window.
    let mut state = 0x9E37_79B9u32;
    let mut big = Vec::with_capacity(24 * 1024 * 1024);
    for _ in 0..(24 * 1024 * 1024) {
        state ^= state << 13;
        state ^= state >> 17;
        state ^= state << 5;
        big.push((state >> 24) as u8);
    }
    let z = dir.path().join("kill.zip");
    write_zip(&z, &[("big.bin", big.as_slice())]);
    let cfg = dir.path().join("kill.ini");
    fs::write(
        &cfg,
        "UsesRecycleBin=0\nExitsImmediately=1\nRemovesRedundantFolder=0\nCompressLevel=9\nPreCheck=0\nShowsProgress=0\n",
    )
    .unwrap();
    let bin = env!("CARGO_BIN_EXE_unify_zip");
    let mut child = StdCommand::new(bin)
        .arg("--config")
        .arg(&cfg)
        .arg(&z)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    // Wait until the temp candidate exists, then SIGKILL the process
    // mid-write (no journal yet, lock held by the dying process).
    let deadline = Instant::now() + Duration::from_secs(60);
    loop {
        let has_temp = dir_listing(dir.path())
            .iter()
            .any(|n| n.starts_with(".unify_zip-") && n.ends_with(".tmp"));
        if has_temp {
            break;
        }
        assert!(Instant::now() < deadline, "temp candidate never appeared");
        std::thread::sleep(Duration::from_millis(10));
    }
    child.kill().unwrap();
    let _ = child.wait().unwrap();
    // Rerun: the flock is released by the OS, stale temp is cleaned under
    // the lock, and the conversion completes with exactly one valid ZIP.
    let out = StdCommand::new(bin)
        .arg("--config")
        .arg(&cfg)
        .arg(&z)
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "rerun failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let got = read_map(&z);
    assert_eq!(
        got["big.bin"], big,
        "converted content must match the original"
    );
    for name in dir_listing(dir.path()) {
        assert!(
            !name.ends_with(".unify_zip.journal"),
            "journal left: {name}"
        );
        // The persistent lock file may remain; journals and temps may not.
        assert!(!name.starts_with(".unify_zip-"), "temp left: {name}");
    }
}

#[cfg(unix)]
#[test]
fn t22_kill_loop_invariant_holds() {
    // Repeated spawn/kill/rerun cycles at varying delays: whatever phase
    // the kill lands in, exactly one valid archive with the original
    // content must survive and no journal/temp file may remain.
    use std::process::{Command as StdCommand, Stdio};
    use std::time::Duration;
    for attempt in 0..6u32 {
        let dir = TempDir::new().unwrap();
        let mut state = 0xABCD_1234u32 ^ attempt;
        let mut data = Vec::with_capacity(1024 * 1024);
        for _ in 0..(1024 * 1024) {
            state ^= state << 13;
            state ^= state >> 17;
            state ^= state << 5;
            data.push((state >> 24) as u8);
        }
        let z = dir.path().join("loop.zip");
        write_zip(&z, &[("d.bin", data.as_slice())]);
        let cfg = dir.path().join("c.ini");
        fs::write(
            &cfg,
            "UsesRecycleBin=0\nExitsImmediately=1\nRemovesRedundantFolder=0\nCompressLevel=9\nPreCheck=0\nShowsProgress=0\n",
        )
        .unwrap();
        let bin = env!("CARGO_BIN_EXE_unify_zip");
        let mut child = StdCommand::new(bin)
            .arg("--config")
            .arg(&cfg)
            .arg(&z)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        std::thread::sleep(Duration::from_millis(u64::from(attempt) * 15));
        let kill_result = child.kill();
        let status = child.wait().expect("child must be reapable after kill");
        assert!(
            kill_result.is_ok() || status.success(),
            "attempt {attempt}: kill failed and child did not exit cleanly"
        );
        let out = StdCommand::new(bin)
            .arg("--config")
            .arg(&cfg)
            .arg(&z)
            .stdin(Stdio::null())
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "attempt {attempt} rerun failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        assert_eq!(read_map(&z)["d.bin"], data, "attempt {attempt} content");
        for name in dir_listing(dir.path()) {
            assert!(
                !name.ends_with(".unify_zip.journal"),
                "attempt {attempt}: {name}"
            );
            assert!(
                !name.starts_with(".unify_zip-"),
                "attempt {attempt}: {name}"
            );
            assert!(
                !name.contains(".unify_zip-backup-"),
                "attempt {attempt}: {name}"
            );
        }
    }
}

#[test]
fn t01b_journal_tmp_like_zip_name_is_processed_by_scan() {
    let dir = TempDir::new().unwrap();
    let z = dir.path().join("book.unify_zip.journal.tmp-copy.zip");
    write_zip(&z, &[("a.txt", b"hi".as_slice())]);
    let s = process(&[dir.path().to_path_buf()], "RemovesRedundantFolder=0\n");
    assert_eq!(s.converted, 1, "{:?}", s.results);
}

#[cfg(unix)]
#[test]
fn t22b_second_process_cannot_discard_live_journal() {
    use std::process::Command as StdCommand;
    let dir = TempDir::new().unwrap();
    let z = dir.path().join("live.zip");
    write_zip(&z, &[("a.txt", b"hi".as_slice())]);
    let cfg = dir.path().join("c.ini");
    fs::write(
        &cfg,
        "UsesRecycleBin=0\nExitsImmediately=1\nRemovesRedundantFolder=0\n",
    )
    .unwrap();
    // Stage a live Prepared journal + temp owned by a hypothetical holder.
    let temp = dir.path().join(".unify_zip-live.tmp");
    fs::write(&temp, b"candidate").unwrap();
    let sha = hash_file(&z).unwrap();
    write_journal_manual(
        &z,
        "Prepared",
        Some(&temp),
        Some(&z),
        Some(&z),
        &sha,
        &"0".repeat(64),
    );
    let journal_file = dir.path().join("live.zip.unify_zip.journal");
    // Hold the archive lock as the first process would.
    let _guard = unify_zip::transaction::LockGuard::acquire(&z).unwrap();
    let out = StdCommand::new(env!("CARGO_BIN_EXE_unify_zip"))
        .arg("--config")
        .arg(&cfg)
        .arg(&z)
        .stdin(std::process::Stdio::null())
        .output()
        .unwrap();
    assert!(
        !out.status.success(),
        "second process must fail on the held lock"
    );
    assert!(journal_file.exists(), "live journal must survive");
    assert!(temp.exists(), "live temp must survive");
    drop(_guard);
    let out = StdCommand::new(env!("CARGO_BIN_EXE_unify_zip"))
        .arg("--config")
        .arg(&cfg)
        .arg(&z)
        .stdin(std::process::Stdio::null())
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "after release, rerun converts: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(!journal_file.exists());
    assert!(!temp.exists());
}

#[cfg(unix)]
#[test]
fn t03b_symlink_ancestor_rules() {
    use std::os::unix::fs::symlink;
    let dir = TempDir::new().unwrap();
    let real = dir.path().join("real");
    let sub = real.join("sub");
    fs::create_dir_all(&sub).unwrap();
    write_zip(&real.join("book.zip"), &[("a.txt", b"hi".as_slice())]);
    write_zip(&sub.join("book2.zip"), &[("a.txt", b"hi".as_slice())]);
    // Planted alias directly to the archive's directory: path suffix is
    // dropped by resolution -> rejected, file untouched.
    let alias = dir.path().join("alias");
    symlink(&real, &alias).unwrap();
    let sha = hash_file(&alias.join("book.zip")).unwrap();
    let s = process(std::slice::from_ref(&alias.join("book.zip")), "");
    assert_eq!(s.failed, 1, "{:?}", s.results);
    assert_eq!(hash_file(&real.join("book.zip")).unwrap(), sha);
    // Any other symlinked ancestor (even suffix-preserving) is rejected
    // on this platform; macOS /var firmlinks are the sole exemption.
    let linkdir = dir.path().join("linkdir");
    symlink(&real, &linkdir).unwrap();
    let s = process(
        std::slice::from_ref(&linkdir.join("sub/book2.zip")),
        "RemovesRedundantFolder=0\n",
    );
    assert_eq!(s.failed, 1, "{:?}", s.results);
}

// ---------- T23 ----------
#[test]
fn t23_dry_run_changes_nothing() {
    use assert_cmd::Command;
    let dir = TempDir::new().unwrap();
    let z = dir.path().join("a.zip");
    write_zip(
        &z,
        &[
            ("wrapper/a.txt", b"a".as_slice()),
            ("wrapper/b.tmp", b"b".as_slice()),
        ],
    );
    set_mtime_unix(&z, 1_200_000_000);
    let (sha, mt) = (hash_file(&z).unwrap(), mtime_unix(&z));
    let listing = dir_listing(dir.path());
    let cfg = dir.path().join("dry.ini");
    fs::write(
        &cfg,
        "UsesRecycleBin=0\nExitsImmediately=1\nRemovesRedundantFolder=1\nExcludeFile=.*\\.tmp\n",
    )
    .unwrap();
    let out = Command::cargo_bin("unify_zip")
        .unwrap()
        .arg("--config")
        .arg(&cfg)
        .arg("--dry-run")
        .arg(&z)
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let stdout = String::from_utf8_lossy(&out);
    assert!(stdout.contains("content not verified"), "{stdout}");
    assert!(stdout.contains("planned output"), "{stdout}");
    assert!(stdout.contains("exclude"), "{stdout}");
    assert!(stdout.contains("kept 1 file(s)"), "{stdout}");
    assert_eq!(hash_file(&z).unwrap(), sha);
    assert_eq!(mtime_unix(&z), mt);
    let mut after = dir_listing(dir.path());
    after.retain(|n| n != "dry.ini");
    assert_eq!(after, listing, "dry-run must not create files");

    // Collision-aware planned name in dry-run (mode 2, _1 also taken).
    fs::write(dir.path().join("wrapper.zip"), b"x").unwrap();
    fs::write(dir.path().join("wrapper_1.zip"), b"x").unwrap();
    let cfg2 = dir.path().join("dry2.ini");
    fs::write(
        &cfg2,
        "UsesRecycleBin=0\nExitsImmediately=1\nRemovesRedundantFolder=2\nExcludeFile=.*\\.tmp\n",
    )
    .unwrap();
    let out = Command::cargo_bin("unify_zip")
        .unwrap()
        .arg("--config")
        .arg(&cfg2)
        .arg("--dry-run")
        .arg(&z)
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let stdout = String::from_utf8_lossy(&out);
    assert!(stdout.contains("wrapper_2.zip"), "{stdout}");
    assert_eq!(hash_file(&z).unwrap(), sha);

    // Protected in dry-run (library level) with the not-verified note is on
    // stdout via CLI above; library status must be Protected.
    let s = process_dry(
        std::slice::from_ref(&z),
        "WarningLevel=2\nRemarkableFile=.*\\.txt\n",
    );
    assert_eq!(s.protected, 1, "{:?}", s.results);
    assert_eq!(hash_file(&z).unwrap(), sha);

    // Corrupt metadata in dry-run: failure reported, nothing changed.
    let bad = dir.path().join("bad.zip");
    fs::write(&bad, b"junk").unwrap();
    let bad_sha = hash_file(&bad).unwrap();
    let s = process_dry(std::slice::from_ref(&bad), "");
    assert_eq!(s.failed, 1);
    assert_eq!(hash_file(&bad).unwrap(), bad_sha);
}

// ---------- T24 ----------
#[test]
fn t24_invalid_config_aborts_cli() {
    use assert_cmd::Command;
    use predicates::prelude::*;
    let dir = TempDir::new().unwrap();
    let z = dir.path().join("a.zip");
    write_zip(&z, &[("a.txt", b"x".as_slice())]);
    let sha = hash_file(&z).unwrap();

    for (label, ini) in [
        ("badregex", "AppendFile=[\n"),
        ("range", "CompressLevel=42\n"),
        ("unknown", "NoSuchKey=1\n"),
        ("duplicate", "CompressLevel=1\nCompressLevel=2\n"),
        ("notime", "FileTimeMode=1\n"),
        ("badbool", "SearchSubfolders=maybe\n"),
    ] {
        let cfg = dir.path().join(format!("{label}.ini"));
        fs::write(&cfg, ini).unwrap();
        Command::cargo_bin("unify_zip")
            .unwrap()
            .arg("--config")
            .arg(&cfg)
            .arg(&z)
            .assert()
            .code(1);
        assert_eq!(
            hash_file(&z).unwrap(),
            sha,
            "{label} must not touch archives"
        );
    }

    // Explicit missing config file.
    Command::cargo_bin("unify_zip")
        .unwrap()
        .arg("--config")
        .arg(dir.path().join("missing.ini"))
        .arg(&z)
        .assert()
        .code(1)
        .stderr(predicate::str::contains("configuration"));
    assert_eq!(hash_file(&z).unwrap(), sha);
}

// ---------- T25 ----------
#[test]
fn t25_mixed_results_exit_codes_and_progress() {
    use assert_cmd::Command;
    use predicates::prelude::*;
    let dir = TempDir::new().unwrap();
    let good = dir.path().join("good.zip");
    write_zip(&good, &[("wrapper/a.txt", b"a".as_slice())]);
    let bad = dir.path().join("bad.zip");
    fs::write(&bad, b"junk").unwrap();

    // Library level: one failure does not stop the other archive.
    let s = process(
        &[bad.clone(), good.clone()],
        "RemovesRedundantFolder=1\nShowsProgress=1\n",
    );
    assert_eq!(s.converted, 1, "{:?}", s.results);
    assert_eq!(s.failed, 1);

    // CLI: exit code 1 with a failure present; progress lines on stdout.
    let cfg = dir.path().join("c.ini");
    fs::write(
        &cfg,
        "UsesRecycleBin=0\nExitsImmediately=1\nShowsProgress=1\nRemovesRedundantFolder=0\n",
    )
    .unwrap();
    let good2 = dir.path().join("good2.zip");
    write_zip(&good2, &[("wrapper/a.txt", b"a".as_slice())]);
    Command::cargo_bin("unify_zip")
        .unwrap()
        .arg("--config")
        .arg(&cfg)
        .arg(&good2)
        .arg(&bad)
        .assert()
        .code(1)
        .stdout(predicate::str::contains("[1 / 2]"))
        .stdout(predicate::str::contains("entry 1/"))
        .stdout(predicate::str::contains("Summary:"));

    // ShowsProgress=0: no per-archive progress lines, summary remains.
    fs::write(
        &cfg,
        "UsesRecycleBin=0\nExitsImmediately=1\nShowsProgress=0\nRemovesRedundantFolder=0\n",
    )
    .unwrap();
    let good3 = dir.path().join("good3.zip");
    write_zip(&good3, &[("a.txt", b"z".as_slice())]);
    let out = Command::cargo_bin("unify_zip")
        .unwrap()
        .arg("--config")
        .arg(&cfg)
        .arg(&good3)
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let stdout = String::from_utf8_lossy(&out);
    assert!(
        !stdout.contains("[1 / 1]"),
        "no progress lines expected: {stdout}"
    );
    assert!(stdout.contains("Summary:"), "summary must remain: {stdout}");

    // ExitsImmediately=0 in a non-TTY must not wait (assert_cmd would hang
    // until timeout otherwise; stdin is empty here).
    fs::write(
        &cfg,
        "UsesRecycleBin=0\nExitsImmediately=0\nShowsProgress=0\nRemovesRedundantFolder=0\n",
    )
    .unwrap();
    let good4 = dir.path().join("good4.zip");
    write_zip(&good4, &[("a.txt", b"z".as_slice())]);
    Command::cargo_bin("unify_zip")
        .unwrap()
        .arg("--config")
        .arg(&cfg)
        .arg(&good4)
        .assert()
        .success();

    // --help / --version exit 0 and never wait.
    Command::cargo_bin("unify_zip")
        .unwrap()
        .arg("--help")
        .assert()
        .success()
        .stdout(predicate::str::contains("Usage"));
    Command::cargo_bin("unify_zip")
        .unwrap()
        .arg("--version")
        .assert()
        .success()
        .stdout(predicate::str::contains(env!("CARGO_PKG_VERSION")));

    // Argument syntax error exits with clap's code 2.
    Command::cargo_bin("unify_zip")
        .unwrap()
        .arg("--definitely-not-a-flag")
        .assert()
        .code(2);
}

#[test]
fn t25b_bare_filename_relative_path_converts_in_place() {
    use std::process::Command as StdCommand;
    let dir = TempDir::new().unwrap();
    write_zip(
        &dir.path().join("archive.zip"),
        &[("x.txt", b"hi".as_slice())],
    );
    let cfg = dir.path().join("c.ini");
    fs::write(
        &cfg,
        "UsesRecycleBin=0\nExitsImmediately=1\nRemovesRedundantFolder=0\n",
    )
    .unwrap();
    let out = StdCommand::new(env!("CARGO_BIN_EXE_unify_zip"))
        .arg("--config")
        .arg(&cfg)
        .arg("archive.zip")
        .current_dir(dir.path())
        .stdin(std::process::Stdio::null())
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(dir.path().join("archive.zip").exists());
    assert!(!dir.path().join("archive_1.zip").exists());
    assert_eq!(read_map(&dir.path().join("archive.zip"))["x.txt"], b"hi");
}

// ---------- T26 (local determinism fixture; CI checks five-way equality) ----------
/// Compute the SHA-256 of converting the common fixture. CI (see
/// .github/workflows/ci.yml) converts the same fixture bytes on all five
/// targets and compares the five hashes; this constant is the reference.
pub const COMMON_FIXTURE_SHA256: &str =
    "f507c6f08829972b92fe1767341db945ca2408773fae858932d469a1d561ce42";

#[test]
fn t26_common_fixture_hash_is_stable() {
    let dir = TempDir::new().unwrap();
    let z = dir.path().join("fixture.zip");
    // Metadata pinned to match the CI fixture (python-generated) exactly.
    write_zip_full(
        &z,
        &[
            ("dir/", b"".as_slice(), (0o40755 << 16) | 0x10),
            ("dir/a.txt", b"alpha".as_slice(), 0o100644 << 16),
            ("b.bin", b"beta beta beta".as_slice(), 0o100644 << 16),
        ],
    );
    let s = process(
        std::slice::from_ref(&z),
        "RemovesRedundantFolder=0\nCompressLevel=0\nFolderTimeMode=2\n",
    );
    assert_eq!(s.converted, 1, "{:?}", s.results);
    let sha = hash_file(&z).unwrap();
    assert_eq!(sha, COMMON_FIXTURE_SHA256);
    // The fixture must be readable and content-identical.
    let got = read_map(&z);
    assert_eq!(got["dir/a.txt"], b"alpha");
    assert_eq!(got["b.bin"], b"beta beta beta");
    assert!(got.contains_key("dir/"));
    let _ = ArchiveStatus::Converted; // keep import used across cfgs
}
