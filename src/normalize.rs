use anyhow::{anyhow, Result};
use std::collections::{BTreeMap, HashMap, HashSet};
use zip::{CompressionMethod, System};

use crate::config::Config;
use crate::zip_io::{DosDateTime, EntryKind, SourceEntry, DOS_MIN};

/// One entry of the normalized output archive.
#[derive(Debug, Clone)]
pub struct PlanEntry {
    /// Output name; directories end with `/`.
    pub output_name: String,
    pub is_dir: bool,
    /// Source entry index for files and explicit directories; `None` for
    /// implicit (synthesized) directories.
    pub source_index: Option<usize>,
    pub dos_time: DosDateTime,
    pub external_attributes: u32,
    pub system: System,
    pub compression: CompressionMethod,
    /// Expected CRC32 of the (decompressed) content; 0 for directories.
    pub expected_crc32: u32,
    pub expected_size: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExcludeReason {
    ExcludedByPattern,
    NotMatchedAppend,
}

impl std::fmt::Display for ExcludeReason {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ExcludeReason::ExcludedByPattern => write!(f, "excluded by ExcludeFile"),
            ExcludeReason::NotMatchedAppend => write!(f, "not matched by AppendFile"),
        }
    }
}

#[derive(Debug, Clone)]
pub struct ExcludedEntry {
    pub path: String,
    pub reason: ExcludeReason,
}

#[derive(Debug, Clone, Default)]
pub struct RemarkableInfo {
    pub total_files: usize,
    pub matching_files: Vec<String>,
}

impl RemarkableInfo {
    pub fn is_protected(&self, config: &Config) -> bool {
        if !config.remarkable_active() {
            return false;
        }
        match config.warning_level {
            1 => self.total_files > 0 && self.matching_files.len() == self.total_files,
            2 => !self.matching_files.is_empty(),
            _ => false,
        }
    }
}

pub struct ConversionPlan {
    pub entries: Vec<PlanEntry>,
    pub excluded: Vec<ExcludedEntry>,
    pub kept_file_count: usize,
    pub original_file_count: usize,
    pub removed_empty_dirs: Vec<String>,
    /// Common component prefix stripped from every output path (mode 1/2).
    pub common_prefix: Vec<String>,
    /// Mode-2 top folder name used as the output stem, when applicable.
    pub mode2_top: Option<String>,
    pub remarkable: RemarkableInfo,
    /// Output file names matching RemarkableFile (notification only).
    pub post_remarkable_matches: Vec<String>,
    /// True when the output names meet the same WarningLevel condition
    /// that would have protected the archive (notification only).
    pub post_remarkable_notify: bool,
    /// Unix seconds (UTC convention) for the output ZIP's own mtime.
    pub zip_unix_time: i64,
}

pub enum PlanOutcome {
    Ready(Box<ConversionPlan>),
    Protected(RemarkableInfo),
    EmptyAfterFilter {
        excluded: Vec<ExcludedEntry>,
        original_file_count: usize,
        remarkable: RemarkableInfo,
    },
}

/// Validate one entry name and return its path components (for directories
/// the trailing slash is consumed as the directory marker only).
fn validate_name(entry: &SourceEntry) -> Result<Vec<String>> {
    let name = &entry.name;
    let fail = |msg: &str| anyhow!("unsafe entry name {name:?}: {msg}");
    if name.is_empty() {
        return Err(fail("empty name"));
    }
    if name.chars().any(|c| c == '\0' || c.is_control()) {
        return Err(fail("contains control characters"));
    }
    let stripped = name.strip_suffix('/').unwrap_or(name.as_str());
    if stripped.is_empty() {
        return Err(fail("name is only a directory marker"));
    }
    if stripped.starts_with('/') {
        return Err(fail("absolute paths are not allowed"));
    }
    let components: Vec<String> = stripped.split('/').map(str::to_string).collect();
    for (i, comp) in components.iter().enumerate() {
        if comp.is_empty() {
            return Err(fail("empty path component"));
        }
        if comp == "." || comp == ".." {
            return Err(fail("`.`/`..` components are not allowed"));
        }
        if i == 0 {
            let b = comp.as_bytes();
            if b.len() >= 2 && b[0].is_ascii_alphabetic() && b[1] == b':' {
                return Err(fail("drive-letter paths are not allowed"));
            }
        }
    }
    Ok(components)
}

