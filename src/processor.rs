use anyhow::{anyhow, Context, Result};
use std::collections::HashSet;
use std::io::{IsTerminal, Read};
use std::path::{Path, PathBuf};
use walkdir::WalkDir;

use crate::config::Config;
use crate::normalize::{build_plan, desired_output_name, PlanOutcome};
use crate::transaction::discard_prepared_journal;
use crate::transaction::{
    clean_path, commit, dir_of, identity_of, is_journal_tmp_name, journal_or_orphan_exists,
    next_temp_path, recover, same_directory_entry, sync_dir, write_prepared_journal, CommitRequest,
    LockGuard, Recovery, TempZipGuard,
};
use crate::zip_io::{hash_file, read_entries, verify_archive, write_archive, DosDateTime};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ArchiveStatus {
    Converted,
    AlreadyNormalized,
    Protected,
    EmptyAfterFilter,
    MetadataUpdated,
    Failed,
    Planned,
}

impl std::fmt::Display for ArchiveStatus {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let s = match self {
            ArchiveStatus::Converted => "converted",
            ArchiveStatus::AlreadyNormalized => "already-normalized",
            ArchiveStatus::Protected => "protected",
            ArchiveStatus::EmptyAfterFilter => "empty-after-filter",
            ArchiveStatus::MetadataUpdated => "metadata-updated",
            ArchiveStatus::Failed => "failed",
            ArchiveStatus::Planned => "planned",
        };
        write!(f, "{s}")
    }
}

#[derive(Debug, Clone)]
pub struct ArchiveResult {
    pub path: PathBuf,
    pub status: ArchiveStatus,
    pub detail: String,
}

#[derive(Debug, Default)]
pub struct BatchSummary {
    pub total: usize,
    pub converted: usize,
    pub already_normalized: usize,
    pub protected: usize,
    pub empty_after_filter: usize,
    pub metadata_updated: usize,
    pub planned: usize,
    pub failed: usize,
    pub results: Vec<ArchiveResult>,
}

impl BatchSummary {
    pub fn record(&mut self, result: ArchiveResult) {
        match result.status {
            ArchiveStatus::Converted => self.converted += 1,
            ArchiveStatus::AlreadyNormalized => self.already_normalized += 1,
            ArchiveStatus::Protected => self.protected += 1,
            ArchiveStatus::EmptyAfterFilter => self.empty_after_filter += 1,
            ArchiveStatus::MetadataUpdated => self.metadata_updated += 1,
            ArchiveStatus::Planned => self.planned += 1,
            ArchiveStatus::Failed => self.failed += 1,
        }
        self.total += 1;
        self.results.push(result);
    }

    pub fn has_failures(&self) -> bool {
        self.failed > 0
    }

    pub fn print(&self, dry_run: bool) {
        if dry_run {
            println!(
                "Dry-run summary: {} target(s), {} planned, {} protected, {} empty-after-filter, {} failed",
                self.total, self.planned, self.protected, self.empty_after_filter, self.failed
            );
        } else {
            println!(
                "Summary: {} target(s), {} converted, {} already-normalized, {} protected, \
                 {} empty-after-filter, {} metadata-updated, {} failed",
                self.total,
                self.converted,
                self.already_normalized,
                self.protected,
                self.empty_after_filter,
                self.metadata_updated,
                self.failed
            );
        }
    }
}

pub struct ArchiveProcessor {
    config: Config,
    dry_run: bool,
}

fn is_zip_extension(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("zip"))
}

