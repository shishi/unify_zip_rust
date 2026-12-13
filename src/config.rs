use anyhow::{anyhow, Context, Result};
use regex::{Regex, RegexBuilder};
use std::collections::HashSet;
use std::fs;
use std::path::Path;

use crate::zip_io::DosDateTime;

/// The distribution INI, embedded so the built-in defaults and the shipped
/// `unify_zip.ini` at the repository root can never diverge.
pub const EMBEDDED_INI: &str = include_str!("../unify_zip.ini");

/// Deprecated keys accepted for backward compatibility only. They are
/// ignored (with a single warning) and never reach `Config` fields.
const DEPRECATED_KEYS: [&str; 4] = [
    "priorityclass",
    "batchdecompress",
    "recyclesindividualfiles",
    "ignoresencryptedfiles",
];

const BOOL_KEYS: [&str; 6] = [
    "searchsubfolders",
    "deletesemptyfolder",
    "usesrecyclebin",
    "showsprogress",
    "exitsimmediately",
    "precheck",
];

/// Configuration with exactly the 18 effective keys from the spec.
#[derive(Debug, Clone)]
pub struct Config {
    pub search_subfolders: bool,
    pub deletes_empty_folder: bool,
    pub uses_recycle_bin: bool,
    pub removes_redundant_folder: u8,
    pub shows_progress: bool,
    pub compress_level: i8,
    pub append_file: Option<Regex>,
    pub exclude_file: Option<Regex>,
    pub file_time_mode: u8,
    pub folder_time_mode: u8,
    pub file_time: Option<DosDateTime>,
    pub folder_time: Option<DosDateTime>,
    pub file_attribute: i32,
    pub folder_attribute: i32,
    pub remarkable_file: Option<Regex>,
    pub warning_level: u8,
    pub exits_immediately: bool,
    pub pre_check: bool,
    /// Warnings produced while loading (deprecated keys, etc.). Not a setting.
    pub warnings: Vec<String>,
}

fn compile_user_regex(pattern: &str) -> std::result::Result<Regex, regex::Error> {
    // Anchor the whole pattern so the engine itself backtracks across
    // alternations (`a|ab` matches "ab"). If wrapping fails because a
    // trailing `(?x)` comment swallows the closing anchor, retry with a
    // newline before the anchor: in extended mode the newline ends the
    // comment and is ignored as whitespace.
    // The user pattern itself must be valid syntax first: wrapping can
    // accidentally balance otherwise-invalid patterns (`a)|(?:b`).
    RegexBuilder::new(pattern).case_insensitive(true).build()?;
    let wrapped = format!(r"\A(?:{pattern})\z");
    match RegexBuilder::new(&wrapped).case_insensitive(true).build() {
        Ok(re) => Ok(re),
        Err(first_err) => {
            let wrapped_nl = format!("\\A(?:{pattern}\n)\\z");
            RegexBuilder::new(&wrapped_nl)
                .case_insensitive(true)
                .build()
                .map_err(|_| first_err)
        }
    }
}

/// Whole-string match (the compiled pattern is anchored at both ends).
pub fn full_match(re: &Regex, text: &str) -> bool {
    re.is_match(text)
}

fn parse_bool(value: &str, ctx: &str) -> Result<bool> {
    match value.trim().to_ascii_lowercase().as_str() {
        "1" | "true" | "yes" | "on" => Ok(true),
        "0" | "false" | "no" | "off" => Ok(false),
        _ => Err(anyhow!(
            "{ctx}: invalid boolean value {value:?} (expected 0/1, true/false, yes/no, on/off)"
        )),
    }
}

fn parse_int<T: std::str::FromStr>(value: &str, ctx: &str) -> Result<T> {
    value
        .trim()
        .parse::<T>()
        .map_err(|_| anyhow!("{ctx}: invalid integer value {value:?}"))
}

fn validate_attribute(value: i32, ctx: &str) -> Result<i32> {
    // -1 preserves; otherwise only DOS bits 0x01|0x02|0x04|0x10|0x20 are allowed.
    // Bit 0x10 (directory) is accepted for legacy values and re-derived per kind.
    if value == -1 || (value >= 0 && value & !0x37 == 0) {
        Ok(value)
    } else {
        Err(anyhow!(
            "{ctx}: invalid attribute value {value} (expected -1 or a combination of 1, 2, 4, 16, 32)"
        ))
    }
}