/// Case-folded key used only for Windows-ambiguity collision detection:
/// lowercase plus trailing dots/spaces trimmed per component.
fn folded_key(components: &[String]) -> String {
    components
        .iter()
        .map(|c| {
            // NTFS upcases both U+03A3 and U+03C2 to U+03A3; lowercase alone
            // keeps final sigma distinct, which Windows would collide.
            c.trim_end_matches(['.', ' '])
                .to_lowercase()
                .replace('\u{03C2}', "\u{03C3}")
        })
        .collect::<Vec<_>>()
        .join("/")
}

fn ancestor_paths(components: &[String]) -> Vec<String> {
    (1..components.len())
        .map(|n| components[..n].join("/"))
        .collect()
}

/// In preserve mode the DOS directory bit is still derived from the kind:
/// set for directories, cleared for regular files (spec 4.6).
fn preserve_external(external: u32, is_dir: bool) -> u32 {
    if is_dir {
        external | 0x10
    } else {
        external & !0x10
    }
}

fn dos_bits_specified(value: i32, is_dir: bool) -> (u32, System) {
    let mut bits = (value & 0x27) as u32; // 1|2|4|32
    if is_dir {
        bits |= 0x10;
    }
    (bits, System::Dos)
}

const IMPLICIT_DIR_EXTERNAL: u32 = 0x10;

struct Prepared {
    entry: usize,
    components: Vec<String>,
    path_no_slash: String,
}

