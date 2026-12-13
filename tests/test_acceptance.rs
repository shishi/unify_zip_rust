//! Acceptance tests T01-T14 (see unify_zip_refactor_spec.md section 9).
//! T15-T26 live in tests/test_acceptance2.rs.

use std::collections::BTreeMap;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::SystemTime;
use tempfile::TempDir;
use unify_zip::config::Config;
use unify_zip::processor::ArchiveProcessor;
use unify_zip::zip_io::{hash_file, read_entries, DosDateTime};
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, DateTime, System, ZipWriter};

pub const T2024: DosDateTime = DosDateTime {
    year: 2024,
    month: 1,
    day: 2,
    hour: 3,
    minute: 4,
    second: 6,
};

pub fn cfg_from(text: &str) -> Config {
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

pub fn process(dir: &Path, inputs: &[PathBuf], ini: &str) -> unify_zip::processor::BatchSummary {
    let processor = ArchiveProcessor::new(cfg_from(ini), false);
    let _ = dir;
    processor.process_inputs(inputs)
}

pub fn processor(ini: &str) -> ArchiveProcessor {
    ArchiveProcessor::new(cfg_from(ini), false)
}

pub fn zip_dt(t: DosDateTime) -> DateTime {
    t.to_zip()
}

#[derive(Clone)]
pub struct ZipItem {
    pub name: String,
    pub data: Vec<u8>,
    pub time: DosDateTime,
    pub method: CompressionMethod,
    pub unix_permissions: Option<u32>,
    pub external: Option<u32>,
    pub system: Option<System>,
}

impl ZipItem {
    pub fn new(name: &str, data: &[u8]) -> Self {
        Self {
            name: name.to_string(),
            data: data.to_vec(),
            time: T2024,
            method: CompressionMethod::Stored,
            unix_permissions: None,
            external: None,
            system: None,
        }
    }
    pub fn at(mut self, time: DosDateTime) -> Self {
        self.time = time;
        self
    }
    pub fn deflated(mut self) -> Self {
        self.method = CompressionMethod::Deflated;
        self
    }
}

pub fn write_zip(path: &Path, items: &[ZipItem]) -> Vec<u8> {
    let file = fs::File::create(path).unwrap();
    let mut w = ZipWriter::new(file);
    for item in items {
        let mut opts = SimpleFileOptions::default()
            .compression_method(item.method)
            .last_modified_time(zip_dt(item.time));
        if let Some(p) = item.unix_permissions {
            opts = opts.unix_permissions(p);
        }
        if let Some(e) = item.external {
            opts = opts.external_attributes(e);
        }
        if let Some(s) = item.system {
            opts = opts.system(s);
        }
        if item.name.ends_with('/') {
            w.add_directory(item.name.clone(), opts).unwrap();
        } else {
            w.start_file(item.name.clone(), opts).unwrap();
            w.write_all(&item.data).unwrap();
        }
    }
    w.finish().unwrap();
    fs::read(path).unwrap()
}

pub fn zip_bytes(items: &[ZipItem]) -> Vec<u8> {
    let dir = TempDir::new().unwrap();
    write_zip(&dir.path().join("t.zip"), items)
}

pub fn read_map(path: &Path) -> BTreeMap<String, Vec<u8>> {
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

pub fn names(path: &Path) -> Vec<String> {
    read_entries(path)
        .unwrap()
        .iter()
        .map(|e| e.name.clone())
        .collect()
}

pub fn dos_entry(path: &Path, name: &str) -> DosDateTime {
    read_entries(path)
        .unwrap()
        .into_iter()
        .find(|e| e.name == name)
        .unwrap()
        .dos_time
        .unwrap()
}

pub fn set_mtime_unix(path: &Path, secs: i64) {
    filetime::set_file_mtime(path, filetime::FileTime::from_unix_time(secs, 0)).unwrap();
}

pub fn mtime_unix(path: &Path) -> i64 {
    let m = fs::metadata(path).unwrap().modified().unwrap();
    m.duration_since(SystemTime::UNIX_EPOCH).unwrap().as_secs() as i64
}

// ---------- T01 ----------
#[test]
fn t01_zip_only_discovery_and_dedup() {
    let dir = TempDir::new().unwrap();
    let a = dir.path().join("a.zip");
    write_zip(&a, &[ZipItem::new("x.txt", b"a")]);
    let b = dir.path().join("B.ZIP");
    write_zip(&b, &[ZipItem::new("x.txt", b"b")]);
    fs::write(dir.path().join("c.rar"), b"not a zip").unwrap();
    fs::write(dir.path().join("d.7z"), b"not a zip").unwrap();
    let sub = dir.path().join("sub");
    fs::create_dir(&sub).unwrap();
    let e = sub.join("e.zip");
    write_zip(&e, &[ZipItem::new("x.txt", b"e")]);
    let rar_sha = hash_file(&dir.path().join("c.rar")).unwrap();

    let summary = process(
        dir.path(),
        &[
            dir.path().to_path_buf(),
            a.clone(),
            a.clone(),
            sub.join("e.zip"),
        ],
        "RemovesRedundantFolder=0\n",
    );
    // a.zip, B.ZIP, e.zip exactly once each; rar/7z in scans ignored.
    assert_eq!(
        summary.converted,
        3,
        "{summary:?}",
        summary = summary.results
    );
    assert_eq!(summary.failed, 0);
    assert_eq!(hash_file(&dir.path().join("c.rar")).unwrap(), rar_sha);
    assert_eq!(fs::read(dir.path().join("d.7z")).unwrap(), b"not a zip");

    // TAR/LZH files are likewise ignored by scanning and never opened.
    fs::write(dir.path().join("f.tar.gz"), b"junk").unwrap();
    fs::write(dir.path().join("g.lzh"), b"junk").unwrap();
    let s1b = process(
        dir.path(),
        &[dir.path().to_path_buf()],
        "RemovesRedundantFolder=0\n",
    );
    assert_eq!(s1b.failed, 0, "{:?}", s1b.results);
    assert_eq!(fs::read(dir.path().join("f.tar.gz")).unwrap(), b"junk");
    assert_eq!(fs::read(dir.path().join("g.lzh")).unwrap(), b"junk");
    let tar = dir.path().join("f.tar.gz");
    let s1c = process(dir.path(), &[tar], "");
    assert_eq!(s1c.failed, 1);

    // Explicit non-ZIP and missing inputs are failures.
    let s2 = process(
        dir.path(),
        &[dir.path().join("c.rar"), dir.path().join("missing.zip")],
        "",
    );
    assert_eq!(s2.failed, 2);
    assert_eq!(s2.converted, 0);
    assert_eq!(hash_file(&dir.path().join("c.rar")).unwrap(), rar_sha);
}

#[cfg(unix)]
#[test]
fn recursive_scan_finds_zip_beyond_open_file_limit() {
    let dir = TempDir::new().unwrap();
    let deep = dir.path().join("d/".repeat(80));
    fs::create_dir_all(&deep).unwrap();
    write_zip(
        &deep.join("deep.zip"),
        &[ZipItem::new("image.jpg", b"data")],
    );

    assert_cmd::Command::new("sh")
        .args(["-c", r#"ulimit -Sn 64 && exec "$@""#, "scan"])
        .arg(env!("CARGO_BIN_EXE_unify_zip"))
        .arg("-n")
        .arg(dir.path())
        .assert()
        .success()
        .stdout(predicates::str::contains("deep.zip"));
}

// ---------- T02 ----------
#[test]
fn t02_distribution_ini_matches_defaults() {
    let repo_ini = Path::new(env!("CARGO_MANIFEST_DIR")).join("unify_zip.ini");
    let text = fs::read_to_string(&repo_ini).unwrap();
    assert_eq!(text, unify_zip::config::EMBEDDED_INI);
    let parsed = Config::parse_str(&text, "repo").unwrap();
    let d = Config::default();
    assert_eq!(parsed.search_subfolders, d.search_subfolders);
    assert_eq!(parsed.deletes_empty_folder, d.deletes_empty_folder);
    assert_eq!(parsed.uses_recycle_bin, d.uses_recycle_bin);
    assert_eq!(parsed.removes_redundant_folder, d.removes_redundant_folder);
    assert_eq!(parsed.compress_level, d.compress_level);
    assert_eq!(parsed.file_time_mode, d.file_time_mode);
    assert_eq!(parsed.folder_time_mode, d.folder_time_mode);
    assert_eq!(parsed.file_attribute, d.file_attribute);
    assert_eq!(parsed.folder_attribute, d.folder_attribute);
    assert_eq!(parsed.warning_level, d.warning_level);
    assert_eq!(parsed.exits_immediately, d.exits_immediately);
    assert_eq!(parsed.pre_check, d.pre_check);
    assert_eq!(parsed.shows_progress, d.shows_progress);

    // The shipped file has exactly the 18 effective keys.
    let keys: Vec<&str> = text
        .lines()
        .filter_map(|l| {
            let l = l.trim();
            if l.starts_with(';') || l.starts_with('#') || l.starts_with('[') || l.is_empty() {
                None
            } else {
                l.split('=').next().map(str::trim)
            }
        })
        .collect();
    assert_eq!(keys.len(), 18, "keys: {keys:?}");
    assert!(Config::load(&repo_ini).is_ok());
}

#[test]
fn t02b_no_config_uses_builtin_defaults() {
    let p = Path::new("/nonexistent/unify_zip.ini");
    let c = Config::load_or_default(p).unwrap();
    assert!(c.pre_check && c.search_subfolders && !c.exits_immediately);
    assert_eq!(c.compress_level, 0);
}

// ---------- T03 ----------
#[test]
fn t03_deprecated_keys_ignored() {
    let c = Config::parse_str(
        "PriorityClass=3\nBatchDecompress=1\nRecyclesIndividualFiles=1\nIgnoresEncryptedFiles=1\n",
        "t",
    )
    .unwrap();
    assert_eq!(c.warnings.len(), 1);
    let lower = unify_zip::config::EMBEDDED_INI.to_ascii_lowercase();
    for k in [
        "priorityclass",
        "batchdecompress",
        "recyclesindividualfiles",
        "ignoresencryptedfiles",
    ] {
        assert!(!lower.contains(k), "embedded INI still contains {k}");
    }
    // IgnoresEncryptedFiles=1 must NOT cause encrypted files to be excluded:
    // protection happens in normalize via config, which has no such field.
    // (Behavioral proof is T15/T16 in acceptance2.)
}

// ---------- T04 ----------
#[test]
fn t04_regex_full_match_case_insensitive() {
    let c = cfg_from("ExcludeFile=.*\\.txt\n");
    assert!(c.should_exclude_file("readme.txt"));
    assert!(c.should_exclude_file("README.TXT"));
    assert!(!c.should_exclude_file("readme.txt.jpg"));
    assert!(!c.should_exclude_file("txt"));
}

// ---------- T05 ----------
#[test]
fn t05_append_exclude_precedence_and_alternation_anchor() {
    let dir = TempDir::new().unwrap();
    let z = dir.path().join("a.zip");
    write_zip(
        &z,
        &[
            ZipItem::new("a.jpg", b"1"),
            ZipItem::new("b.png", b"2"),
            ZipItem::new("c.gif", b"3"),
            ZipItem::new("thumb.jpg", b"4"),
            ZipItem::new("xthumbx.png", b"5"),
        ],
    );
    let s = process(
        dir.path(),
        std::slice::from_ref(&z),
        "RemovesRedundantFolder=0\nAppendFile=.*\\.(jpg|png)\nExcludeFile=.*thumb.*\n",
    );
    assert_eq!(s.converted, 1, "{:?}", s.results);
    let got = read_map(&z);
    assert_eq!(got.len(), 2);
    assert!(
        got.contains_key("a.jpg") && got.contains_key("b.png"),
        "{got:?}"
    );

    // Alternation anchoring, distinguishing case: bare `jpg|png` must match
    // only files named exactly jpg or png (whole-path anchoring).
    let z2 = dir.path().join("anchor.zip");
    write_zip(
        &z2,
        &[
            ZipItem::new("jpg", b"1"),
            ZipItem::new("a.jpg", b"2"),
            ZipItem::new("png", b"3"),
            ZipItem::new("xpng", b"4"),
        ],
    );
    let s = process(
        dir.path(),
        std::slice::from_ref(&z2),
        "RemovesRedundantFolder=0\nAppendFile=jpg|png\n",
    );
    assert_eq!(s.converted, 1, "{:?}", s.results);
    let got = read_map(&z2);
    assert!(
        got.contains_key("jpg") && got.contains_key("png"),
        "{got:?}"
    );
    assert!(
        !got.contains_key("a.jpg") && !got.contains_key("xpng"),
        "{got:?}"
    );
}

// ---------- T06 ----------
#[test]
fn t06_remarkable_protection_levels() {
    let dir = TempDir::new().unwrap();
    let make = |name: &str, files: &[&str]| {
        let p = dir.path().join(name);
        let items: Vec<ZipItem> = files.iter().map(|f| ZipItem::new(f, b"x")).collect();
        write_zip(&p, &items);
        p
    };
    let all = make("all.zip", &["a.exe", "b.exe"]);
    let mixed = make("mixed.zip", &["a.exe", "b.txt"]);
    let none = make("none.zip", &["a.txt"]);

    // Level 1: all match -> protected; partial -> converts.
    let (sha_all, mt_all) = (hash_file(&all).unwrap(), mtime_unix(&all));
    let s = process(
        dir.path(),
        &[all.clone(), mixed.clone()],
        "WarningLevel=1\nRemarkableFile=.*\\.exe\nRemovesRedundantFolder=0\n",
    );
    assert_eq!(s.protected, 1, "{:?}", s.results);
    assert_eq!(s.converted, 1);
    assert_eq!(hash_file(&all).unwrap(), sha_all);
    assert_eq!(mtime_unix(&all), mt_all);

    // Level 2: any match -> protected (mixed too).
    let (sha_mixed, mt_mixed) = (hash_file(&mixed).unwrap(), mtime_unix(&mixed));
    let s = process(
        dir.path(),
        &[mixed.clone(), none.clone()],
        "WarningLevel=2\nRemarkableFile=.*\\.exe\nRemovesRedundantFolder=0\n",
    );
    assert_eq!(s.protected, 1, "{:?}", s.results);
    assert_eq!(s.converted, 1);
    assert_eq!(hash_file(&mixed).unwrap(), sha_mixed);
    assert_eq!(mtime_unix(&mixed), mt_mixed);

    // Level 0 disables protection even with a pattern.
    let plain = make("plain.zip", &["a.txt"]);
    let s = process(
        dir.path(),
        std::slice::from_ref(&plain),
        "WarningLevel=0\nRemarkableFile=.*\nRemovesRedundantFolder=0\n",
    );
    assert_eq!(s.converted, 1, "{:?}", s.results);

    // Empty archive: protection requires at least one regular file.
    let empty = dir.path().join("empty.zip");
    write_zip(&empty, &[ZipItem::new("only/", b"")]);
    let s = process(
        dir.path(),
        std::slice::from_ref(&empty),
        "WarningLevel=2\nRemarkableFile=.*\n",
    );
    assert_eq!(s.empty_after_filter, 1, "{:?}", s.results);
    assert_eq!(s.protected, 0);

    // Post-conversion notification: original full paths do not match the
    // pattern, but the stripped output names do; conversion still happens.
    let p = dir.path().join("wrap.zip");
    write_zip(&p, &[ZipItem::new("wrapper/a.exe", b"x")]);
    let s = process(
        dir.path(),
        std::slice::from_ref(&p),
        "WarningLevel=2\nRemarkableFile=a\\.exe\nRemovesRedundantFolder=1\n",
    );
    assert_eq!(s.converted, 1, "{:?}", s.results);
    assert!(read_map(&p).contains_key("a.exe"));
}

// ---------- T07 ----------
#[test]
fn t07_redundant_modes_and_implicit_dirs() {
    let dir = TempDir::new().unwrap();
    let build = |name: &str| {
        let p = dir.path().join(name);
        write_zip(
            &p,
            &[
                ZipItem::new("wrapper/content/a.jpg", b"a"),
                ZipItem::new("wrapper/content/b.jpg", b"b"),
                ZipItem::new("wrapper/content/x/c.jpg", b"c"),
            ],
        );
        p
    };
    // Mode 0: hierarchy unchanged.
    let p0 = build("m0.zip");
    process(
        dir.path(),
        std::slice::from_ref(&p0),
        "RemovesRedundantFolder=0\n",
    );
    assert!(names(&p0).contains(&"wrapper/content/x/c.jpg".to_string()));

    // Mode 1: strip wrapper/content, keep stem, implicit x/ synthesized.
    let p1 = build("m1.zip");
    let s = process(
        dir.path(),
        std::slice::from_ref(&p1),
        "RemovesRedundantFolder=1\n",
    );
    assert_eq!(s.converted, 1);
    let got = names(&p1);
    assert!(got.contains(&"a.jpg".to_string()), "{got:?}");
    assert!(got.contains(&"b.jpg".to_string()), "{got:?}");
    assert!(got.contains(&"x/".to_string()), "{got:?}");
    assert!(got.contains(&"x/c.jpg".to_string()), "{got:?}");
    assert!(!got.iter().any(|n| n.starts_with("wrapper")), "{got:?}");

    // Mode 2: output renamed to wrapper.zip.
    let sub = dir.path().join("mode2");
    fs::create_dir(&sub).unwrap();
    let p2 = sub.join("orig.zip");
    write_zip(
        &p2,
        &[
            ZipItem::new("wrapper/content/a.jpg", b"a"),
            ZipItem::new("wrapper/content/b.jpg", b"b"),
        ],
    );
    let s = process(
        dir.path(),
        std::slice::from_ref(&p2),
        "RemovesRedundantFolder=2\n",
    );
    assert_eq!(s.converted, 1, "{:?}", s.results);
    assert!(!p2.exists());
    let renamed = sub.join("wrapper.zip");
    assert!(renamed.exists());
    assert!(read_map(&renamed).contains_key("a.jpg"));
}

// ---------- T08 ----------
#[test]
fn t08_empty_folders_setting_and_component_prefix() {
    let dir = TempDir::new().unwrap();
    let build = |name: &str| {
        let p = dir.path().join(name);
        write_zip(
            &p,
            &[
                ZipItem::new("a/empty/", b""),
                ZipItem::new("a/x/file.txt", b"f"),
                ZipItem::new("a/gone/", b""),
                ZipItem::new("a/gone/only.tmp", b"t"),
            ],
        );
        p
    };
    // DeletesEmptyFolder=1 (default): originally-empty and emptied dirs drop.
    let p1 = build("d1.zip");
    process(
        dir.path(),
        std::slice::from_ref(&p1),
        "RemovesRedundantFolder=0\nExcludeFile=.*\\.tmp\n",
    );
    let got = names(&p1);
    assert!(!got.contains(&"a/empty/".to_string()), "{got:?}");
    assert!(!got.contains(&"a/gone/".to_string()), "{got:?}");
    assert!(got.contains(&"a/x/file.txt".to_string()));

    // DeletesEmptyFolder=0: both are retained.
    let p0 = build("d0.zip");
    process(
        dir.path(),
        std::slice::from_ref(&p0),
        "RemovesRedundantFolder=0\nDeletesEmptyFolder=0\nExcludeFile=.*\\.tmp\n",
    );
    let got = names(&p0);
    assert!(got.contains(&"a/empty/".to_string()), "{got:?}");
    assert!(got.contains(&"a/gone/".to_string()), "{got:?}");

    // Component-wise prefix: a/ and ab/ share no component prefix.
    let p2 = dir.path().join("comp.zip");
    write_zip(
        &p2,
        &[
            ZipItem::new("a/f.txt", b"1"),
            ZipItem::new("ab/f.txt", b"2"),
        ],
    );
    process(
        dir.path(),
        std::slice::from_ref(&p2),
        "RemovesRedundantFolder=1\n",
    );
    let got = names(&p2);
    assert!(got.contains(&"a/f.txt".to_string()), "{got:?}");
    assert!(got.contains(&"ab/f.txt".to_string()), "{got:?}");
}

// ---------- T09 ----------
#[test]
fn t09_empty_after_filter_preserves_source() {
    let dir = TempDir::new().unwrap();
    let z = dir.path().join("all.zip");
    write_zip(
        &z,
        &[ZipItem::new("a.tmp", b"1"), ZipItem::new("b.tmp", b"2")],
    );
    set_mtime_unix(&z, 1_000_000_000);
    let (sha, mt) = (hash_file(&z).unwrap(), mtime_unix(&z));
    let before: Vec<PathBuf> = fs::read_dir(dir.path())
        .unwrap()
        .map(|e| e.unwrap().path())
        .collect();
    let s = process(
        dir.path(),
        std::slice::from_ref(&z),
        "ExcludeFile=.*\\.tmp\n",
    );
    assert_eq!(s.empty_after_filter, 1, "{:?}", s.results);
    assert_eq!(hash_file(&z).unwrap(), sha);
    assert_eq!(mtime_unix(&z), mt);
    let after: Vec<PathBuf> = fs::read_dir(dir.path())
        .unwrap()
        .map(|e| e.unwrap().path())
        .collect();
    assert_eq!(before.len(), after.len(), "no new ZIP may be generated");

    // A truly empty ZIP (zero entries) is likewise left untouched.
    {
        let ez = dir.path().join("empty.zip");
        let file = fs::File::create(&ez).unwrap();
        let w = zip::ZipWriter::new(file);
        w.finish().unwrap();
        set_mtime_unix(&ez, 1_050_000_000);
        let (esha, emt) = (hash_file(&ez).unwrap(), mtime_unix(&ez));
        let s = process(dir.path(), std::slice::from_ref(&ez), "");
        assert_eq!(s.empty_after_filter, 1, "{:?}", s.results);
        assert_eq!(hash_file(&ez).unwrap(), esha);
        assert_eq!(mtime_unix(&ez), emt);
    }

    // Directory-entries-only archive is also left untouched.
    let z2 = dir.path().join("dirs.zip");
    write_zip(&z2, &[ZipItem::new("only/", b"")]);
    let sha2 = hash_file(&z2).unwrap();
    let s = process(dir.path(), std::slice::from_ref(&z2), "");
    assert_eq!(s.empty_after_filter, 1);
    assert_eq!(hash_file(&z2).unwrap(), sha2);
}

// ---------- T10 ----------
#[test]
fn t10_file_and_folder_times() {
    let dir = TempDir::new().unwrap();
    let leap = DosDateTime {
        year: 2024,
        month: 2,
        day: 29,
        hour: 23,
        minute: 59,
        second: 58,
    };
    let earlier = DosDateTime {
        year: 2023,
        month: 5,
        day: 1,
        hour: 0,
        minute: 0,
        second: 0,
    };
    let excluded_newest = DosDateTime {
        year: 2025,
        month: 6,
        day: 1,
        hour: 0,
        minute: 0,
        second: 0,
    };

    // FileTimeMode=1 with odd second rounds down; FolderTimeMode=2 syncs to
    // newest kept descendant; excluded newest file is ignored everywhere.
    let z = dir.path().join("t.zip");
    write_zip(
        &z,
        &[
            ZipItem::new("d/old.txt", b"o").at(earlier),
            ZipItem::new("d/newer.tmp", b"x").at(excluded_newest),
            ZipItem::new("e/f.txt", b"f").at(leap),
        ],
    );
    let s = process(
        dir.path(),
        std::slice::from_ref(&z),
        "RemovesRedundantFolder=0\nFileTimeMode=1\nFileTime=2024/03/01 10:00:01\nFolderTimeMode=2\nExcludeFile=.*\\.tmp\n",
    );
    assert_eq!(s.converted, 1, "{:?}", s.results);
    let fixed = DosDateTime {
        year: 2024,
        month: 3,
        day: 1,
        hour: 10,
        minute: 0,
        second: 0,
    };
    assert_eq!(dos_entry(&z, "d/old.txt"), fixed);
    assert_eq!(dos_entry(&z, "e/f.txt"), fixed);
    assert_eq!(dos_entry(&z, "d/"), fixed); // mode2: newest descendant (= fixed)
    assert_eq!(dos_entry(&z, "e/"), fixed);
    // ZIP external mtime equals the newest normalized file time (UTC).
    assert!((mtime_unix(&z) - fixed.to_unix_seconds()).abs() <= 2);

    // FileTimeMode=0 / FolderTimeMode=0 preserve; FolderTimeMode=1 fixes.
    let z2 = dir.path().join("t2.zip");
    write_zip(
        &z2,
        &[
            ZipItem::new("d/", b"").at(earlier),
            ZipItem::new("d/a.txt", b"a").at(leap),
        ],
    );
    process(
        dir.path(),
        std::slice::from_ref(&z2),
        "RemovesRedundantFolder=0\nFileTimeMode=0\nFolderTimeMode=0\n",
    );
    assert_eq!(dos_entry(&z2, "d/a.txt"), leap);
    assert_eq!(dos_entry(&z2, "d/"), earlier);
    assert!((mtime_unix(&z2) - leap.to_unix_seconds()).abs() <= 2);

    let z3 = dir.path().join("t3.zip");
    write_zip(
        &z3,
        &[
            ZipItem::new("d/", b"").at(earlier),
            ZipItem::new("d/a.txt", b"a").at(earlier),
        ],
    );
    process(
        dir.path(),
        std::slice::from_ref(&z3),
        "RemovesRedundantFolder=0\nFolderTimeMode=1\nFolderTime=2022/12/31 23:59:59\n",
    );
    assert_eq!(
        dos_entry(&z3, "d/"),
        DosDateTime {
            year: 2022,
            month: 12,
            day: 31,
            hour: 23,
            minute: 59,
            second: 58
        }
    );

    // Implicit folders with no files below take the newest explicit empty
    // descendant time (FolderTimeMode=0 rule), else the DOS epoch minimum.
    let z4 = dir.path().join("t4.zip");
    write_zip(
        &z4,
        &[
            ZipItem::new("imp/empty/", b"").at(leap),
            ZipItem::new("root.txt", b"r").at(earlier),
        ],
    );
    process(
        dir.path(),
        std::slice::from_ref(&z4),
        "RemovesRedundantFolder=0\nDeletesEmptyFolder=0\nFolderTimeMode=0\n",
    );
    assert_eq!(dos_entry(&z4, "imp/"), leap);
    assert_eq!(dos_entry(&z4, "imp/empty/"), leap);
    // Timezone independence: the same conversion under different TZ
    // settings must produce identical DOS times (fixed UTC convention).
    for tz in ["Pacific/Kiritimati", "America/New_York", "UTC"] {
        std::env::set_var("TZ", tz);
        let zt = dir.path().join(format!("tz-{}.zip", tz.replace('/', "-")));
        write_zip(&zt, &[ZipItem::new("a.txt", b"a").at(leap)]);
        let s = process(
            dir.path(),
            std::slice::from_ref(&zt),
            "RemovesRedundantFolder=0\n",
        );
        assert_eq!(s.converted, 1, "tz {tz}");
        assert_eq!(dos_entry(&zt, "a.txt"), leap, "tz {tz}");
        assert!(
            (mtime_unix(&zt) - leap.to_unix_seconds()).abs() <= 2,
            "tz {tz}"
        );
    }
    std::env::remove_var("TZ");

    // DOS range boundaries for fixed times.
    for (text, ok) in [
        ("FileTimeMode=1\nFileTime=1980/01/01 00:00:01\n", true), // rounds to 00:00:00
        ("FileTimeMode=1\nFileTime=2107/12/31 23:59:59\n", true), // rounds to 23:59:58
        ("FileTimeMode=1\nFileTime=1979/12/31 23:59:58\n", false),
        ("FileTimeMode=1\nFileTime=2108/01/01 00:00:00\n", false),
        ("FileTimeMode=1\nFileTime=2023/02/29 00:00:00\n", false), // 2023 not leap
        ("FileTimeMode=1\nFileTime=2024/02/29 00:00:00\n", true),  // 2024 leap
    ] {
        assert_eq!(Config::parse_str(text, "t").is_ok(), ok, "{text:?}");
    }
    let rounded = Config::parse_str("FileTimeMode=1\nFileTime=1980/01/01 00:00:01\n", "t").unwrap();
    assert_eq!(rounded.file_time.unwrap().second, 0);
}

// ---------- T11 ----------
fn central_raw(path: &Path) -> Vec<(Vec<u8>, u16, u32, u16)> {
    // Independent central-directory scan: (name, made_by, external, flags)
    let data = fs::read(path).unwrap();
    let mut out = Vec::new();
    let mut i = 0;
    while i + 4 <= data.len() {
        if &data[i..i + 4] == b"PK\x01\x02" {
            let made_by = u16::from_le_bytes(data[i + 4..i + 6].try_into().unwrap());
            let flags = u16::from_le_bytes(data[i + 8..i + 10].try_into().unwrap());
            let nlen = u16::from_le_bytes(data[i + 28..i + 30].try_into().unwrap()) as usize;
            let elen = u16::from_le_bytes(data[i + 30..i + 32].try_into().unwrap()) as usize;
            let clen = u16::from_le_bytes(data[i + 32..i + 34].try_into().unwrap()) as usize;
            let external = u32::from_le_bytes(data[i + 38..i + 42].try_into().unwrap());
            let name = data[i + 46..i + 46 + nlen].to_vec();
            out.push((name, made_by, external, flags));
            i += 46 + nlen + elen + clen;
        } else {
            i += 1;
        }
    }
    out
}

#[test]
fn t11_attributes_preserved_and_specified() {
    let dir = TempDir::new().unwrap();
    // DOS-created entries with hidden+system+archive (0x26) and read-only (0x01).
    let z = dir.path().join("dos.zip");
    {
        let mut item = ZipItem::new("secret.txt", b"s");
        item.external = Some(0x26);
        item.system = Some(System::Dos);
        write_zip(&z, &[item]);
        let mut item2 = ZipItem::new("ro.txt", b"r");
        item2.external = Some(0x21);
        item2.system = Some(System::Dos);
        let mut item3 = ZipItem::new("x/", b"");
        item3.external = Some(0x16);
        item3.system = Some(System::Dos);
        write_zip(
            &z,
            &[item2, item3, {
                let mut i = ZipItem::new("secret.txt", b"s");
                i.external = Some(0x26);
                i.system = Some(System::Dos);
                i
            }],
        );
    }
    process(
        dir.path(),
        std::slice::from_ref(&z),
        "RemovesRedundantFolder=0\nDeletesEmptyFolder=0\n",
    );
    let raw = central_raw(&z);
    let find = |n: &str| {
        raw.iter()
            .find(|(name, _, _, _)| name == n.as_bytes())
            .unwrap_or_else(|| panic!("{n} in {raw:?}"))
    };
    assert_eq!(find("secret.txt").2 & 0xFF, 0x26);
    assert_eq!(find("ro.txt").2 & 0xFF, 0x21);
    let d = find("x/");
    assert_eq!(d.2 & 0xFF, 0x16, "directory bit preserved");
    assert_eq!(d.1 >> 8, System::Dos as u16);

    // Specified attributes override: FileAttribute=1 (read-only), FolderAttribute=16 legacy.
    let z2 = dir.path().join("spec.zip");
    write_zip(
        &z2,
        &[ZipItem::new("d/", b""), ZipItem::new("d/a.txt", b"a")],
    );
    process(
        dir.path(),
        std::slice::from_ref(&z2),
        "RemovesRedundantFolder=0\nFileAttribute=1\nFolderAttribute=16\n",
    );
    let raw = central_raw(&z2);
    let f = raw.iter().find(|(n, _, _, _)| n == b"d/a.txt").unwrap();
    assert_eq!(f.2 & 0xFF, 0x01);
    assert_eq!(
        f.1 >> 8,
        System::Dos as u16,
        "specified attrs unify creator OS to DOS"
    );
    let d = raw.iter().find(|(n, _, _, _)| n == b"d/").unwrap();
    assert_eq!(d.2 & 0xFF, 0x10, "legacy 16 re-derived as directory bit");

    // Specified combination 32|2|4 = 38 for files clears the directory bit.
    let z3 = dir.path().join("spec3.zip");
    write_zip(&z3, &[ZipItem::new("a.txt", b"a")]);
    process(
        dir.path(),
        std::slice::from_ref(&z3),
        "RemovesRedundantFolder=0\nFileAttribute=38\n",
    );
    let raw = central_raw(&z3);
    assert_eq!(raw[0].2 & 0xFF, 38);

    // UNIX mode preserved verbatim when FileAttribute=-1.
    let z4 = dir.path().join("unix.zip");
    {
        let mut item = ZipItem::new("tool.sh", b"#!/bin/sh\n");
        item.external = Some((0o100755 << 16) | 0x20);
        item.system = Some(System::Unix);
        write_zip(&z4, &[item]);
    }
    process(
        dir.path(),
        std::slice::from_ref(&z4),
        "RemovesRedundantFolder=0\n",
    );
    let raw = central_raw(&z4);
    assert_eq!(raw[0].2 >> 16, 0o100755, "unix mode must be preserved");
    assert_eq!(raw[0].2 & 0xFF, 0x20);
    assert_eq!(raw[0].1 >> 8, System::Unix as u16);

    // Every specified combination round-trips through the DOS bits.
    for value in [0, 1, 2, 4, 32, 33, 38] {
        let zp = dir.path().join(format!("combo{value}.zip"));
        write_zip(&zp, &[ZipItem::new("a.txt", b"a")]);
        let ini = format!("RemovesRedundantFolder=0\nFileAttribute={value}\n");
        let s = process(dir.path(), std::slice::from_ref(&zp), &ini);
        assert_eq!(s.converted, 1, "value {value}: {:?}", s.results);
        let raw = central_raw(&zp);
        assert_eq!(raw[0].2 & 0xFF, value as u32, "value {value}");
        assert_eq!(raw[0].1 >> 8, System::Dos as u16);
    }
}

// ---------- T12 ----------
#[test]
fn t12_compression_levels() {
    let dir = TempDir::new().unwrap();
    // Deterministic pseudo-random bytes (incompressible-ish) + pattern data.
    let mut state = 0x2545_F491u32;
    let mut rnd = vec![0u8; 300_000];
    for b in &mut rnd {
        state ^= state << 13;
        state ^= state >> 17;
        state ^= state << 5;
        *b = (state >> 24) as u8;
    }
    for (level, want) in [
        (-1i8, CompressionMethod::Deflated),
        (0, CompressionMethod::Stored),
        (1, CompressionMethod::Deflated),
        (6, CompressionMethod::Deflated),
        (9, CompressionMethod::Deflated),
    ] {
        let z = dir.path().join(format!("lvl{level}.zip"));
        // ~2 MiB pseudo-image payload (PNG-like header + random body).
        let mut img = vec![0u8; 2 * 1024 * 1024];
        img[..8].copy_from_slice(b"\x89PNG\r\n\x1a\n");
        for (i, b) in img.iter_mut().enumerate().skip(8) {
            *b = rnd[i % rnd.len()];
        }
        write_zip(
            &z,
            &[
                ZipItem::new("big.bin", &rnd).deflated(),
                ZipItem::new("photo.png", &img).deflated(),
                ZipItem::new("small.txt", b"x"),
            ],
        );
        let ini = format!("RemovesRedundantFolder=0\nCompressLevel={level}\n");
        let s = process(dir.path(), std::slice::from_ref(&z), &ini);
        assert_eq!(s.converted, 1, "level {level}: {:?}", s.results);
        let entries = read_entries(&z).unwrap();
        let big = entries.iter().find(|e| e.name == "big.bin").unwrap();
        assert_eq!(big.compression, want, "level {level}");
        let small = entries.iter().find(|e| e.name == "small.txt").unwrap();
        assert_eq!(small.compression, want, "level {level}");
        assert_eq!(read_map(&z)["big.bin"], rnd);
        assert_eq!(read_map(&z)["photo.png"], img);
        assert_eq!(read_map(&z)["small.txt"], b"x");
    }
}

// ---------- T13 ----------
#[test]
fn t13_determinism_order_and_implicit_vs_explicit() {
    let dir = TempDir::new().unwrap();
    let t2 = DosDateTime {
        year: 2024,
        month: 6,
        day: 1,
        hour: 12,
        minute: 0,
        second: 0,
    };
    let mut dir_item = ZipItem::new("wrapper/", b"");
    dir_item.external = Some((0o40755 << 16) | 0x10);
    dir_item.system = Some(System::Unix);
    dir_item.time = t2;

    let a = dir.path().join("a.zip");
    write_zip(
        &a,
        &[
            dir_item.clone(),
            ZipItem::new("wrapper/b.txt", b"b").at(t2),
            ZipItem::new("wrapper/a.txt", b"a").at(T2024),
        ],
    );
    let b = dir.path().join("b.zip");
    // Different order, no explicit directory entry.
    write_zip(
        &b,
        &[
            ZipItem::new("wrapper/a.txt", b"a").at(T2024),
            ZipItem::new("wrapper/b.txt", b"b").at(t2),
        ],
    );
    let ini = "RemovesRedundantFolder=1\nCompressLevel=0\nFolderTimeMode=2\n";
    let sa = process(dir.path(), std::slice::from_ref(&a), ini);
    let sb = process(dir.path(), std::slice::from_ref(&b), ini);
    assert_eq!((sa.converted, sb.converted), (1, 1));
    assert_eq!(
        hash_file(&a).unwrap(),
        hash_file(&b).unwrap(),
        "outputs must be byte-identical"
    );

    // Mode 0 with the directory retained: explicit DOS dir entry vs
    // implicit synthesized dir must produce identical bytes.
    let mut dos_dir = ZipItem::new("wrapper/", b"");
    dos_dir.external = Some(0x10);
    dos_dir.system = Some(System::Dos);
    dos_dir.time = t2;
    let c = dir.path().join("c.zip");
    write_zip(
        &c,
        &[dos_dir, ZipItem::new("wrapper/a.txt", b"a").at(T2024)],
    );
    let d = dir.path().join("d.zip");
    write_zip(&d, &[ZipItem::new("wrapper/a.txt", b"a").at(T2024)]);
    // Implicit folders take the newest descendant time in mode 2.
    let ini0 = "RemovesRedundantFolder=0\nCompressLevel=0\nFolderTimeMode=2\n";
    let sc = process(dir.path(), std::slice::from_ref(&c), ini0);
    let sd = process(dir.path(), std::slice::from_ref(&d), ini0);
    assert_eq!((sc.converted, sd.converted), (1, 1));
    assert_eq!(
        hash_file(&c).unwrap(),
        hash_file(&d).unwrap(),
        "explicit vs implicit folder metadata must converge in mode 2"
    );

    // Processing the canonical output again is a no-op (AlreadyNormalized).
    let sha = hash_file(&a).unwrap();
    let s2 = process(dir.path(), std::slice::from_ref(&a), ini);
    assert_eq!(s2.already_normalized, 1, "{:?}", s2.results);
    assert_eq!(hash_file(&a).unwrap(), sha);
}

// ---------- T14 ----------
#[test]
fn t14_precheck_skip_mtime_and_reconvert() {
    let dir = TempDir::new().unwrap();
    let ini = "RemovesRedundantFolder=0\nCompressLevel=0\nUsesRecycleBin=0\nPreCheck=1\n";
    let ini_trash = "RemovesRedundantFolder=0\nCompressLevel=0\nUsesRecycleBin=1\nPreCheck=1\n";
    let z = dir.path().join("c.zip");
    // Deflated fixture vs Stored canonical form: first run must convert.
    write_zip(&z, &[ZipItem::new("a.txt", b"hello").deflated()]);
    let s = process(dir.path(), std::slice::from_ref(&z), ini);
    assert_eq!(s.converted, 1, "{:?}", s.results);
    let sha = hash_file(&z).unwrap();
    let newest = T2024.to_unix_seconds();

    // Second run: already normalized -> no replace, no trash.
    set_mtime_unix(&z, newest);
    let s = process(dir.path(), std::slice::from_ref(&z), ini_trash);
    assert_eq!(s.already_normalized, 1, "{:?}", s.results);
    assert!(z.exists());
    assert_eq!(hash_file(&z).unwrap(), sha);

    // mtime-only difference -> MetadataUpdated, content untouched.
    set_mtime_unix(&z, newest - 100_000);
    let s = process(dir.path(), std::slice::from_ref(&z), ini_trash);
    assert_eq!(s.metadata_updated, 1, "{:?}", s.results);
    assert_eq!(hash_file(&z).unwrap(), sha);
    assert!((mtime_unix(&z) - newest).abs() <= 2);

    // Different planned name (case differs) with identical bytes: the rename
    // must actually happen instead of being skipped.
    let upper = dir.path().join("UPPER.ZIP");
    write_zip(&upper, &[ZipItem::new("a.txt", b"hello")]);
    // Canonicalize a copy first so its bytes are the canonical form.
    let canon = dir.path().join("canon.zip");
    write_zip(&canon, &[ZipItem::new("a.txt", b"hello")]);
    process(dir.path(), std::slice::from_ref(&canon), ini);
    fs::copy(&canon, &upper).unwrap();
    let s = process(dir.path(), std::slice::from_ref(&upper), ini);
    assert_eq!(s.converted, 1, "{:?}", s.results);
    // Exactly one directory entry for the archive, spelled UPPER.zip
    // (valid on both case-sensitive and case-insensitive filesystems).
    let uppers: Vec<String> = fs::read_dir(dir.path())
        .unwrap()
        .filter_map(|e| e.ok())
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|n| n.eq_ignore_ascii_case("upper.zip"))
        .collect();
    assert_eq!(uppers, vec!["UPPER.zip".to_string()]);

    // CompressLevel differs from the canonical form -> must reconvert.
    let z2 = dir.path().join("lvl.zip");
    write_zip(&z2, &[ZipItem::new("a.txt", b"hello hello hello")]);
    process(dir.path(), std::slice::from_ref(&z2), ini); // canonical at Stored
    let s = process(
        dir.path(),
        std::slice::from_ref(&z2),
        "RemovesRedundantFolder=0\nCompressLevel=9\nUsesRecycleBin=0\nPreCheck=1\n",
    );
    assert_eq!(s.converted, 1, "{:?}", s.results);
    let e = read_entries(&z2).unwrap();
    assert_eq!(e[0].compression, CompressionMethod::Deflated);

    // PreCheck=0 reconverts even a canonical archive.
    let s = process(
        dir.path(),
        std::slice::from_ref(&z2),
        "RemovesRedundantFolder=0\nCompressLevel=9\nUsesRecycleBin=0\nPreCheck=0\n",
    );
    assert_eq!(s.converted, 1, "{:?}", s.results);
    assert_eq!(s.already_normalized, 0);
}
