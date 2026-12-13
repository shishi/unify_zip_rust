use unify_zip::config::Config;
use unify_zip::normalize::{build_plan, PlanOutcome};
use unify_zip::zip_io::{DosDateTime, EntryKind, SourceEntry};
use zip::{CompressionMethod, System};

fn entry(index: usize, name: &str) -> SourceEntry {
    let is_dir = name.ends_with('/');
    SourceEntry {
        index,
        name: name.to_string(),
        kind: if is_dir {
            EntryKind::Dir
        } else {
            EntryKind::File
        },
        dos_time: Some(DosDateTime {
            year: 2024,
            month: 1,
            day: 2,
            hour: 3,
            minute: 4,
            second: 6,
        }),
        external_attributes: if is_dir {
            (0o40755 << 16) | 0x10
        } else {
            0o100644 << 16
        },
        system: System::Unix,
        unix_mode: Some(if is_dir { 0o40755 } else { 0o100644 }),
        encrypted: false,
        compression: CompressionMethod::Deflated,
        crc32: 0,
        size: 100,
        compressed_size: 50,
    }
}

fn plan_full(entries: &[SourceEntry], ini: &str) -> unify_zip::normalize::ConversionPlan {
    let config = Config::parse_str(ini, "test").unwrap();
    match build_plan(entries, &config, "test").unwrap() {
        PlanOutcome::Ready(plan) => *plan,
        _ => panic!("expected Ready plan"),
    }
}

fn plan_names(entries: &[SourceEntry], ini: &str) -> Vec<String> {
    let plan = plan_full(entries, ini);
    plan.entries.iter().map(|e| e.output_name.clone()).collect()
}

fn names(items: &[&str]) -> Vec<SourceEntry> {
    items.iter().enumerate().map(|(i, n)| entry(i, n)).collect()
}

#[test]
fn test_exclude_file_patterns() {
    let entries = names(&[
        "document.txt",
        "backup.bak",
        "temp.tmp",
        "image.jpg",
        "script.sh",
        "readme.md",
        "folder1/",
        "folder1/file.txt",
        "folder1/temp.tmp",
    ]);
    // Anchored, case-insensitive full-path matching (spec T04/T05).
    let out = plan_names(
        &entries,
        "RemovesRedundantFolder=0\nExcludeFile=.*\\.(tmp|bak)\n",
    );
    for keep in [
        "document.txt",
        "image.jpg",
        "script.sh",
        "readme.md",
        "folder1/",
        "folder1/file.txt",
    ] {
        assert!(out.iter().any(|n| n == keep), "missing {keep}: {out:?}");
    }
    for drop in ["backup.bak", "temp.tmp", "folder1/temp.tmp"] {
        assert!(!out.iter().any(|n| n == drop), "kept {drop}: {out:?}");
    }
}

#[test]
fn test_include_file_patterns() {
    let entries = names(&[
        "document.txt",
        "presentation.ppt",
        "image.jpg",
        "video.mp4",
        "data.csv",
        "report.pdf",
        "folder1/",
        "folder1/notes.txt",
        "folder1/photo.png",
    ]);
    let out = plan_names(
        &entries,
        "RemovesRedundantFolder=0\nAppendFile=.*\\.(txt|pdf|ppt|csv)\n",
    );
    for keep in [
        "document.txt",
        "presentation.ppt",
        "data.csv",
        "report.pdf",
        "folder1/",
        "folder1/notes.txt",
    ] {
        assert!(out.iter().any(|n| n == keep), "missing {keep}: {out:?}");
    }
    for drop in ["image.jpg", "video.mp4", "folder1/photo.png"] {
        assert!(!out.iter().any(|n| n == drop), "kept {drop}: {out:?}");
    }
}

#[test]
fn test_combined_include_exclude_patterns_exclude_wins() {
    let entries = names(&[
        "important.txt",
        "temp.txt",
        "backup.txt",
        "document.pdf",
        "temp.pdf",
        "image.jpg",
    ]);
    let out = plan_names(
        &entries,
        "RemovesRedundantFolder=0\nAppendFile=.*\\.(txt|pdf)\nExcludeFile=.*temp.*\n",
    );
    assert_eq!(out, vec!["backup.txt", "document.pdf", "important.txt"]);
}

#[test]
fn test_remove_empty_directory_entries_respects_setting() {
    let entries = names(&[
        "folder1/",
        "folder1/file.txt",
        "empty_folder/",
        "folder2/",
        "folder2/subfolder/",
        "folder2/subfolder/document.pdf",
        "another_empty/",
    ]);
    // DeletesEmptyFolder defaults to 1: both empty folders are removed.
    let out = plan_names(&entries, "RemovesRedundantFolder=0\n");
    assert!(!out.iter().any(|n| n == "empty_folder/"), "{out:?}");
    assert!(!out.iter().any(|n| n == "another_empty/"), "{out:?}");
    for keep in [
        "folder1/",
        "folder1/file.txt",
        "folder2/",
        "folder2/subfolder/",
        "folder2/subfolder/document.pdf",
    ] {
        assert!(out.iter().any(|n| n == keep), "missing {keep}: {out:?}");
    }

    // DeletesEmptyFolder=0 keeps the original empty directories.
    let out = plan_names(&entries, "RemovesRedundantFolder=0\nDeletesEmptyFolder=0\n");
    assert!(out.iter().any(|n| n == "empty_folder/"), "{out:?}");
    assert!(out.iter().any(|n| n == "another_empty/"), "{out:?}");
}

#[test]
fn test_complex_file_structure_filtering() {
    let entries = names(&[
        "project/",
        "project/src/",
        "project/src/main.rs",
        "project/src/lib.rs",
        "project/target/",
        "project/target/debug/",
        "project/target/debug/deps/",
        "project/target/debug/build.tmp",
        "project/docs/",
        "project/docs/README.md",
        "project/tests/",
        "project/tests/test1.rs",
        "project/.git/",
        "project/.git/config",
        "project/Cargo.toml",
        "project/backup.bak",
    ]);
    let out = plan_names(
        &entries,
        "RemovesRedundantFolder=0\nAppendFile=.*\\.(rs|md|toml)\nExcludeFile=.*/(target/|\\.git/).*\n",
    );
    for keep in [
        "project/src/main.rs",
        "project/src/lib.rs",
        "project/docs/README.md",
        "project/tests/test1.rs",
        "project/Cargo.toml",
    ] {
        assert!(out.iter().any(|n| n == keep), "missing {keep}: {out:?}");
    }
    // The common project/ prefix is kept because prefixes differ below it;
    // note project/.git/config is excluded by AppendFile (not .rs/.md/.toml)
    // as well as ExcludeFile, and directories left empty are dropped.
    for drop in [
        "project/target/debug/build.tmp",
        "project/.git/config",
        "project/backup.bak",
        "project/target/",
        "project/.git/",
    ] {
        assert!(!out.iter().any(|n| n == drop), "kept {drop}: {out:?}");
    }
}

#[test]
fn test_filter_counts_are_reported() {
    let entries = names(&[
        "document.txt",
        "backup.bak",
        "temp.tmp",
        "image.jpg",
        "folder1/",
        "folder1/file.txt",
        "folder1/temp.tmp",
    ]);
    let plan = plan_full(
        &entries,
        "RemovesRedundantFolder=0\nExcludeFile=.*\\.(tmp|bak)\n",
    );
    assert_eq!(plan.kept_file_count, 3);
    assert_eq!(plan.excluded.len(), 3);
    assert_eq!(plan.original_file_count, 6);
}