/// Build the normalization plan (spec section 4, in order). Pure: no I/O.
pub fn build_plan(
    entries: &[SourceEntry],
    config: &Config,
    source_stem: &str,
) -> Result<PlanOutcome> {
    let _ = source_stem;
    // 4.1 Validate names and kinds; collect components.
    let mut prepared: Vec<Prepared> = Vec::with_capacity(entries.len());
    let mut seen_exact: HashMap<String, usize> = HashMap::new();
    let mut seen_folded: HashMap<String, String> = HashMap::new();
    let mut file_paths: HashSet<String> = HashSet::new();
    for entry in entries {
        if entry.kind == EntryKind::Other {
            return Err(anyhow!(
                "entry {:?} is neither a regular file nor a directory (symlink/special file); refusing to process archive",
                entry.name
            ));
        }
        let components = validate_name(entry)?;
        let path_no_slash = components.join("/");
        if let Some(prev) = seen_exact.get(&path_no_slash) {
            return Err(anyhow!(
                "duplicate entry name {path_no_slash:?} (entries {prev} and {})",
                entry.index
            ));
        }
        seen_exact.insert(path_no_slash.clone(), entry.index);
        // Windows-ambiguous input names fail before filtering (spec 4.1),
        // even when one side would later be excluded.
        let folded = folded_key(&components);
        if let Some(prev_name) = seen_folded.get(&folded) {
            if *prev_name != path_no_slash {
                return Err(anyhow!(
                    "entry names {prev_name:?} and {path_no_slash:?} collide on case-insensitive filesystems"
                ));
            }
        } else {
            seen_folded.insert(folded, path_no_slash.clone());
        }
        if entry.kind == EntryKind::File {
            file_paths.insert(path_no_slash.clone());
        }
        prepared.push(Prepared {
            entry: entry.index,
            components,
            path_no_slash,
        });
    }
    // A regular file must not be the parent of any other entry (exact and
    // case-folded, checked before filtering so excluded children cannot
    // hide the collision).
    let folded_files: HashSet<String> = file_paths
        .iter()
        .map(|f| folded_key(&f.split('/').map(str::to_string).collect::<Vec<_>>()))
        .collect();
    for p in &prepared {
        for anc in ancestor_paths(&p.components) {
            if file_paths.contains(&anc)
                || folded_files.contains(&folded_key(
                    &anc.split('/').map(str::to_string).collect::<Vec<_>>(),
                ))
            {
                return Err(anyhow!(
                    "entry {:?} is nested under regular file {anc:?}",
                    entries[p.entry].name
                ));
            }
        }
    }

    // 4.2 RemarkableFile protection (before filtering, on original paths).
    let files: Vec<&Prepared> = prepared
        .iter()
        .filter(|p| entries[p.entry].kind == EntryKind::File)
        .collect();
    let mut remarkable = RemarkableInfo {
        total_files: files.len(),
        matching_files: Vec::new(),
    };
    if config.remarkable_active() {
        for f in &files {
            if config.is_remarkable_file(&f.path_no_slash) {
                remarkable.matching_files.push(f.path_no_slash.clone());
            }
        }
    }
    if remarkable.is_protected(config) {
        return Ok(PlanOutcome::Protected(remarkable));
    }

    // 4.3 Filter regular files. Exclusion wins over inclusion.
    let mut kept: Vec<&Prepared> = Vec::new();
    let mut excluded: Vec<ExcludedEntry> = Vec::new();
    for f in &files {
        let name = &f.path_no_slash;
        let reason = if config.should_exclude_file(name) {
            Some(ExcludeReason::ExcludedByPattern)
        } else if !config.should_include_file(name) {
            Some(ExcludeReason::NotMatchedAppend)
        } else {
            None
        };
        match reason {
            Some(reason) => excluded.push(ExcludedEntry {
                path: name.clone(),
                reason,
            }),
            None => kept.push(f),
        }
    }
    if kept.is_empty() {
        return Ok(PlanOutcome::EmptyAfterFilter {
            excluded,
            original_file_count: files.len(),
            remarkable,
        });
    }
    for f in &kept {
        let src = &entries[f.entry];
        if src.encrypted {
            return Err(anyhow!(
                "entry {:?} is encrypted and would be kept; refusing to process archive",
                src.name
            ));
        }
        if src.dos_time.is_none() {
            return Err(anyhow!("entry {:?} has an invalid DOS timestamp", src.name));
        }
        if !matches!(
            src.compression,
            CompressionMethod::Stored | CompressionMethod::Deflated
        ) {
            return Err(anyhow!(
                "entry {:?} uses unsupported compression method {:?}; refusing to process archive",
                src.name,
                src.compression
            ));
        }
    }

    // Normalized file times (4.5, file part).
    let file_time_of = |p: &Prepared| -> DosDateTime {
        if config.file_time_mode == 1 {
            config.file_time.expect("validated by config parsing")
        } else {
            entries[p.entry].dos_time.expect("checked above")
        }
    };
    let normalized_file_times: HashMap<String, DosDateTime> = kept
        .iter()
        .map(|p| (p.path_no_slash.clone(), file_time_of(p)))
        .collect();

    // 4.4 Empty directories and ancestor completion (original path space).
    let kept_ancestors: HashSet<String> = kept
        .iter()
        .flat_map(|p| ancestor_paths(&p.components))
        .collect();
    let explicit_dirs: Vec<&Prepared> = prepared
        .iter()
        .filter(|p| entries[p.entry].kind == EntryKind::Dir)
        .collect();
    let mut retained_dirs: Vec<&Prepared> = Vec::new();
    let mut removed_empty_dirs: Vec<String> = Vec::new();
    for d in &explicit_dirs {
        if config.deletes_empty_folder && !kept_ancestors.contains(&d.path_no_slash) {
            removed_empty_dirs.push(d.path_no_slash.clone());
        } else {
            retained_dirs.push(d);
        }
    }

    // Longest common component prefix. Files contribute their parent path;
    // retained empty directories contribute only their parent path so they
    // are never stripped away themselves.
    let mut candidates: Vec<Vec<String>> = Vec::new();
    for f in &kept {
        candidates.push(f.components[..f.components.len() - 1].to_vec());
    }
    for d in &retained_dirs {
        if !kept_ancestors.contains(&d.path_no_slash) {
            candidates.push(d.components[..d.components.len() - 1].to_vec());
        }
    }
    let common_prefix: Vec<String> = if config.removes_redundant_folder == 0 {
        Vec::new()
    } else {
        longest_common_prefix(&candidates)
    };
    let mode2_top = if config.removes_redundant_folder == 2 && !common_prefix.is_empty() {
        Some(common_prefix[0].clone())
    } else {
        None
    };
    let strip = |components: &[String]| -> Vec<String> {
        if components.len() <= common_prefix.len() {
            Vec::new()
        } else {
            components[common_prefix.len()..].to_vec()
        }
    };

    // Directory set in original space: retained explicit directories plus
    // every ancestor of kept files and of retained directories.
    // Maps original path -> explicit source index (None = implicit).
    let mut dir_set: BTreeMap<String, Option<usize>> = BTreeMap::new();
    let explicit_by_path: HashMap<&str, usize> = explicit_dirs
        .iter()
        .map(|d| (d.path_no_slash.as_str(), d.entry))
        .collect();
    for d in &retained_dirs {
        dir_set.insert(d.path_no_slash.clone(), Some(d.entry));
    }
    for f in &kept {
        for anc in ancestor_paths(&f.components) {
            dir_set
                .entry(anc.clone())
                .or_insert_with(|| explicit_by_path.get(anc.as_str()).copied());
        }
    }
    for d in &retained_dirs {
        for anc in ancestor_paths(&d.components) {
            dir_set
                .entry(anc.clone())
                .or_insert_with(|| explicit_by_path.get(anc.as_str()).copied());
        }
    }
    // Retained directories whose explicit entry was dropped by
    // DeletesEmptyFolder cannot be ancestors of kept files (those are
    // retained), and empty retained ones keep their own entries above.

    // Every retained explicit directory must carry a valid DOS timestamp,
    // even when FolderTimeMode would replace it (spec 4.5 refuses to invent
    // or silently discard invalid stored times for retained entries).
    for d in &retained_dirs {
        if entries[d.entry].dos_time.is_none() {
            return Err(anyhow!(
                "directory {:?} has an invalid DOS timestamp",
                entries[d.entry].name
            ));
        }
    }

    // Folder times by ancestor aggregation (linear in total path
    // components; no file-by-directory double scan, spec 4.4/4.5).
    let mut newest_file_by_dir: HashMap<String, DosDateTime> = HashMap::new();
    for (path, t) in &normalized_file_times {
        let components: Vec<&str> = path.split('/').collect();
        for n in 1..components.len() {
            let anc = components[..n].join("/");
            let slot = newest_file_by_dir.entry(anc).or_insert(*t);
            if *t > *slot {
                *slot = *t;
            }
        }
    }
    let mut newest_empty_by_dir: HashMap<String, DosDateTime> = HashMap::new();
    for d in &retained_dirs {
        if kept_ancestors.contains(&d.path_no_slash) {
            continue;
        }
        let t = entries[d.entry].dos_time.expect("validated above");
        for anc in ancestor_paths(&d.components) {
            let slot = newest_empty_by_dir.entry(anc).or_insert(t);
            if t > *slot {
                *slot = t;
            }
        }
    }

    let folder_time_of = |orig_path: &str, explicit: Option<usize>| -> Result<DosDateTime> {
        let mode0_rule = |explicit: Option<usize>| -> Result<DosDateTime> {
            if let Some(idx) = explicit {
                entries[idx].dos_time.ok_or_else(|| {
                    anyhow!(
                        "directory {:?} has an invalid DOS timestamp",
                        entries[idx].name
                    )
                })
            } else if let Some(t) = newest_file_by_dir.get(orig_path) {
                Ok(*t)
            } else if let Some(t) = newest_empty_by_dir.get(orig_path) {
                Ok(*t)
            } else {
                Ok(DOS_MIN)
            }
        };
        match config.folder_time_mode {
            1 => Ok(config.folder_time.expect("validated by config parsing")),
            2 => {
                if let Some(t) = newest_file_by_dir.get(orig_path) {
                    Ok(*t)
                } else {
                    mode0_rule(explicit)
                }
            }
            _ => mode0_rule(explicit),
        }
    };

    // Build output entries.
    let mut plan_entries: Vec<PlanEntry> = Vec::new();
    for f in &kept {
        let src = &entries[f.entry];
        let out_components = strip(&f.components);
        let (external, system) = if config.file_attribute >= 0 {
            dos_bits_specified(config.file_attribute, false)
        } else {
            (
                preserve_external(src.external_attributes, false),
                src.system,
            )
        };
        plan_entries.push(PlanEntry {
            output_name: out_components.join("/"),
            is_dir: false,
            source_index: Some(f.entry),
            dos_time: file_time_of(f),
            external_attributes: external,
            system,
            compression: if config.compress_level == 0 {
                CompressionMethod::Stored
            } else {
                CompressionMethod::Deflated
            },
            expected_crc32: src.crc32,
            expected_size: src.size,
        });
    }
    for (orig_path, explicit) in &dir_set {
        let orig_components: Vec<String> = orig_path.split('/').map(str::to_string).collect();
        let out_components = strip(&orig_components);
        if out_components.is_empty() {
            continue; // the stripped common prefix itself is not emitted
        }
        let (external, system) = if config.folder_attribute >= 0 {
            dos_bits_specified(config.folder_attribute, true)
        } else if let Some(idx) = explicit {
            let src = &entries[*idx];
            (preserve_external(src.external_attributes, true), src.system)
        } else {
            (IMPLICIT_DIR_EXTERNAL, System::Dos)
        };
        plan_entries.push(PlanEntry {
            output_name: format!("{}/", out_components.join("/")),
            is_dir: true,
            source_index: *explicit,
            dos_time: folder_time_of(orig_path, *explicit)?,
            external_attributes: external,
            system,
            compression: CompressionMethod::Stored,
            expected_crc32: 0,
            expected_size: 0,
        });
    }

    // 4.7 Sort by the UTF-8 bytes of the output name (directories include `/`).
    plan_entries.sort_by(|a, b| a.output_name.as_bytes().cmp(b.output_name.as_bytes()));

    // Post-normalization collision checks (exact and Windows-folded), plus
    // file-as-parent in output space.
    let mut exact: HashSet<String> = HashSet::new();
    let mut folded: HashMap<String, String> = HashMap::new();
    let mut out_file_bases: HashSet<String> = HashSet::new();
    for e in &plan_entries {
        let base = e.output_name.strip_suffix('/').unwrap_or(&e.output_name);
        if !exact.insert(base.to_string()) {
            return Err(anyhow!(
                "normalized output collision: {base:?} would be written more than once"
            ));
        }
        let comps: Vec<String> = base.split('/').map(str::to_string).collect();
        let key = folded_key(&comps);
        if let Some(prev) = folded.get(&key) {
            return Err(anyhow!(
                "normalized outputs {prev:?} and {base:?} collide on case-insensitive filesystems"
            ));
        }
        folded.insert(key, base.to_string());
        if !e.is_dir {
            out_file_bases.insert(base.to_string());
        }
    }
    for e in &plan_entries {
        let base = e.output_name.strip_suffix('/').unwrap_or(&e.output_name);
        let comps: Vec<String> = base.split('/').map(str::to_string).collect();
        for anc in ancestor_paths(&comps) {
            if out_file_bases.contains(&anc) {
                return Err(anyhow!(
                    "normalized output {base:?} is nested under file {anc:?}"
                ));
            }
        }
    }

    let zip_unix_time = normalized_file_times
        .values()
        .max()
        .expect("kept is non-empty")
        .to_unix_seconds();

    let kept_count_for_notify = kept.len();
    let post_remarkable_matches = if config.remarkable_active() {
        plan_entries
            .iter()
            .filter(|e| !e.is_dir && config.is_remarkable_file(&e.output_name))
            .map(|e| e.output_name.clone())
            .collect()
    } else {
        Vec::new()
    };

    Ok(PlanOutcome::Ready(Box::new(ConversionPlan {
        entries: plan_entries,
        excluded,
        kept_file_count: kept.len(),
        original_file_count: files.len(),
        removed_empty_dirs,
        common_prefix: common_prefix.clone(),
        mode2_top,
        remarkable,
        post_remarkable_matches: post_remarkable_matches.clone(),
        post_remarkable_notify: config.remarkable_active()
            && match config.warning_level {
                1 => {
                    kept_count_for_notify > 0
                        && post_remarkable_matches.len() == kept_count_for_notify
                }
                2 => !post_remarkable_matches.is_empty(),
                _ => false,
            },
        zip_unix_time,
    })))
}

fn longest_common_prefix(candidates: &[Vec<String>]) -> Vec<String> {
    let Some((first, rest)) = candidates.split_first() else {
        return Vec::new();
    };
    let mut prefix: Vec<String> = first.clone();
    for cand in rest {
        let mut n = 0;
        while n < prefix.len() && n < cand.len() && prefix[n] == cand[n] {
            n += 1;
        }
        prefix.truncate(n);
        if prefix.is_empty() {
            break;
        }
    }
    prefix
}

/// Desired output file name (without directory) for a source archive.
pub fn desired_output_name(plan: &ConversionPlan, source_stem: &str) -> String {
    match &plan.mode2_top {
        Some(top) => format!("{top}.zip"),
        None => format!("{source_stem}.zip"),
    }
}