fn valid_output_stem(stem: &str) -> Result<()> {
    if stem.is_empty() || stem == "." || stem == ".." {
        return Err(anyhow!("invalid output name: {stem:?}"));
    }
    let bad = stem.chars().any(|c| {
        c.is_control() || matches!(c, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*')
    });
    if bad {
        return Err(anyhow!(
            "output name {stem:?} contains characters that are invalid as a file name"
        ));
    }
    let base = stem.split('.').next().unwrap_or(stem).to_ascii_uppercase();
    let reserved = matches!(base.as_str(), "CON" | "PRN" | "AUX" | "NUL")
        || (base.len() == 4
            && (base.starts_with("COM") || base.starts_with("LPT"))
            && base[3..].chars().all(|c| c.is_ascii_digit())
            && !base[3..].starts_with('0'));
    if reserved {
        return Err(anyhow!(
            "output name {stem:?} uses a reserved Windows device name"
        ));
    }
    Ok(())
}

fn has_symlink_ancestor(path: &Path) -> bool {
    // Reject when any existing ancestor component is a symlink (or junction),
    // excluding the file itself (the caller already classified it).
    // macOS system firmlinks (/var -> /private/var, /tmp -> /private/tmp)
    // are the one allowance: their canonical target is exactly
    // `/private` + the given absolute path, which is how macOS exposes its
    // real filesystem roots and temp directories.
    let mut current = Some(dir_of(path).to_path_buf());
    while let Some(dir) = current {
        if std::fs::symlink_metadata(&dir)
            .map(|md| md.file_type().is_symlink())
            .unwrap_or(false)
        {
            let is_system_firmlink = cfg!(target_os = "macos")
                && dir.is_absolute()
                && std::fs::canonicalize(&dir)
                    .map(|canon| {
                        canon == Path::new("/private").join(dir.strip_prefix("/").unwrap_or(&dir))
                    })
                    .unwrap_or(false);
            if !is_system_firmlink {
                return true;
            }
        }
        current = dir.parent().map(|p| {
            if p.as_os_str().is_empty() {
                Path::new(".").to_path_buf()
            } else {
                p.to_path_buf()
            }
        });
        if current.as_deref() == Some(Path::new(".")) {
            break;
        }
    }
    false
}

/// Read-only output-name selection for dry-run display (commit re-reserves
/// atomically). Mirrors the commit-time `_1`, `_2`, ... numbering.
fn planned_output_path(dir: &Path, desired_name: &str, source: &Path) -> Result<PathBuf> {
    let stem = desired_name.strip_suffix(".zip").unwrap_or(desired_name);
    for attempt in 0..=9999u32 {
        let name = if attempt == 0 {
            desired_name.to_string()
        } else {
            format!("{stem}_{attempt}.zip")
        };
        let candidate = clean_path(&dir.join(&name));
        let is_self = same_directory_entry(source, &candidate);
        if is_self {
            return Ok(candidate);
        }
        if candidate.symlink_metadata().is_err() {
            return Ok(candidate);
        }
    }
    Err(anyhow!(
        "no free output name available near {desired_name} (tried up to {}_9999.zip)",
        desired_name.strip_suffix(".zip").unwrap_or(desired_name)
    ))
}

fn files_byte_equal(a: &Path, b: &Path) -> Result<bool> {
    let (Ok(ma), Ok(mb)) = (std::fs::metadata(a), std::fs::metadata(b)) else {
        return Ok(false);
    };
    if ma.len() != mb.len() {
        return Ok(false);
    }
    let mut fa = std::fs::File::open(a)?;
    let mut fb = std::fs::File::open(b)?;
    let mut bufa = [0u8; 64 * 1024];
    let mut bufb = [0u8; 64 * 1024];
    loop {
        let na = fa.read(&mut bufa)?;
        let nb = fb.read(&mut bufb)?;
        if na != nb || bufa[..na] != bufb[..nb] {
            return Ok(false);
        }
        if na == 0 {
            return Ok(true);
        }
    }
}

fn mtime_within_tolerance(path: &Path, expected_unix: i64, tolerance: std::time::Duration) -> bool {
    let Ok(md) = std::fs::metadata(path) else {
        return false;
    };
    let Ok(mtime) = md.modified() else {
        return false;
    };
    let expected =
        std::time::UNIX_EPOCH + std::time::Duration::from_secs(expected_unix.max(0) as u64);
    let diff = if mtime >= expected {
        mtime.duration_since(expected)
    } else {
        expected.duration_since(mtime)
    };
    diff.unwrap_or_default() <= tolerance
}

/// Arms after this process writes its early Prepared journal (which only
/// happens while holding the archive lock). On drop it discards that
/// Prepared journal if the transaction never advanced past Prepared.
/// A process that failed to acquire the lock never arms this guard, so it
/// can never delete another process's journal or temp file.
struct PreparedGuard {
    source: PathBuf,
    armed: bool,
}

impl Drop for PreparedGuard {
    fn drop(&mut self) {
        if self.armed {
            discard_prepared_journal(&self.source);
        }
    }
}

impl ArchiveProcessor {
    pub fn new(config: Config, dry_run: bool) -> Self {
        Self { config, dry_run }
    }

    pub fn config(&self) -> &Config {
        &self.config
    }

    /// Compatibility wrapper: returns the number of archives converted
    /// (in dry-run mode, the number that would be converted).
    pub fn process_path(&self, path: &Path) -> Result<usize> {
        let summary = self.process_inputs(&[path.to_path_buf()]);
        Ok(summary.converted + summary.planned)
    }

    pub fn process_inputs(&self, inputs: &[PathBuf]) -> BatchSummary {
        let mut summary = BatchSummary::default();
        let mut targets: Vec<PathBuf> = Vec::new();
        let mut seen_canonical: HashSet<PathBuf> = HashSet::new();

        for input in inputs {
            let md = match std::fs::symlink_metadata(input) {
                Ok(m) => m,
                Err(e) => {
                    // A pending journal means an interrupted transaction may
                    // have moved the source aside; recovery runs per-archive.
                    if journal_or_orphan_exists(input) {
                        Self::push_target(&mut targets, &mut seen_canonical, input.clone());
                        continue;
                    }
                    eprintln!(
                        "error: {}: input does not exist or cannot be read: {e}",
                        input.display()
                    );
                    summary.record(ArchiveResult {
                        path: input.clone(),
                        status: ArchiveStatus::Failed,
                        detail: format!("input does not exist or cannot be read: {e}"),
                    });
                    continue;
                }
            };
            let ft = md.file_type();
            if ft.is_symlink() {
                eprintln!(
                    "error: {}: input is a symbolic link; refusing to follow it",
                    input.display()
                );
                summary.record(ArchiveResult {
                    path: input.clone(),
                    status: ArchiveStatus::Failed,
                    detail: "input is a symbolic link; refusing to follow it".to_string(),
                });
            } else if ft.is_dir() {
                match self.discover(input) {
                    Ok((found, walk_errors)) => {
                        for err in &walk_errors {
                            eprintln!("error: {}: {err}", input.display());
                            summary.record(ArchiveResult {
                                path: input.clone(),
                                status: ArchiveStatus::Failed,
                                detail: err.clone(),
                            });
                        }
                        for p in found {
                            Self::push_target(&mut targets, &mut seen_canonical, p);
                        }
                    }
                    Err(e) => {
                        eprintln!("error: {}: {e:#}", input.display());
                        summary.record(ArchiveResult {
                            path: input.clone(),
                            status: ArchiveStatus::Failed,
                            detail: format!("{e:#}"),
                        })
                    }
                }
            } else if ft.is_file() {
                if is_zip_extension(input) {
                    Self::push_target(&mut targets, &mut seen_canonical, input.clone());
                } else {
                    eprintln!(
                        "error: {}: explicitly specified non-ZIP file",
                        input.display()
                    );
                    summary.record(ArchiveResult {
                        path: input.clone(),
                        status: ArchiveStatus::Failed,
                        detail: "explicitly specified non-ZIP file".to_string(),
                    });
                }
            } else {
                eprintln!(
                    "error: {}: input is not a regular file or directory",
                    input.display()
                );
                summary.record(ArchiveResult {
                    path: input.clone(),
                    status: ArchiveStatus::Failed,
                    detail: "input is not a regular file or directory".to_string(),
                });
            }
        }

        log::debug!(
            "discovery complete: {} unique ZIP target(s) from {} input(s)",
            targets.len(),
            inputs.len()
        );
        targets.sort();
        let total = targets.len();
        for (i, target) in targets.iter().enumerate() {
            if self.config.shows_progress {
                if std::io::stdout().is_terminal() {
                    print!("\r[{} / {}] {}\r", i + 1, total, target.display());
                    let _ = std::io::Write::flush(&mut std::io::stdout());
                } else {
                    println!("[{} / {}] {}", i + 1, total, target.display());
                }
            }
            let result = self.process_one(target, i + 1, total);
            match &result.status {
                ArchiveStatus::Failed => {
                    eprintln!("error: {}: {}", target.display(), result.detail);
                }
                ArchiveStatus::Protected => {
                    println!("protected: {} ({})", target.display(), result.detail);
                }
                s => {
                    if self.config.shows_progress {
                        println!("{}: {} ({})", s, target.display(), result.detail);
                    }
                }
            }
            summary.record(result);
        }
        summary
    }

    fn push_target(targets: &mut Vec<PathBuf>, seen: &mut HashSet<PathBuf>, p: PathBuf) {
        let key = std::fs::canonicalize(&p).unwrap_or_else(|_| p.clone());
        if seen.insert(key) {
            targets.push(p);
        }
    }

    fn discover(&self, dir: &Path) -> Result<(Vec<PathBuf>, Vec<String>)> {
        let walker =
            WalkDir::new(dir)
                .follow_links(false)
                .max_depth(if self.config.search_subfolders {
                    usize::MAX
                } else {
                    1
                });
        let mut found = Vec::new();
        let mut errors: Vec<String> = Vec::new();
        for entry in walker {
            let entry = match entry {
                Ok(e) => e,
                Err(e) => {
                    errors.push(format!(
                        "failed to read directory entry under {}: {e}",
                        dir.display()
                    ));
                    continue;
                }
            };
            let ft = entry.file_type();
            let path = entry.path();
            if ft.is_file() {
                if let Some(file_name) = path.file_name().and_then(|n| n.to_str()) {
                    if let Some(source_name) = file_name.strip_suffix(".unify_zip.journal") {
                        if is_zip_extension(Path::new(source_name)) {
                            if let Some(parent) = path.parent() {
                                found.push(parent.join(source_name));
                            }
                        }
                        continue;
                    }
                    if let Some(pos) = file_name.find(".unify_zip.journal.tmp-") {
                        let source_name = &file_name[..pos];
                        if is_journal_tmp_name(file_name, source_name)
                            && is_zip_extension(Path::new(source_name))
                        {
                            if let Some(parent) = path.parent() {
                                found.push(parent.join(source_name));
                            }
                            continue;
                        }
                    }
                }
                if is_zip_extension(path) {
                    found.push(path.to_path_buf());
                }
            }
            // Non-ZIP files, symlinks, and other types found by scanning are
            // ignored (never followed, never deleted).
        }
        Ok((found, errors))
    }

    fn process_one(&self, source: &Path, index: usize, total: usize) -> ArchiveResult {
        let fail = |detail: String| ArchiveResult {
            path: source.to_path_buf(),
            status: ArchiveStatus::Failed,
            detail,
        };
        match self.process_one_inner(source, index, total) {
            Ok(r) => r,
            Err(e) => fail(format!("{e:#}")),
        }
    }

    fn process_one_inner(
        &self,
        source: &Path,
        index: usize,
        total: usize,
    ) -> Result<ArchiveResult> {
        let failed = |detail: String| ArchiveResult {
            path: source.to_path_buf(),
            status: ArchiveStatus::Failed,
            detail,
        };
        if has_symlink_ancestor(source) {
            return Err(anyhow!(
                "input path traverses a symbolic link; refusing to process: {}",
                source.display()
            ));
        }
        // When a journal is pending, lock first and recover under that
        // lock: after an interrupted same-name transaction the source path
        // may currently hold the backup instead of the original. Archives
        // without a pending journal only take the lock at commit time, so
        // skipped archives (protected/empty) leave no lock file behind.
        let mut _lock_guard = if !self.dry_run && journal_or_orphan_exists(source) {
            let guard = LockGuard::acquire(source)?;
            match recover(source, self.config.uses_recycle_bin)? {
                Recovery::Completed => {
                    log::debug!("recovered completed transaction for {}", source.display());
                    return Ok(ArchiveResult {
                        path: source.to_path_buf(),
                        status: ArchiveStatus::Converted,
                        detail: "completed a previously interrupted transaction".to_string(),
                    });
                }
                Recovery::Restored | Recovery::None => {}
            }
            Some(guard)
        } else {
            None
        };
        let original_identity = identity_of(source)?;
        let entries = read_entries(source)
            .with_context(|| format!("failed to read archive metadata: {}", source.display()))?;
        let stem = source
            .file_stem()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_else(|| "archive".to_string());
        let plan_outcome = build_plan(&entries, &self.config, &stem)?;
        log::debug!(
            "plan for {}: {} source entr(ies) read",
            source.display(),
            entries.len()
        );

        match plan_outcome {
            PlanOutcome::Protected(info) => {
                if self.dry_run {
                    println!("dry-run: {} [protected]", source.display());
                    println!("  content not verified (dry-run does not read entry data)");
                    println!(
                        "  protected: {} of {} file(s) match RemarkableFile at WarningLevel={}",
                        info.matching_files.len(),
                        info.total_files,
                        self.config.warning_level
                    );
                }
                Ok(ArchiveResult {
                    path: source.to_path_buf(),
                    status: ArchiveStatus::Protected,
                    detail: format!(
                        "RemarkableFile protection (WarningLevel={}): {} of {} file(s) match; archive left unchanged",
                        self.config.warning_level,
                        info.matching_files.len(),
                        info.total_files
                    ),
                })
            }
            PlanOutcome::EmptyAfterFilter {
                excluded,
                original_file_count,
                ..
            } => {
                if self.dry_run {
                    self.print_dry_plan(
                        source,
                        &entries,
                        &[],
                        &excluded,
                        None,
                        "empty-after-filter",
                        None,
                    );
                }
                Ok(ArchiveResult {
                    path: source.to_path_buf(),
                    status: ArchiveStatus::EmptyAfterFilter,
                    detail: format!(
                        "no files remain after filtering ({} original file(s), {} excluded); archive left unchanged",
                        original_file_count,
                        excluded.len()
                    ),
                })
            }
            PlanOutcome::Ready(plan) => {
                let desired_name = desired_output_name(&plan, &stem);
                let desired_stem = desired_name
                    .strip_suffix(".zip")
                    .unwrap_or(&desired_name)
                    .to_string();
                if let Err(e) = valid_output_stem(&desired_stem) {
                    return Ok(failed(e.to_string()));
                }
                if plan.post_remarkable_notify {
                    println!(
                        "warning: archive {} contains remarkable file(s) after conversion: {}",
                        source.display(),
                        plan.post_remarkable_matches.join(", ")
                    );
                }
                if self.dry_run {
                    let planned_path =
                        match planned_output_path(dir_of(source), &desired_name, source) {
                            Ok(p) => p,
                            Err(e) => return Ok(failed(format!("{e:#}"))),
                        };
                    self.print_dry_plan(
                        source,
                        &entries,
                        &plan.entries,
                        &plan.excluded,
                        Some(
                            planned_path
                                .file_name()
                                .unwrap_or_default()
                                .to_string_lossy()
                                .as_ref(),
                        ),
                        "planned",
                        Some(plan.zip_unix_time),
                    );
                    return Ok(ArchiveResult {
                        path: source.to_path_buf(),
                        status: ArchiveStatus::Planned,
                        detail: format!(
                            "would convert {} kept file(s) to {} (content not verified in dry-run)",
                            plan.kept_file_count,
                            planned_path.display()
                        ),
                    });
                }

                if _lock_guard.is_none() {
                    _lock_guard = Some(LockGuard::acquire(source)?);
                    match recover(source, self.config.uses_recycle_bin)? {
                        Recovery::Completed => {
                            return Ok(ArchiveResult {
                                path: source.to_path_buf(),
                                status: ArchiveStatus::Converted,
                                detail: "completed a previously interrupted transaction"
                                    .to_string(),
                            });
                        }
                        Recovery::Restored | Recovery::None => {}
                    }
                }
                let identity_now = identity_of(source)?;
                if identity_now != original_identity {
                    return Err(anyhow!(
                        "source archive changed while being read; refusing to process"
                    ));
                }
                let dir = dir_of(source);
                let desired_output = clean_path(&dir.join(&desired_name));
                let temp_path = next_temp_path(dir);
                let source_sha_early = hash_file(source)?;
                // Journal first (owns the temp path), then create the temp.
                write_prepared_journal(
                    source,
                    &temp_path,
                    &desired_output,
                    &source_sha_early,
                    plan.zip_unix_time,
                )?;
                let temp = TempZipGuard::create_at(&temp_path)?;
                let _prepared_guard = PreparedGuard {
                    source: source.to_path_buf(),
                    armed: true,
                };
                let shows = self.config.shows_progress;
                let written = write_archive(
                    temp.file
                        .try_clone()
                        .context("failed to clone temp handle")?,
                    source,
                    &plan.entries,
                    self.config.compress_level,
                    |done, count| {
                        if !shows {
                            return;
                        }
                        if std::io::stdout().is_terminal() {
                            print!(
                                "\r[{} / {}] [{}/{}] entry {done}/{count}   ",
                                index, total, index, total
                            );
                            let _ = std::io::Write::flush(&mut std::io::stdout());
                        } else if done == 1 || done == count || done % 200 == 0 {
                            println!("[{} / {}] entry {done}/{count}", index, total);
                        }
                    },
                )?;
                // Sync the temporary ZIP before any verification reads it as
                // final, and set its mtime to the newest kept file time.
                temp.file
                    .sync_all()
                    .context("failed to sync temporary ZIP")?;
                verify_archive(&temp.path, &plan.entries, &written)?;
                {
                    let ft = filetime::FileTime::from_unix_time(plan.zip_unix_time, 0);
                    filetime::set_file_mtime(&temp.path, ft).with_context(|| {
                        format!(
                            "failed to set mtime on temporary ZIP {}",
                            temp.path.display()
                        )
                    })?;
                    temp.file.sync_all()?;
                }
                // Measure this filesystem's mtime error from the temp
                // round-trip at full precision; it bounds later checks.
                let mtime_tolerance: std::time::Duration = {
                    let actual = std::fs::metadata(&temp.path)
                        .and_then(|md| md.modified())
                        .map_err(|e| anyhow!("cannot read temporary ZIP mtime: {e}"))?;
                    let expected = std::time::UNIX_EPOCH
                        + std::time::Duration::from_secs(plan.zip_unix_time.max(0) as u64);
                    if actual >= expected {
                        actual.duration_since(expected)
                    } else {
                        expected.duration_since(actual)
                    }
                    .unwrap_or_default()
                };
                if mtime_tolerance > std::time::Duration::from_secs(60) {
                    return Err(anyhow!(
                        "temporary ZIP mtime is off by {:?} after setting; filesystem cannot represent the planned time",
                        mtime_tolerance
                    ));
                }

                let output_sha = hash_file(&temp.path)?;
                let source_sha = source_sha_early;

                if self.config.pre_check && files_byte_equal(source, &temp.path)? {
                    // Same entry AND exact spelling: a case-only spelling
                    // difference on a case-insensitive filesystem is a real
                    // rename and must go through commit.
                    let actual_name = std::fs::canonicalize(source)
                        .ok()
                        .and_then(|p| p.file_name().map(|n| n.to_os_string()));
                    let self_name = same_directory_entry(source, &desired_output)
                        && actual_name.is_some()
                        && desired_output.file_name() == actual_name.as_deref();
                    if self_name {
                        let source_mtime_ok =
                            mtime_within_tolerance(source, plan.zip_unix_time, mtime_tolerance);
                        if source_mtime_ok {
                            return Ok(ArchiveResult {
                                path: source.to_path_buf(),
                                status: ArchiveStatus::AlreadyNormalized,
                                detail: format!(
                                    "canonical bytes and output name already match ({} entries)",
                                    plan.entries.len()
                                ),
                            });
                        }
                        // Bytes identical but mtime differs: fix mtime only.
                        let ft = filetime::FileTime::from_unix_time(plan.zip_unix_time, 0);
                        filetime::set_file_mtime(source, ft).with_context(|| {
                            format!(
                                "failed to update mtime of already-normalized {}",
                                source.display()
                            )
                        })?;
                        let updated_ok =
                            mtime_within_tolerance(source, plan.zip_unix_time, mtime_tolerance);
                        if !updated_ok {
                            return Ok(failed(
                                "archive bytes are canonical but its mtime could not be updated to the expected value; archive content left unchanged"
                                    .to_string(),
                            ));
                        }
                        return Ok(ArchiveResult {
                            path: source.to_path_buf(),
                            status: ArchiveStatus::MetadataUpdated,
                            detail: "canonical archive; only the external mtime was updated"
                                .to_string(),
                        });
                    }
                    // Same bytes but a different planned name: fall through
                    // to the normal commit so the rename actually happens.
                }

                let final_path = commit(&CommitRequest {
                    source,
                    temp: &temp.path,
                    desired_output: &desired_output,
                    source_identity: &original_identity,
                    source_sha256: &source_sha,
                    output_sha256: &output_sha,
                    zip_unix_time: plan.zip_unix_time,
                    mtime_tolerance,
                    uses_recycle_bin: self.config.uses_recycle_bin,
                })?;
                // temp path was consumed by the publish (hard link + unlink);
                // the guard's drop tolerates the missing file.
                sync_dir(dir).ok();
                Ok(ArchiveResult {
                    path: source.to_path_buf(),
                    status: ArchiveStatus::Converted,
                    detail: format!(
                        "converted {} kept file(s) ({} excluded) to {}; remarkable matches after conversion: {}",
                        plan.kept_file_count,
                        plan.excluded.len(),
                        final_path.display(),
                        plan.post_remarkable_matches.len()
                    ),
                })
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn print_dry_plan(
        &self,
        source: &Path,
        source_entries: &[crate::zip_io::SourceEntry],
        entries: &[crate::normalize::PlanEntry],
        excluded: &[crate::normalize::ExcludedEntry],
        planned_name: Option<&str>,
        verdict: &str,
        zip_unix_time: Option<i64>,
    ) {
        println!("dry-run: {} [{}]", source.display(), verdict);
        println!("  content not verified (dry-run does not read entry data)");
        let kept_files = entries.iter().filter(|e| !e.is_dir).count();
        let gen_dirs = entries.iter().filter(|e| e.is_dir).count();
        println!(
            "  kept {} file(s), excluded {} file(s), {} directorie(s) in output",
            kept_files,
            excluded.len(),
            gen_dirs
        );
        if let Some(zut) = zip_unix_time {
            println!(
                "  planned ZIP external mtime: {} (unix {})",
                DosDateTime::from_unix_seconds(zut),
                zut
            );
        }
        if let Some(first) = entries.iter().find(|e| !e.is_dir) {
            println!(
                "  planned compression: {:?} (level {})",
                first.compression, self.config.compress_level
            );
        }
        for ex in excluded {
            println!("  exclude ({}): {}", ex.reason, ex.path);
        }
        for e in entries {
            match e.source_index {
                Some(idx) => {
                    let orig = &source_entries[idx];
                    let orig_name = orig.name.trim_end_matches('/');
                    if orig_name != e.output_name.trim_end_matches('/') {
                        println!(
                            "  move: {orig_name} -> {}",
                            e.output_name.trim_end_matches('/')
                        );
                    }
                    if let Some(ot) = orig.dos_time {
                        if ot != e.dos_time {
                            println!("  time: {} {} -> {}", e.output_name, ot, e.dos_time);
                        }
                    }
                    if orig.external_attributes != e.external_attributes || orig.system != e.system
                    {
                        println!(
                            "  attr: {} {:#x}/{:?} -> {:#x}/{:?}",
                            e.output_name,
                            orig.external_attributes,
                            orig.system,
                            e.external_attributes,
                            e.system
                        );
                    }
                    if e.is_dir {
                        println!("  dir  {} {}", e.output_name, e.dos_time);
                    }
                }
                None => {
                    println!(
                        "  generate dir (implicit): {} {}",
                        e.output_name, e.dos_time
                    );
                }
            }
        }
        if let Some(name) = planned_name {
            println!(
                "  planned output: {} (collision suffixes are re-checked atomically at commit time)",
                dir_of(source).join(name).display()
            );
        }
    }
}