impl Default for Config {
    fn default() -> Self {
        // Built-in defaults are defined by the embedded distribution INI.
        Self::parse_str(EMBEDDED_INI, "embedded unify_zip.ini")
            .expect("embedded distribution INI must always parse")
    }
}

impl Config {
    /// Load and strictly validate a configuration file. A missing or
    /// unreadable file is an error; callers that treat the default location
    /// as optional should check existence first (see `load_or_default`).
    pub fn load(config_path: &Path) -> Result<Self> {
        let contents = fs::read_to_string(config_path).with_context(|| {
            format!(
                "failed to read configuration file: {}",
                config_path.display()
            )
        })?;
        Self::parse_str(&contents, &config_path.display().to_string())
    }

    /// Load `path` if it exists, otherwise return the built-in defaults.
    /// Only a confirmed absence falls back: an existing-but-unreadable file
    /// (including a dangling symlink) is an error, never a silent default.
    pub fn load_or_default(config_path: &Path) -> Result<Self> {
        match std::fs::symlink_metadata(config_path) {
            Ok(_) => Self::load(config_path),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Self::default()),
            Err(e) => Err(anyhow!(
                "cannot inspect configuration file {}: {e}",
                config_path.display()
            )),
        }
    }

    /// Write the embedded distribution INI verbatim.
    pub fn create_default(config_path: &Path) -> Result<()> {
        fs::write(config_path, EMBEDDED_INI).with_context(|| {
            format!(
                "failed to create default configuration file: {}",
                config_path.display()
            )
        })?;
        Ok(())
    }

    pub fn parse_str(contents: &str, source_name: &str) -> Result<Self> {
        let mut cfg = Config {
            search_subfolders: true,
            deletes_empty_folder: true,
            uses_recycle_bin: true,
            removes_redundant_folder: 1,
            shows_progress: true,
            compress_level: -1,
            append_file: None,
            exclude_file: None,
            file_time_mode: 0,
            folder_time_mode: 2,
            file_time: None,
            folder_time: None,
            file_attribute: -1,
            folder_attribute: -1,
            remarkable_file: None,
            warning_level: 0,
            exits_immediately: false,
            pre_check: true,
            warnings: Vec::new(),
        };

        let text = contents.strip_prefix('\u{FEFF}').unwrap_or(contents);
        let mut seen: HashSet<String> = HashSet::new();
        let mut file_time_mode_line: Option<usize> = None;
        let mut folder_time_mode_line: Option<usize> = None;
        let mut deprecated_warned = false;

        for (idx, raw_line) in text.lines().enumerate() {
            let line_no = idx + 1;
            let line = raw_line.trim();
            if line.is_empty() || line.starts_with(';') || line.starts_with('#') {
                continue;
            }
            let at = |msg: &str| format!("{source_name}:{line_no}: {msg}");
            if line.starts_with('[') {
                if !line.ends_with(']') || line.len() < 3 {
                    return Err(anyhow!(at(&format!("malformed section header: {line:?}"))));
                }
                continue;
            }
            let Some(eq) = line.find('=') else {
                return Err(anyhow!(at(&format!(
                    "expected key=value, blank line, comment, or [section]: {line:?}"
                ))));
            };
            let key_raw = line[..eq].trim();
            let value = line[eq + 1..].trim().to_string();
            if key_raw.is_empty() {
                return Err(anyhow!(at("empty configuration key")));
            }
            let key = key_raw.to_ascii_lowercase();
            if !seen.insert(key.clone()) {
                return Err(anyhow!(at(&format!(
                    "duplicate configuration key: {key_raw:?}"
                ))));
            }
            if DEPRECATED_KEYS.contains(&key.as_str()) {
                if !deprecated_warned {
                    cfg.warnings.push(at(&format!(
                        "deprecated key {key_raw:?} is ignored (removed from UnifyZip)"
                    )));
                    deprecated_warned = true;
                }
                continue;
            }
            let ctx = at(&format!("key {key_raw:?}"));
            match key.as_str() {
                "searchsubfolders" => cfg.search_subfolders = parse_bool(&value, &ctx)?,
                "deletesemptyfolder" => cfg.deletes_empty_folder = parse_bool(&value, &ctx)?,
                "usesrecyclebin" => cfg.uses_recycle_bin = parse_bool(&value, &ctx)?,
                "showsprogress" => cfg.shows_progress = parse_bool(&value, &ctx)?,
                "exitsimmediately" => cfg.exits_immediately = parse_bool(&value, &ctx)?,
                "precheck" => cfg.pre_check = parse_bool(&value, &ctx)?,
                "removesredundantfolder" => {
                    let v: u8 = parse_int(&value, &ctx)?;
                    if v > 2 {
                        return Err(anyhow!(at(&format!(
                            "RemovesRedundantFolder must be 0, 1, or 2, got {v}"
                        ))));
                    }
                    cfg.removes_redundant_folder = v;
                }
                "compresslevel" => {
                    let v: i8 = parse_int(&value, &ctx)?;
                    if !(-1..=9).contains(&v) {
                        return Err(anyhow!(at(&format!(
                            "CompressLevel must be -1 or 0..9, got {v}"
                        ))));
                    }
                    cfg.compress_level = v;
                }
                "appendfile" => {
                    cfg.append_file = compile_pattern(&value, &ctx)?;
                }
                "excludefile" => {
                    cfg.exclude_file = compile_pattern(&value, &ctx)?;
                }
                "remarkablefile" => {
                    cfg.remarkable_file = compile_pattern(&value, &ctx)?;
                }
                "filetimemode" => {
                    file_time_mode_line = Some(line_no);
                    let v: u8 = parse_int(&value, &ctx)?;
                    if v > 1 {
                        return Err(anyhow!(at(&format!(
                            "FileTimeMode must be 0 or 1, got {v}"
                        ))));
                    }
                    cfg.file_time_mode = v;
                }
                "foldertimemode" => {
                    folder_time_mode_line = Some(line_no);
                    let v: u8 = parse_int(&value, &ctx)?;
                    if v > 2 {
                        return Err(anyhow!(at(&format!(
                            "FolderTimeMode must be 0, 1, or 2, got {v}"
                        ))));
                    }
                    cfg.folder_time_mode = v;
                }
                "filetime" => {
                    cfg.file_time = parse_optional_time(&value, &ctx)?;
                }
                "foldertime" => {
                    cfg.folder_time = parse_optional_time(&value, &ctx)?;
                }
                "fileattribute" => {
                    let v: i32 = parse_int(&value, &ctx)?;
                    cfg.file_attribute = validate_attribute(v, &ctx)?;
                }
                "folderattribute" => {
                    let v: i32 = parse_int(&value, &ctx)?;
                    cfg.folder_attribute = validate_attribute(v, &ctx)?;
                }
                "warninglevel" => {
                    let v: u8 = parse_int(&value, &ctx)?;
                    if v > 2 {
                        return Err(anyhow!(at(&format!(
                            "WarningLevel must be 0, 1, or 2, got {v}"
                        ))));
                    }
                    cfg.warning_level = v;
                }
                _ => {
                    return Err(anyhow!(at(&format!(
                        "unknown configuration key: {key_raw:?}"
                    ))));
                }
            }
        }

        if cfg.file_time_mode == 1 && cfg.file_time.is_none() {
            return Err(anyhow!(
                "{source_name}:{}: FileTimeMode=1 requires a non-empty FileTime",
                file_time_mode_line.unwrap_or(0)
            ));
        }
        if cfg.folder_time_mode == 1 && cfg.folder_time.is_none() {
            return Err(anyhow!(
                "{source_name}:{}: FolderTimeMode=1 requires a non-empty FolderTime",
                folder_time_mode_line.unwrap_or(0)
            ));
        }
        let _ = BOOL_KEYS;
        Ok(cfg)
    }

    pub fn should_exclude_file(&self, file_path: &str) -> bool {
        self.exclude_file
            .as_ref()
            .is_some_and(|re| full_match(re, file_path))
    }

    pub fn should_include_file(&self, file_path: &str) -> bool {
        match &self.append_file {
            None => true,
            Some(re) => full_match(re, file_path),
        }
    }

    pub fn is_remarkable_file(&self, file_path: &str) -> bool {
        self.remarkable_file
            .as_ref()
            .is_some_and(|re| full_match(re, file_path))
    }

    /// Remarkable-file protection is active only with a pattern and level > 0.
    pub fn remarkable_active(&self) -> bool {
        self.warning_level > 0 && self.remarkable_file.is_some()
    }

    pub fn get_zip_compression_level(&self) -> i32 {
        match self.compress_level {
            -1 => 6,
            0 => 0,
            1..=9 => i32::from(self.compress_level),
            _ => 6,
        }
    }
}

