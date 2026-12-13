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

fn names(items: &[&str]) -> Vec<SourceEntry> {
    items.iter().enumerate().map(|(i, n)| entry(i, n)).collect()
}

fn plan_output(items: &[&str], ini: &str) -> Vec<String> {
    let entries = names(items);
    let config = Config::parse_str(ini, "test").unwrap();
    match build_plan(&entries, &config, "test").unwrap() {
        PlanOutcome::Ready(plan) => plan.entries.iter().map(|e| e.output_name.clone()).collect(),
        _ => panic!("expected Ready plan"),
    }
}

#[test]
fn test_analyze_redundant_folders_simple_case() {
    let out = plan_output(
        &[
            "wrapper/",
            "wrapper/content/",
            "wrapper/content/file1.txt",
            "wrapper/content/file2.txt",
            "wrapper/content/subfolder/",
            "wrapper/content/subfolder/file3.txt",
        ],
        "RemovesRedundantFolder=1\n",
    );
    assert_eq!(
        out,
        vec![
            "file1.txt",
            "file2.txt",
            "subfolder/",
            "subfolder/file3.txt"
        ]
    );
}

#[test]
fn test_analyze_redundant_folders_deep_nesting() {
    let out = plan_output(
        &[
            "level1/",
            "level1/level2/",
            "level1/level2/level3/",
            "level1/level2/level3/level4/",
            "level1/level2/level3/level4/actual_content/",
            "level1/level2/level3/level4/actual_content/file1.txt",
            "level1/level2/level3/level4/actual_content/file2.pdf",
        ],
        "RemovesRedundantFolder=1\n",
    );
    assert_eq!(out, vec!["file1.txt", "file2.pdf"]);
}

#[test]
fn test_analyze_redundant_folders_no_redundancy() {
    let out = plan_output(
        &[
            "folder1/",
            "folder1/file1.txt",
            "folder2/",
            "folder2/file2.txt",
            "file_at_root.txt",
        ],
        "RemovesRedundantFolder=1\n",
    );
    assert!(out.contains(&"file_at_root.txt".to_string()));
    assert!(out.contains(&"folder1/file1.txt".to_string()));
    assert!(out.contains(&"folder2/file2.txt".to_string()));
}

#[test]
fn test_analyze_redundant_folders_multiple_branches() {
    let out = plan_output(
        &[
            "root/",
            "root/branch1/",
            "root/branch1/file1.txt",
            "root/branch2/",
            "root/branch2/file2.txt",
        ],
        "RemovesRedundantFolder=1\n",
    );
    // root wraps both branches, so root itself is redundant; branches stay.
    assert_eq!(
        out,
        vec![
            "branch1/",
            "branch1/file1.txt",
            "branch2/",
            "branch2/file2.txt"
        ]
    );
}

#[test]
fn test_analyze_redundant_folders_files_at_intermediate_level() {
    let out = plan_output(
        &[
            "wrapper/",
            "wrapper/intermediate_file.txt",
            "wrapper/content/",
            "wrapper/content/file1.txt",
            "wrapper/content/file2.txt",
        ],
        "RemovesRedundantFolder=1\n",
    );
    // The file at wrapper level stops the prefix at wrapper only.
    assert_eq!(
        out,
        vec![
            "content/",
            "content/file1.txt",
            "content/file2.txt",
            "intermediate_file.txt"
        ]
    );
}

#[test]
fn test_remove_redundant_prefix() {
    let out = plan_output(
        &[
            "redundant/",
            "redundant/actual/",
            "redundant/actual/content/",
            "redundant/actual/content/file1.txt",
            "redundant/actual/content/file2.pdf",
            "redundant/actual/content/subfolder/",
            "redundant/actual/content/subfolder/file3.doc",
        ],
        "RemovesRedundantFolder=1\n",
    );
    // The longest common parent prefix is redundant/actual/content, so
    // content/ itself is stripped (unlike the old fixed-prefix helper).
    assert_eq!(
        out,
        vec![
            "file1.txt",
            "file2.pdf",
            "subfolder/",
            "subfolder/file3.doc"
        ]
    );
}

#[test]
fn test_complex_redundant_structure() {
    let out = plan_output(
        &[
            "app-v1.2.3/",
            "app-v1.2.3/dist/",
            "app-v1.2.3/dist/src/",
            "app-v1.2.3/dist/src/main.js",
            "app-v1.2.3/dist/src/style.css",
            "app-v1.2.3/dist/src/assets/",
            "app-v1.2.3/dist/src/assets/logo.png",
            "app-v1.2.3/dist/src/assets/font.woff",
        ],
        "RemovesRedundantFolder=1\n",
    );
    assert_eq!(
        out,
        vec![
            "assets/",
            "assets/font.woff",
            "assets/logo.png",
            "main.js",
            "style.css"
        ]
    );
}

#[test]
fn test_edge_case_single_file_in_deep_structure() {
    let out = plan_output(
        &[
            "very/",
            "very/deep/",
            "very/deep/nested/",
            "very/deep/nested/structure/",
            "very/deep/nested/structure/single_file.txt",
        ],
        "RemovesRedundantFolder=1\n",
    );
    assert_eq!(out, vec!["single_file.txt"]);
}

#[test]
fn test_wrapper_with_files_and_subdirectories() {
    let out = plan_output(
        &[
            "project/",
            "project/README.md",
            "project/src/",
            "project/src/main.rs",
            "project/tests/",
            "project/tests/test1.rs",
            "project/docs/",
            "project/docs/guide.md",
        ],
        "RemovesRedundantFolder=1\n",
    );
    // project wraps everything, so it is redundant even though it holds a
    // file and several subdirectories.
    assert!(out.contains(&"README.md".to_string()), "{out:?}");
    assert!(out.contains(&"src/main.rs".to_string()), "{out:?}");
    assert!(!out.iter().any(|n| n.starts_with("project")), "{out:?}");
}

#[test]
fn test_empty_entries_list() {
    let entries: Vec<SourceEntry> = vec![];
    let config = Config::parse_str("", "test").unwrap();
    match build_plan(&entries, &config, "test").unwrap() {
        PlanOutcome::EmptyAfterFilter {
            original_file_count,
            ..
        } => {
            assert_eq!(original_file_count, 0);
        }
        _ => panic!("expected EmptyAfterFilter"),
    }
}

#[test]
fn test_only_files_no_directories() {
    let out = plan_output(
        &["file1.txt", "file2.pdf", "file3.jpg"],
        "RemovesRedundantFolder=1\n",
    );
    assert_eq!(out, vec!["file1.txt", "file2.pdf", "file3.jpg"]);
}

#[test]
fn test_mode2_top_folder_name_and_mode0_no_strip() {
    let entries = names(&["wrapper/a.txt", "wrapper/b.txt"]);
    let config = Config::parse_str("RemovesRedundantFolder=2\n", "test").unwrap();
    match build_plan(&entries, &config, "orig").unwrap() {
        PlanOutcome::Ready(plan) => {
            assert_eq!(plan.mode2_top.as_deref(), Some("wrapper"));
            assert_eq!(
                unify_zip::normalize::desired_output_name(&plan, "orig"),
                "wrapper.zip"
            );
        }
        _ => panic!("expected Ready"),
    }
    let out = plan_output(&["wrapper/a.txt"], "RemovesRedundantFolder=0\n");
    assert_eq!(out, vec!["wrapper/", "wrapper/a.txt"]);
}
