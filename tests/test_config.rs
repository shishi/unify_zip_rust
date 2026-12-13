use std::fs;
use std::path::Path;
use tempfile::tempdir;
use unify_zip::config::Config;

#[test]
fn test_config_parsing() {
    let temp_dir = tempdir().unwrap();
    let config_path = temp_dir.path().join("test_config.ini");

    // Spec changes under test: PriorityClass/BatchDecompress/
    // RecyclesIndividualFiles are deprecated and ignored; FileTimeMode=1
    // requires FileTime; FolderAttribute=16 remains accepted (directory bit
    // is re-derived from the entry kind).
    let test_config = r#"[DEFAULT]
PriorityClass=2
SearchSubfolders=0
DeletesEmptyFolder=1
UsesRecycleBin=1
RemovesRedundantFolder=2
ShowsProgress=0
CompressLevel=9
BatchDecompress=0
AppendFile=.*\.(txt|doc)
ExcludeFile=.*\.(tmp|bak)
FileTimeMode=1
FileTime=2024/01/02 03:04:05
FolderTimeMode=0
FileAttribute=32
FolderAttribute=16
RemarkableFile=.*\.exe
WarningLevel=2
RecyclesIndividualFiles=1
ExitsImmediately=1
PreCheck=0
"#;

    fs::write(&config_path, test_config).unwrap();
    let config = Config::load(&config_path).unwrap();

    assert!(
        !config.warnings.is_empty(),
        "deprecated keys must warn once"
    );
    assert!(!config.search_subfolders);
    assert!(config.deletes_empty_folder);
    assert!(config.uses_recycle_bin);
    assert_eq!(config.removes_redundant_folder, 2);
    assert!(!config.shows_progress);
    assert_eq!(config.compress_level, 9);
    assert_eq!(config.file_time_mode, 1);
    assert_eq!(config.folder_time_mode, 0);
    assert_eq!(config.file_attribute, 32);
    assert_eq!(config.folder_attribute, 16);
    assert_eq!(config.warning_level, 2);
    assert!(config.exits_immediately);
    assert!(!config.pre_check);

    assert!(config.append_file.is_some());
    assert!(config.exclude_file.is_some());
    assert!(config.remarkable_file.is_some());

    // Regexes are case-insensitive and anchored to the whole path (spec 4.2).
    assert!(config.should_exclude_file("test.tmp"));
    assert!(config.should_exclude_file("TEST.TMP"));
    assert!(config.should_exclude_file("backup.bak"));
    assert!(!config.should_exclude_file("document.txt"));
    assert!(!config.should_exclude_file("test.tmp.jpg"));

    assert!(config.should_include_file("document.txt"));
    assert!(config.should_include_file("file.doc"));
    assert!(!config.should_include_file("image.jpg"));

    assert!(config.is_remarkable_file("program.exe"));
    assert!(config.is_remarkable_file("PROGRAM.EXE"));
    assert!(!config.is_remarkable_file("document.txt"));
}

#[test]
fn test_default_config() {
    let config = Config::default();

    assert!(config.search_subfolders);
    assert!(config.deletes_empty_folder);
    assert!(config.uses_recycle_bin);
    assert_eq!(config.removes_redundant_folder, 1);
    assert!(!config.shows_progress);
    assert_eq!(config.compress_level, 0);
    assert_eq!(config.file_time_mode, 0);
    assert_eq!(config.folder_time_mode, 2);
    assert_eq!(config.file_attribute, 32);
    assert_eq!(config.folder_attribute, 0);
    assert_eq!(config.warning_level, 1);
    assert!(!config.exits_immediately);
    assert!(config.pre_check);
    assert!(config.append_file.is_none());
    for ext in [
        "exe", "scr", "com", "vbs", "folder", "jar", "db", "vix", "sue", "ion", "TXT", "ini",
        "url", "jbf", "lst", "pe4",
    ] {
        assert!(
            config.should_exclude_file(&format!("dir/file.{ext}")),
            "{ext}"
        );
    }
    assert!(!config.should_exclude_file("dir/file.txt.jpg"));
    for ext in ["ZIP", "lzh", "rar", "7z"] {
        assert!(
            config.is_remarkable_file(&format!("dir/file.{ext}")),
            "{ext}"
        );
    }
    assert!(!config.is_remarkable_file("dir/file.txt"));
}

#[test]
fn test_nonexistent_config_file() {
    let nonexistent_path = Path::new("/nonexistent/config.ini");
    // Explicit load of a missing file is an error (spec 3.1)...
    assert!(Config::load(nonexistent_path).is_err());
    // ...while the optional-default variant falls back to built-in defaults.
    let config = Config::load_or_default(nonexistent_path).unwrap();
    assert!(config.search_subfolders);
    assert_eq!(config.compress_level, 0);
}

#[test]
fn test_compression_level_conversion() {
    for (level, want) in [(-1, 6), (0, 0), (5, 5)] {
        let config = Config {
            compress_level: level,
            ..Config::default()
        };
        assert_eq!(config.get_zip_compression_level(), want);
    }
}