fn compile_pattern(value: &str, ctx: &str) -> Result<Option<Regex>> {
    if value.is_empty() {
        return Ok(None);
    }
    compile_user_regex(value)
        .map(Some)
        .map_err(|e| anyhow!("{ctx}: invalid regular expression {value:?}: {e}"))
}

fn parse_optional_time(value: &str, ctx: &str) -> Result<Option<DosDateTime>> {
    if value.is_empty() {
        return Ok(None);
    }
    DosDateTime::parse_str(value)
        .map(Some)
        .map_err(|e| anyhow!("{ctx}: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use tempfile::NamedTempFile;

    #[test]
    fn test_default_config_matches_distribution_ini() {
        let from_ini = Config::parse_str(EMBEDDED_INI, "embedded").unwrap();
        let d = Config::default();
        assert_eq!(d.search_subfolders, from_ini.search_subfolders);
        assert_eq!(d.deletes_empty_folder, from_ini.deletes_empty_folder);
        assert_eq!(d.uses_recycle_bin, from_ini.uses_recycle_bin);
        assert_eq!(
            d.removes_redundant_folder,
            from_ini.removes_redundant_folder
        );
        assert_eq!(d.shows_progress, from_ini.shows_progress);
        assert_eq!(d.compress_level, from_ini.compress_level);
        assert_eq!(d.file_time_mode, from_ini.file_time_mode);
        assert_eq!(d.folder_time_mode, from_ini.folder_time_mode);
        assert_eq!(d.file_attribute, from_ini.file_attribute);
        assert_eq!(d.folder_attribute, from_ini.folder_attribute);
        assert_eq!(d.warning_level, from_ini.warning_level);
        assert_eq!(d.exits_immediately, from_ini.exits_immediately);
        assert_eq!(d.pre_check, from_ini.pre_check);
        assert!(d.append_file.is_none() && from_ini.append_file.is_none());
        assert!(d.exclude_file.is_none() && from_ini.exclude_file.is_none());
        assert!(d.remarkable_file.is_none() && from_ini.remarkable_file.is_none());
        // The shipped file must be identical: embed check is by construction,
        // and create_default must reproduce it byte for byte.
        let tmp = NamedTempFile::new().unwrap();
        Config::create_default(tmp.path()).unwrap();
        assert_eq!(fs::read(tmp.path()).unwrap(), EMBEDDED_INI.as_bytes());
    }

    #[test]
    fn test_parse_bool_variants_and_errors() {
        for v in ["1", "true", "TRUE", "yes", "on", "On"] {
            assert!(parse_bool(v, "t").unwrap(), "{v}");
        }
        for v in ["0", "false", "FALSE", "no", "off", "Off"] {
            assert!(!parse_bool(v, "t").unwrap(), "{v}");
        }
        assert!(parse_bool("invalid", "t").is_err());
        assert!(parse_bool("2", "t").is_err());
        assert!(parse_bool("", "t").is_err());
    }

    #[test]
    fn test_load_config_from_file() {
        let mut temp_file = NamedTempFile::new().unwrap();
        writeln!(temp_file, "SearchSubfolders=0").unwrap();
        writeln!(temp_file, "CompressLevel=9").unwrap();
        writeln!(temp_file, "ExcludeFile=.*\\.tmp").unwrap();
        temp_file.flush().unwrap();

        let config = Config::load(temp_file.path()).unwrap();
        assert!(!config.search_subfolders);
        assert_eq!(config.compress_level, 9);
        assert!(config.should_exclude_file("test.tmp"));
        assert!(config.should_exclude_file("TEST.TMP"));
        assert!(!config.should_exclude_file("test.txt"));
        assert!(!config.should_exclude_file("test.tmp.jpg"));
    }

    #[test]
    fn test_should_exclude_file_case_and_full_match() {
        let cfg = Config::parse_str("ExcludeFile=.*\\.tmp\n", "t").unwrap();
        assert!(cfg.should_exclude_file("test.tmp"));
        assert!(cfg.should_exclude_file("path/to/file.TMP"));
        assert!(!cfg.should_exclude_file("test.txt"));
        assert!(!cfg.should_exclude_file("tmp.txt"));
        assert!(!cfg.should_exclude_file("test.tmp.bak"));
    }

    #[test]
    fn test_should_include_file_alternation_anchored() {
        let cfg = Config::parse_str("AppendFile=.*\\.(txt|doc)\n", "t").unwrap();
        assert!(cfg.should_include_file("test.txt"));
        assert!(cfg.should_include_file("document.DOC"));
        assert!(!cfg.should_include_file("test.tmp"));
        assert!(!cfg.should_include_file("image.jpg"));
        assert!(!cfg.should_include_file("x.txt.bak"));
    }

    #[test]
    fn test_get_zip_compression_level() {
        for (level, want) in [(-1, 6), (0, 0), (5, 5)] {
            let config = Config {
                compress_level: level,
                ..Config::default()
            };
            assert_eq!(config.get_zip_compression_level(), want);
        }
    }

    #[test]
    fn test_strict_validation_errors() {
        for (text, why) in [
            ("CompressLevel=10\n", "compress range"),
            ("CompressLevel=-2\n", "compress range"),
            ("RemovesRedundantFolder=3\n", "mode range"),
            ("FileTimeMode=2\n", "mode range"),
            ("FolderTimeMode=9\n", "mode range"),
            ("WarningLevel=3\n", "level range"),
            ("UnknownKey=1\n", "unknown key"),
            ("SearchSubfolders=1\nSearchSubfolders=0\n", "duplicate"),
            ("SearchSubfolders=maybe\n", "bool"),
            ("FileAttribute=64\n", "attr bits"),
            ("FileAttribute=-2\n", "attr bits"),
            ("AppendFile=[\n", "regex"),
            ("FileTimeMode=1\n", "required time"),
            (
                "FolderTimeMode=1\nFileTime=2024/02/30 00:00:00\n",
                "invalid date even unused",
            ),
            ("FileTime=2024-01-01 00:00:00\n", "format"),
            ("just-a-line\n", "malformed line"),
            ("[unclosed\nSearchSubfolders=1\n", "section"),
        ] {
            assert!(Config::parse_str(text, "t").is_err(), "{why}: {text:?}");
        }
    }

    #[test]
    fn test_deprecated_keys_accepted_once_and_ignored() {
        let cfg = Config::parse_str(
            "PriorityClass=2\nBatchDecompress=1\nRecyclesIndividualFiles=1\nIgnoresEncryptedFiles=1\n",
            "t",
        )
        .unwrap();
        assert_eq!(cfg.warnings.len(), 1);
        let cfg2 = Config::parse_str("BatchDecompress=0\n", "t").unwrap();
        assert_eq!(cfg2.warnings.len(), 1);
    }

    #[test]
    fn test_sections_bom_crlf_and_equals_in_regex() {
        let text = "\u{FEFF}[Setting]\r\nSearchSubfolders=0\r\n; comment\r\n# comment\r\nExcludeFile=a=b.*\r\n";
        let cfg = Config::parse_str(text, "t").unwrap();
        assert!(!cfg.search_subfolders);
        assert!(cfg.should_exclude_file("a=b"));
        assert!(cfg.should_exclude_file("A=Bxyz"));
    }

    #[test]
    fn test_alternation_backtracks_to_full_match() {
        let cfg = Config::parse_str("AppendFile=a|ab\n", "t").unwrap();
        assert!(cfg.should_include_file("ab"));
        assert!(cfg.should_include_file("a"));
        assert!(!cfg.should_include_file("abc"));
        let cfg2 = Config::parse_str("ExcludeFile=jpg|png\n", "t").unwrap();
        assert!(cfg2.should_exclude_file("png"));
        assert!(!cfg2.should_exclude_file("a.png"));
    }

    #[test]
    fn test_invalid_pattern_rejected_even_if_wrapping_would_balance() {
        assert!(Config::parse_str("AppendFile=a)|(?:b\n", "t").is_err());
        assert!(Config::parse_str("ExcludeFile=(\n", "t").is_err());
    }

    #[test]
    fn test_extended_mode_regex_with_trailing_comment() {
        // (?x) comment runs to end of pattern; textual anchor wrapping would
        // eat the closing anchor, full-span matching must still work.
        let cfg = Config::parse_str("ExcludeFile=(?x)a # comment\n", "t").unwrap();
        assert!(cfg.should_exclude_file("a"));
        assert!(!cfg.should_exclude_file("ab"));
        assert!(!cfg.should_exclude_file("ba"));
    }

    #[test]
    fn test_missing_file_is_error_for_load_but_default_for_load_or_default() {
        let p = Path::new("/nonexistent/definitely/missing.ini");
        assert!(Config::load(p).is_err());
        let d = Config::load_or_default(p).unwrap();
        assert!(d.search_subfolders);
    }
}
