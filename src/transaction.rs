use anyhow::{anyhow, Context, Result};
use std::fs::{File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::zip_io::hash_file;

static COUNTER: AtomicU64 = AtomicU64::new(0);

fn random_token() -> String {
    let n = COUNTER.fetch_add(1, Ordering::Relaxed);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos() as u64)
        .unwrap_or(0);
    // splitmix64 finalizer over pid/nanos/counter: unpredictable enough for
    // exclusive temp-file naming (uniqueness is enforced by create_new).
    let mut z =
        nanos ^ (u64::from(std::process::id()) << 32) ^ n.wrapping_mul(0x9E37_79B9_7F4A_7C15);
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    z ^= z >> 31;
    format!("{:x}-{:x}-{:x}", std::process::id(), nanos, z)
}

/// Filesystem identity used to detect concurrent modification of the source.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SourceIdentity {
    pub dev: u64,
    pub ino: u64,
    /// High half of the 128-bit Windows file ID (0 on other platforms).
    pub id_hi: u64,
    pub len: u64,
    pub mtime: SystemTime,
}

pub fn identity_of(path: &Path) -> Result<SourceIdentity> {
    let md =
        std::fs::metadata(path).with_context(|| format!("failed to stat {}", path.display()))?;
    let (dev, ino, id_hi) = identity_numbers_for(path, &md);
    #[cfg(windows)]
    if dev == 0 && ino == 0 && id_hi == 0 {
        return Err(anyhow!(
            "cannot obtain a stable file identity for {} on Windows; refusing to process",
            path.display()
        ));
    }
    Ok(SourceIdentity {
        dev,
        ino,
        id_hi,
        len: md.len(),
        mtime: md.modified().context("failed to read modification time")?,
    })
}

#[cfg(unix)]
fn identity_numbers_for(_path: &Path, md: &std::fs::Metadata) -> (u64, u64, u64) {
    use std::os::unix::fs::MetadataExt;
    (md.dev(), md.ino(), 0)
}

#[cfg(windows)]
fn identity_numbers_for(path: &Path, _md: &std::fs::Metadata) -> (u64, u64, u64) {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Storage::FileSystem::{
        FileIdInfo, GetFileInformationByHandleEx, FILE_ID_INFO,
    };
    let Ok(file) = File::open(path) else {
        return (0, 0, 0);
    };
    // Prefer the 128-bit file ID (unique even on ReFS); fall back to the
    // classic handle info. (0,0) means "unavailable" and is treated as a
    // hard identity failure by identity_of on Windows.
    let mut info = FILE_ID_INFO {
        VolumeSerialNumber: 0,
        FileId: windows_sys::Win32::Storage::FileSystem::FILE_ID_128 {
            Identifier: [0; 16],
        },
    };
    let ok = unsafe {
        GetFileInformationByHandleEx(
            file.as_raw_handle() as windows_sys::Win32::Foundation::HANDLE,
            FileIdInfo,
            &mut info as *mut _ as *mut core::ffi::c_void,
            core::mem::size_of::<FILE_ID_INFO>() as u32,
        )
    };
    if ok != 0 {
        let lo = u64::from_le_bytes(info.FileId.Identifier[0..8].try_into().unwrap());
        let hi = u64::from_le_bytes(info.FileId.Identifier[8..16].try_into().unwrap());
        if lo != 0 || hi != 0 {
            return (info.VolumeSerialNumber, lo, hi);
        }
    }
    let mut basic: windows_sys::Win32::Storage::FileSystem::BY_HANDLE_FILE_INFORMATION =
        unsafe { std::mem::zeroed() };
    let ok = unsafe {
        windows_sys::Win32::Storage::FileSystem::GetFileInformationByHandle(
            file.as_raw_handle() as windows_sys::Win32::Foundation::HANDLE,
            &mut basic,
        )
    };
    if ok == 0 {
        return (0, 0, 0);
    }
    (
        u64::from(basic.dwVolumeSerialNumber),
        (u64::from(basic.nFileIndexHigh) << 32) | u64::from(basic.nFileIndexLow),
        0,
    )
}

#[cfg(not(any(unix, windows)))]
fn identity_numbers_for(_path: &Path, _md: &std::fs::Metadata) -> (u64, u64, u64) {
    (0, 0, 0)
}

/// Parent directory of `path`, treating a bare file name as `.`.
pub fn dir_of(path: &Path) -> &Path {
    match path.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent,
        _ => Path::new("."),
    }
}

/// Lexically clean a path: drop `.` components (`./a.zip` == `a.zip`).
pub fn clean_path(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for comp in path.components() {
        match comp {
            std::path::Component::CurDir => {}
            std::path::Component::ParentDir => {
                // Lexically resolve `..` (absolute paths from
                // `std::path::absolute` keep a root to pop against).
                if !out.pop() {
                    out.push("..");
                }
            }
            other => out.push(other.as_os_str()),
        }
    }
    if out.as_os_str().is_empty() {
        out.push(".");
    }
    out
}

/// Absolute, cleaned spelling of a path (lexical; no existence required).
pub fn absolutize_clean(path: &Path) -> PathBuf {
    match std::path::absolute(path) {
        Ok(abs) => clean_path(&abs),
        Err(_) => clean_path(path),
    }
}

/// Path-spelling-independent equality (absolute + cleaned). Case is NOT
/// folded: on case-insensitive filesystems `A.zip` and `a.zip` differ here
/// by design; use `same_directory_entry` for entry identity.
pub fn paths_equal(a: &Path, b: &Path) -> bool {
    absolutize_clean(a) == absolutize_clean(b)
}

/// True when both paths resolve (via canonicalization) to the same real
/// directory entry. Distinct hard-link names canonicalize differently;
/// case-only spellings on case-insensitive filesystems canonicalize to the
/// single on-disk entry.
pub fn same_directory_entry(a: &Path, b: &Path) -> bool {
    // A final-component symlink is its own directory entry, never the
    // target's: publishing onto it must collide, not self-replace.
    let a_link = std::fs::symlink_metadata(a)
        .map(|m| m.file_type().is_symlink())
        .unwrap_or(false);
    let b_link = std::fs::symlink_metadata(b)
        .map(|m| m.file_type().is_symlink())
        .unwrap_or(false);
    if a_link || b_link {
        return false;
    }
    match (std::fs::canonicalize(a), std::fs::canonicalize(b)) {
        (Ok(x), Ok(y)) => x == y,
        _ => false,
    }
}

/// True when two spellings denote the same source archive: identical
/// cleaned absolute paths, the same canonical entry, or the same
/// canonical parent directory with a case-insensitively equal file name
/// (covers `sub/../book.zip` rerun as `book.zip`, and case-only respelling
/// on case-insensitive filesystems, even while the source is moved aside
/// to its backup name).
pub fn same_source_identity(a: &Path, b: &Path) -> bool {
    if paths_equal(a, b) || same_directory_entry(a, b) {
        return true;
    }
    let same_parent = match (
        std::fs::canonicalize(dir_of(a)),
        std::fs::canonicalize(dir_of(b)),
    ) {
        (Ok(x), Ok(y)) => x == y,
        _ => dir_of(a) == dir_of(b),
    };
    same_parent
        && match (a.file_name(), b.file_name()) {
            (Some(x), Some(y)) => x
                .to_string_lossy()
                .eq_ignore_ascii_case(&y.to_string_lossy()),
            _ => false,
        }
}

/// True when a recorded path belongs to the journal's transaction: same
/// directory (by entry identity or cleaned spelling) as the journal source.
fn recorded_in_journal_dir(path: &Path, journal_dir: &Path) -> bool {
    dir_of(path) == journal_dir
        || same_directory_entry(dir_of(path), journal_dir)
        || paths_equal(dir_of(path), journal_dir)
}

pub fn sync_dir(dir: &Path) -> Result<()> {
    let dir = if dir.as_os_str().is_empty() {
        Path::new(".")
    } else {
        dir
    };
    #[cfg(unix)]
    {
        let f = File::open(dir)
            .with_context(|| format!("failed to open directory {}", dir.display()))?;
        f.sync_all()
            .with_context(|| format!("failed to sync directory {}", dir.display()))?;
    }
    #[cfg(windows)]
    {
        let _ = dir; // No portable directory sync on Windows.
    }
    Ok(())
}

/// Stable identity of an open file handle, for lock-file verification.
#[cfg(unix)]
fn fd_identity(file: &File) -> Option<(u64, u64, u64)> {
    use std::os::unix::fs::MetadataExt;
    let md = file.metadata().ok()?;
    Some((md.dev(), md.ino(), 0))
}

#[cfg(windows)]
fn fd_identity(file: &File) -> Option<(u64, u64, u64)> {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Storage::FileSystem::{
        FileIdInfo, GetFileInformationByHandleEx, FILE_ID_INFO,
    };
    let mut info = FILE_ID_INFO {
        VolumeSerialNumber: 0,
        FileId: windows_sys::Win32::Storage::FileSystem::FILE_ID_128 {
            Identifier: [0; 16],
        },
    };
    let ok = unsafe {
        GetFileInformationByHandleEx(
            file.as_raw_handle() as windows_sys::Win32::Foundation::HANDLE,
            FileIdInfo,
            &mut info as *mut _ as *mut core::ffi::c_void,
            core::mem::size_of::<FILE_ID_INFO>() as u32,
        )
    };
    if ok != 0 {
        let lo = u64::from_le_bytes(info.FileId.Identifier[0..8].try_into().unwrap());
        let hi = u64::from_le_bytes(info.FileId.Identifier[8..16].try_into().unwrap());
        if lo != 0 || hi != 0 {
            return Some((info.VolumeSerialNumber, lo, hi));
        }
    }
    let mut basic: windows_sys::Win32::Storage::FileSystem::BY_HANDLE_FILE_INFORMATION =
        unsafe { std::mem::zeroed() };
    let ok = unsafe {
        windows_sys::Win32::Storage::FileSystem::GetFileInformationByHandle(
            file.as_raw_handle() as windows_sys::Win32::Foundation::HANDLE,
            &mut basic,
        )
    };
    if ok == 0 {
        return None;
    }
    Some((
        u64::from(basic.dwVolumeSerialNumber),
        (u64::from(basic.nFileIndexHigh) << 32) | u64::from(basic.nFileIndexLow),
        0,
    ))
}

#[cfg(not(any(unix, windows)))]
fn fd_identity(_file: &File) -> Option<(u64, u64, u64)> {
    None
}

fn path_identity(path: &Path) -> Option<(u64, u64, u64)> {
    let md = std::fs::symlink_metadata(path).ok()?;
    if md.file_type().is_symlink() {
        return None;
    }
    let id = identity_numbers_for(path, &md);
    if id == (0, 0, 0) {
        None
    } else {
        Some(id)
    }
}

/// Exclusive per-archive lock. Uses an OS file lock on a lock file; the
/// lock is released by the kernel when the holder dies (even on SIGKILL).
/// The file is unlinked on drop, and acquirers verify that the path still
/// names the locked inode before proceeding, so unlink races cannot
/// produce two holders.
pub struct LockGuard {
    path: PathBuf,
    file: Option<File>,
}

impl LockGuard {
    pub fn acquire(source: &Path) -> Result<Self> {
        let dir = dir_of(source);
        let name = source
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| "archive.zip".to_string());
        let path = dir.join(format!("{name}.unify_zip.lock"));
        if let Ok(md) = std::fs::symlink_metadata(&path) {
            if md.file_type().is_symlink() {
                return Err(anyhow!(
                    "lock file {} is a symbolic link; refusing to use it",
                    path.display()
                ));
            }
        }
        // Acquire the OS lock, then verify the path still names the inode
        // we locked. A previous holder may unlink the lock file just after
        // unlocking; without this check two processes could lock different
        // inodes under the same name. On mismatch, release and retry.
        for _attempt in 0..50 {
            if let Ok(md) = std::fs::symlink_metadata(&path) {
                if md.file_type().is_symlink() {
                    return Err(anyhow!(
                        "lock file {} is a symbolic link; refusing to use it",
                        path.display()
                    ));
                }
            }
            let file = OpenOptions::new()
                .write(true)
                .create(true)
                .truncate(false)
                .open(&path)
                .with_context(|| format!("failed to open lock file {}", path.display()))?;
            file.try_lock().map_err(|_| {
                anyhow!(
                    "another unify_zip process appears to be handling {} (lock file {} is held)",
                    source.display(),
                    path.display()
                )
            })?;
            let verified = match (fd_identity(&file), path_identity(&path)) {
                (Some(fd_id), Some(path_id)) => fd_id == path_id,
                (Some(_), None) => false,
                _ => true, // platform without identity: lock alone is best effort
            };
            if verified {
                return Ok(Self {
                    path,
                    file: Some(file),
                });
            }
            let _ = file.unlock();
            drop(file);
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        Err(anyhow!(
            "could not stably acquire lock file {} (repeatedly replaced by another process)",
            path.display()
        ))
    }

    pub fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for LockGuard {
    fn drop(&mut self) {
        if let Some(file) = self.file.take() {
            let _ = file.unlock();
            drop(file);
            // Remove the lock file so processed folders stay clean. The
            // race this opens (a successor locking the unlinked inode) is
            // closed by the identity verification in `acquire` above.
            let _ = std::fs::remove_file(&self.path);
        }
    }
}

/// Exclusive temporary output file in the target directory (never `.zip`).
pub struct TempZipGuard {
    pub path: PathBuf,
    pub file: File,
}

/// Allocate a fresh temporary path (not yet created). Naming it before the
/// journal is written lets the journal own the temp from the first moment.
pub fn next_temp_path(dir: &Path) -> PathBuf {
    dir.join(format!(".unify_zip-{}.tmp", random_token()))
}

impl TempZipGuard {
    pub fn create_at(path: &Path) -> Result<Self> {
        OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(path)
            .map(|file| Self {
                path: path.to_path_buf(),
                file,
            })
            .map_err(|e| {
                if e.kind() == io::ErrorKind::AlreadyExists {
                    anyhow!("temporary file {} already exists", path.display())
                } else {
                    anyhow!("failed to create temporary file {}: {e}", path.display())
                }
            })
    }
}

impl Drop for TempZipGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

pub fn journal_path_for(source: &Path) -> PathBuf {
    let dir = dir_of(source);
    let name = source
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "archive.zip".to_string());
    dir.join(format!("{name}.unify_zip.journal"))
}

/// True when `file_name` is a generated journal tmp sibling for an archive
/// named `source_name`: `<source>.unify_zip.journal.tmp-<hex-token>`.
/// The token contains only hex digits and dashes (see `random_token`), so
/// ordinary ZIP files that merely contain the marker never match.
pub fn is_journal_tmp_name(file_name: &str, source_name: &str) -> bool {
    let prefix = format!("{source_name}.unify_zip.journal.tmp-");
    let Some(rest) = file_name.strip_prefix(&prefix) else {
        return false;
    };
    !rest.is_empty() && rest.bytes().all(|b| b.is_ascii_hexdigit() || b == b'-')
}

/// True when a journal (or an orphaned journal tmp from an interrupted
/// journal install) exists for this source.
pub fn journal_or_orphan_exists(source: &Path) -> bool {
    let journal_path = journal_path_for(source);
    if journal_path.exists() {
        return true;
    }
    let dir = dir_of(source);
    let source_name = source
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "archive.zip".to_string());
    let Ok(entries) = std::fs::read_dir(dir) else {
        return false;
    };
    entries
        .flatten()
        .any(|e| is_journal_tmp_name(&e.file_name().to_string_lossy(), &source_name))
}

fn hex_encode(text: &str) -> String {
    text.as_bytes().iter().map(|b| format!("{b:02x}")).collect()
}

fn hex_decode(text: &str) -> Result<String> {
    let mut bytes = Vec::with_capacity(text.len() / 2);
    let raw = text.as_bytes();
    if !raw.len().is_multiple_of(2) {
        return Err(anyhow!("corrupt hex value in journal"));
    }
    for pair in raw.chunks(2) {
        let s = std::str::from_utf8(pair).context("corrupt hex in journal")?;
        bytes.push(u8::from_str_radix(s, 16).map_err(|_| anyhow!("corrupt hex in journal"))?);
    }
    String::from_utf8(bytes).map_err(|e| anyhow!("invalid UTF-8 in journal: {e}"))
}

#[derive(Debug, Clone)]
pub struct Journal {
    pub state: String, // Prepared | BackedUp | Committed
    pub source: PathBuf,
    pub temp: Option<PathBuf>,
    pub output: Option<PathBuf>,
    /// Path currently holding the original bytes (the backup path after a
    /// same-name move, or the source path itself for different-name output).
    pub backup: Option<PathBuf>,
    pub source_sha256: String,
    pub output_sha256: String,
    /// Identity of the published output (device/inode where available),
    /// recorded in the Published state to prove this transaction placed it.
    pub output_dev: u64,
    pub output_ino: u64,
    pub output_id_hi: u64,
    pub zip_unix_time: i64,
}

impl Journal {
    fn write(&self) -> Result<()> {
        let path = journal_path_for(&self.source);
        let enc = |p: &Option<PathBuf>| {
            p.as_ref()
                .map(|p| hex_encode(&p.to_string_lossy()))
                .unwrap_or_default()
        };
        let text = format!(
            "state={}\nsource={}\ntemp={}\noutput={}\nbackup={}\nsource_sha256={}\noutput_sha256={}\nzip_unix_time={}\noutput_dev={}\noutput_ino={}\noutput_id_hi={}\n",
            self.state,
            hex_encode(&self.source.to_string_lossy()),
            enc(&self.temp),
            enc(&self.output),
            enc(&self.backup),
            self.source_sha256,
            self.output_sha256,
            self.zip_unix_time,
            self.output_dev,
            self.output_ino,
            self.output_id_hi,
        );
        // Write to a sibling file, sync, then rename into place so a crash
        // mid-write cannot leave a half-written journal at the real path.
        let tmp = {
            let mut p = path.clone().into_os_string();
            p.push(format!(".tmp-{}", random_token()));
            PathBuf::from(p)
        };
        {
            let mut f = OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&tmp)
                .with_context(|| format!("failed to write journal {}", path.display()))?;
            f.write_all(text.as_bytes())
                .context("failed to write journal")?;
            f.sync_all().context("failed to sync journal")?;
        }
        // Install by rename: std replaces an existing destination file on
        // both Unix and Windows, so the previous journal is never deleted
        // before its replacement is complete.
        std::fs::rename(&tmp, &path)
            .with_context(|| format!("failed to install journal {}", path.display()))?;
        sync_dir(dir_of(&path))?;
        Ok(())
    }

    fn remove(&self) {
        let journal_path = journal_path_for(&self.source);
        let _ = std::fs::remove_file(&journal_path);
        // Also clear orphaned tmp siblings from interrupted installs.
        let dir = dir_of(&self.source);
        let source_name = self
            .source
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| "archive.zip".to_string());
        if let Ok(entries) = std::fs::read_dir(dir) {
            for entry in entries.flatten() {
                if is_journal_tmp_name(&entry.file_name().to_string_lossy(), &source_name) {
                    let _ = std::fs::remove_file(entry.path());
                }
            }
        }
        let _ = sync_dir(dir_of(&self.source));
    }

    fn read(path: &Path) -> Result<Self> {
        let text = std::fs::read_to_string(path)
            .with_context(|| format!("failed to read journal {}", path.display()))?;
        let get = |key: &str| -> Option<String> {
            text.lines()
                .find_map(|l| l.strip_prefix(&format!("{key}=")).map(str::to_string))
        };
        let dec = |key: &str| -> Result<Option<PathBuf>> {
            match get(key) {
                Some(v) if !v.is_empty() => Ok(Some(PathBuf::from(hex_decode(&v)?))),
                _ => Ok(None),
            }
        };
        Ok(Self {
            state: get("state").ok_or_else(|| anyhow!("journal missing state"))?,
            source: PathBuf::from(hex_decode(
                &get("source").ok_or_else(|| anyhow!("journal missing source"))?,
            )?),
            temp: dec("temp")?,
            output: dec("output")?,
            backup: dec("backup")?,
            source_sha256: get("source_sha256").unwrap_or_default(),
            output_sha256: get("output_sha256").unwrap_or_default(),
            zip_unix_time: get("zip_unix_time")
                .and_then(|v| v.parse().ok())
                .unwrap_or(0),
            output_dev: get("output_dev").and_then(|v| v.parse().ok()).unwrap_or(0),
            output_ino: get("output_ino").and_then(|v| v.parse().ok()).unwrap_or(0),
            output_id_hi: get("output_id_hi")
                .and_then(|v| v.parse().ok())
                .unwrap_or(0),
        })
    }
}

/// Request recycling through the Windows shell. FOF_ALLOWUNDO alone
/// does not guarantee that the shell can restore the file.
#[cfg(windows)]
fn recycle_windows(path: &Path) -> Result<()> {
    use windows_sys::Win32::UI::Shell::{
        SHFileOperationW, FOF_ALLOWUNDO, FOF_NOCONFIRMATION, FOF_NOCONFIRMMKDIR, FOF_NOERRORUI,
        FOF_SILENT, FO_DELETE, SHFILEOPSTRUCTW,
    };
    let abs = std::path::absolute(path)
        .with_context(|| format!("cannot absolutize {} for recycling", path.display()))?;
    // The shell permanently deletes files on drives without a recycle bin
    // (network/removable volumes) even with FOF_ALLOWUNDO. Refuse those
    // drive types outright so the original is preserved on disposal failure.
    {
        use windows_sys::Win32::Storage::FileSystem::GetDriveTypeW;
        const DRIVE_FIXED: u32 = 3; // Win32 System::WindowsProgramming::DRIVE_FIXED
        let root = abs
            .ancestors()
            .last()
            .map(|p| p.as_os_str().to_string_lossy().into_owned())
            .unwrap_or_default();
        let mut root_wide: Vec<u16> = root.encode_utf16().collect();
        root_wide.push(0);
        let drive_type = unsafe { GetDriveTypeW(root_wide.as_ptr()) };
        if drive_type != DRIVE_FIXED {
            return Err(anyhow!(
                "recycle bin is not available for drive type {drive_type} ({}); refusing to dispose {}",
                root,
                path.display()
            ));
        }
    }
    // Lossless wide conversion: lone surrogates in NTFS names must not be
    // replaced with U+FFFD (that could name a different file).
    use std::os::windows::ffi::OsStrExt;
    {
        use windows_sys::Win32::System::Registry::{
            RegGetValueW, HKEY_CURRENT_USER, RRF_RT_REG_DWORD,
        };
        let read_dword = |subkey: &str, value: &str| -> Option<u32> {
            let sub_wide: Vec<u16> = subkey.encode_utf16().chain([0]).collect();
            let val_wide: Vec<u16> = value.encode_utf16().chain([0]).collect();
            let mut data: u32 = 0;
            let mut size = std::mem::size_of::<u32>() as u32;
            let rc = unsafe {
                RegGetValueW(
                    HKEY_CURRENT_USER,
                    sub_wide.as_ptr(),
                    val_wide.as_ptr(),
                    RRF_RT_REG_DWORD,
                    std::ptr::null_mut(),
                    &mut data as *mut _ as *mut core::ffi::c_void,
                    &mut size,
                )
            };
            if rc == 0 {
                Some(data)
            } else {
                None
            }
        };
        if read_dword(
            r"Software\Microsoft\Windows\CurrentVersion\Explorer",
            "NoRecycleFiles",
        ) == Some(1)
        {
            return Err(anyhow!(
                "recycle bin is disabled by the NoRecycleFiles policy; refusing to dispose {}",
                path.display()
            ));
        }
        if let Ok(md) = std::fs::metadata(path) {
            // The legacy MaxSize setting cannot establish the per-volume limit.
            if let Some(max_mb) = read_dword(
                r"Software\Microsoft\Windows\CurrentVersion\Explorer\BitBucket",
                "MaxSize",
            ) {
                if md.len() > u64::from(max_mb) * 1024 * 1024 {
                    return Err(anyhow!(
                        "file {} ({} bytes) exceeds the recycle bin capacity ({} MiB); refusing to dispose",
                        path.display(),
                        md.len(),
                        max_mb
                    ));
                }
            }
        }
    }
    let mut wide: Vec<u16> = abs.as_os_str().encode_wide().collect();
    wide.push(0);
    wide.push(0); // double-null terminator required by SHFileOperationW
    let mut op: SHFILEOPSTRUCTW = unsafe { std::mem::zeroed() };
    op.wFunc = FO_DELETE;
    op.pFrom = wide.as_ptr();
    op.pTo = std::ptr::null();
    op.fFlags =
        (FOF_ALLOWUNDO | FOF_SILENT | FOF_NOCONFIRMATION | FOF_NOERRORUI | FOF_NOCONFIRMMKDIR)
            as u16;
    op.hwnd = std::ptr::null_mut();
    let rc = unsafe { SHFileOperationW(&mut op) };
    if rc != 0 {
        return Err(anyhow!(
            "recycle bin operation failed for {} (SHFileOperationW result {rc})",
            path.display()
        ));
    }
    if op.fAnyOperationsAborted != 0 {
        return Err(anyhow!(
            "recycle bin operation was aborted for {}; file preserved",
            path.display()
        ));
    }
    Ok(())
}

pub fn dispose_original(path: &Path, uses_recycle_bin: bool) -> Result<()> {
    if uses_recycle_bin {
        #[cfg(windows)]
        let result = recycle_windows(path);
        #[cfg(not(windows))]
        let result = trash::delete(path).map_err(|e| anyhow!("{e}"));
        // Some platforms report success even when the operation is aborted
        // (e.g. a cancelled recycle-bin confirmation on Windows). Only treat
        // the disposal as done when the file is actually gone.
        if result.is_ok() && path.exists() {
            return Err(anyhow!(
                "recycle bin operation did not move {} (file still present); refusing to report disposal",
                path.display()
            ));
        }
        result.map_err(|e| {
            anyhow!(
                "failed to move {} to the recycle bin (refusing permanent deletion): {e}",
                path.display()
            )
        })
    } else {
        std::fs::remove_file(path).with_context(|| format!("failed to delete {}", path.display()))
    }
}

fn try_publish(temp: &Path, dest: &Path) -> std::result::Result<(), std::io::Error> {
    match std::fs::hard_link(temp, dest) {
        Ok(()) => {
            std::fs::remove_file(temp).map_err(|e| {
                std::io::Error::new(
                    e.kind(),
                    format!(
                        "published to {} but failed to remove temp {}: {e}",
                        dest.display(),
                        temp.display()
                    ),
                )
            })?;
            Ok(())
        }
        Err(e) => Err(e),
    }
}

/// Move `src` to `dest` without overwriting: hard-link then unlink, so an
/// existing destination is never replaced (unlike `fs::rename` on Unix).
fn move_no_replace(src: &Path, dest: &Path) -> std::result::Result<(), std::io::Error> {
    std::fs::hard_link(src, dest).and_then(|()| std::fs::remove_file(src))
}

fn mtime_within(path: &Path, expected_unix: i64, tolerance: std::time::Duration) -> bool {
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

/// Set the published output's mtime to the planned value, sync file and
/// parent directory. Used by recovery before any disposal, mirroring the
/// normal commit verification.
fn finalize_output(path: &Path, zip_unix_time: i64) -> Result<()> {
    let ft = filetime::FileTime::from_unix_time(zip_unix_time, 0);
    filetime::set_file_mtime(path, ft)
        .with_context(|| format!("failed to set mtime on {}", path.display()))?;
    // Write access is required for FlushFileBuffers on Windows.
    let f = OpenOptions::new()
        .write(true)
        .open(path)
        .with_context(|| format!("failed to open {} for sync", path.display()))?;
    f.sync_all()
        .with_context(|| format!("failed to sync {}", path.display()))?;
    drop(f);
    // Read the mtime back: it must match to filesystem granularity (the
    // planned DOS time is even-second; allow a 2-second rounding bound).
    let actual = std::fs::metadata(path)
        .and_then(|md| md.modified())
        .with_context(|| format!("failed to read back mtime of {}", path.display()))?;
    let expected =
        std::time::UNIX_EPOCH + std::time::Duration::from_secs(zip_unix_time.max(0) as u64);
    let diff = if actual >= expected {
        actual.duration_since(expected)
    } else {
        expected.duration_since(actual)
    };
    let diff_secs = diff.unwrap_or_default();
    if diff_secs > std::time::Duration::from_secs(2) {
        return Err(anyhow!(
            "mtime of {} after setting is {:?} away from planned unix {}; refusing to dispose originals",
            path.display(),
            diff_secs,
            zip_unix_time
        ));
    }
    sync_dir(dir_of(path))?;
    Ok(())
}

/// Record a Prepared journal before the candidate is written, so a kill
/// during the write phase still leaves an owned temp path to clean up.
pub fn write_prepared_journal(
    source: &Path,
    temp: &Path,
    desired_output: &Path,
    source_sha256: &str,
    zip_unix_time: i64,
) -> Result<()> {
    let journal = Journal {
        state: "Prepared".to_string(),
        source: absolutize_clean(source),
        temp: Some(absolutize_clean(temp)),
        output: Some(absolutize_clean(desired_output)),
        // No backup exists yet; recorded only once a move-aside target is
        // chosen, so recovery can never mistake the source for its backup.
        backup: None,
        source_sha256: source_sha256.to_string(),
        output_sha256: String::new(),
        zip_unix_time,
        output_dev: 0,
        output_ino: 0,
        output_id_hi: 0,
    };
    journal.write()
}

pub struct CommitRequest<'a> {
    pub source: &'a Path,
    pub temp: &'a Path,
    pub desired_output: &'a Path,
    pub source_identity: &'a SourceIdentity,
    pub source_sha256: &'a str,
    pub output_sha256: &'a str,
    pub zip_unix_time: i64,
    /// Filesystem mtime tolerance, measured from the temp file round-trip
    /// on this filesystem (zero when the FS stores exact timestamps).
    pub mtime_tolerance: std::time::Duration,
    pub uses_recycle_bin: bool,
}

/// Same-name journaled commit: move the source aside to a backup, publish
/// the verified temp under the same entry name, verify, then dispose.
fn commit_same_name(
    req: &CommitRequest,
    journal: &mut Journal,
    dir: &Path,
    desired_output: &Path,
    verify_final: &dyn Fn(&Path) -> Result<()>,
) -> Result<PathBuf> {
    let source = req.source;
    journal.output = Some(absolutize_clean(desired_output));
    journal.write()?;
    let backup = {
        let name = source
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| "archive.zip".to_string());
        let mut chosen = None;
        for _ in 0..64 {
            let candidate = dir.join(format!(".{name}.unify_zip-backup-{}.bak", random_token()));
            if !candidate.exists() {
                chosen = Some(candidate);
                break;
            }
        }
        chosen.ok_or_else(|| anyhow!("failed to allocate a backup file name"))?
    };
    // Record the backup path before moving anything, so a crash in the
    // window between the rename and the next journal write is recoverable.
    journal.backup = Some(absolutize_clean(&backup));
    journal.write()?;
    move_no_replace(source, &backup).with_context(|| {
        format!(
            "failed to move source {} aside to {}",
            source.display(),
            backup.display()
        )
    })?;
    journal.state = "BackedUp".to_string();
    journal.backup = Some(absolutize_clean(&backup));
    if let Err(e) = journal.write() {
        // Best effort restore before reporting.
        if !source.exists() && backup.exists() {
            let _ = move_no_replace(&backup, source);
        }
        if source.exists() {
            let _ = std::fs::remove_file(req.temp);
            journal.remove();
        }
        return Err(e);
    }
    match try_publish(req.temp, desired_output) {
        Ok(()) => {}
        Err(e) => {
            // Restore the original before reporting failure.
            let restored = !source.exists()
                && backup.exists()
                && move_no_replace(&backup, source).is_ok()
                && source.exists();
            if restored {
                journal.remove();
            }
            return Err(anyhow!(
                "failed to publish new archive {}: {e} (original restored: {restored})",
                desired_output.display()
            ));
        }
    }
    sync_dir(dir)?;
    journal.state = "Committed".to_string();
    journal.write()?;
    verify_final(desired_output)?;
    if identity_of(&backup).ok() != Some(req.source_identity.clone()) {
        return Err(anyhow!(
            "backup {} identity changed after move-aside; refusing to dispose it (journal preserved at {})",
            backup.display(),
            journal_path_for(source).display()
        ));
    }
    dispose_original(&backup, req.uses_recycle_bin).map_err(|e| {
        anyhow!(
            "new archive is published at {} but disposing the original backup {} failed: {e:#}; \
             both files are preserved and the journal {} can complete the disposal on the next run",
            desired_output.display(),
            backup.display(),
            journal_path_for(source).display()
        )
    })?;
    journal.remove();
    Ok(desired_output.to_path_buf())
}

pub fn commit(req: &CommitRequest) -> Result<PathBuf> {
    let source = req.source;
    let dir = dir_of(source);
    let current = identity_of(source).context("source archive vanished before commit")?;
    if current != *req.source_identity {
        return Err(anyhow!(
            "source archive changed during processing; refusing to replace it: {}",
            source.display()
        ));
    }

    let mut journal = Journal {
        state: "Prepared".to_string(),
        source: absolutize_clean(source),
        temp: Some(absolutize_clean(req.temp)),
        output: Some(absolutize_clean(req.desired_output)),
        backup: None,
        source_sha256: req.source_sha256.to_string(),
        output_sha256: req.output_sha256.to_string(),
        zip_unix_time: req.zip_unix_time,
        output_dev: 0,
        output_ino: 0,
        output_id_hi: 0,
    };
    journal.write()?;

    // Verify the published final path (hash + mtime) before any disposal.
    let verify_final = |final_path: &Path| -> Result<()> {
        if !hash_matches(final_path, req.output_sha256) {
            return Err(anyhow!(
                "published archive {} does not match the verified hash; keeping journal for recovery",
                final_path.display()
            ));
        }
        if !mtime_within(final_path, req.zip_unix_time, req.mtime_tolerance) {
            return Err(anyhow!(
                "published archive {} mtime is outside the filesystem tolerance of {:?} (expected unix {}); keeping journal for recovery",
                final_path.display(),
                req.mtime_tolerance,
                req.zip_unix_time
            ));
        }
        Ok(())
    };

    // Self-target resolution: the desired name itself, or the first
    // numbered candidate that is the source's own directory entry (input
    // `book_1.zip` whose desired `book.zip` is taken), takes the same-name
    // journaled path. Distinct hard-link names never match here.
    // Ordered scan: the first candidate that is either the source itself
    // or free decides the flow, mirroring dry-run planning and the
    // smallest-free-suffix rule.
    let stem0 = req
        .desired_output
        .file_stem()
        .map(|x| x.to_string_lossy().into_owned())
        .unwrap_or_else(|| "archive".to_string());
    let self_target = {
        let mut found = None;
        for n in 0..=9999u32 {
            let cand = if n == 0 {
                req.desired_output.to_path_buf()
            } else {
                dir.join(format!("{stem0}_{n}.zip"))
            };
            if same_directory_entry(source, &cand) {
                found = Some(cand);
                break;
            }
            if cand.symlink_metadata().is_err() {
                break; // first free name wins over any later self candidate
            }
        }
        found
    };
    if let Some(desired_output) = self_target {
        commit_same_name(req, &mut journal, dir, &desired_output, &verify_final)
    } else {
        let stem = req
            .desired_output
            .file_stem()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_else(|| "archive".to_string());
        let mut candidate = req.desired_output.to_path_buf();
        let mut published = false;
        for attempt in 0..=9999u32 {
            if attempt > 0 {
                candidate = dir.join(format!("{stem}_{attempt}.zip"));
            }
            if same_directory_entry(source, &candidate) {
                // Raced into the source's own name: same-name flow.
                journal.output = Some(absolutize_clean(&candidate));
                journal.write()?;
                return commit_same_name(req, &mut journal, dir, &candidate, &verify_final);
            }
            journal.output = Some(absolutize_clean(&candidate));
            // Record the candidate before publishing so recovery can tell a
            // completed publish from a collision with a pre-existing file.
            journal.write()?;
            match std::fs::hard_link(req.temp, &candidate) {
                Ok(()) => {
                    // Record the publish (with the output's identity) before
                    // unlinking the temp, so recovery can prove this
                    // transaction placed the output.
                    journal.state = "Published".to_string();
                    journal.backup = Some(absolutize_clean(source));
                    if let Ok(id) = identity_of(&candidate) {
                        journal.output_dev = id.dev;
                        journal.output_ino = id.ino;
                        journal.output_id_hi = id.id_hi;
                    }
                    journal.write()?;
                    published = true;
                    break;
                }
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(e) => {
                    journal.remove();
                    return Err(anyhow!(
                        "failed to publish new archive {}: {e}",
                        candidate.display()
                    ));
                }
            }
        }
        if !published {
            journal.remove();
            return Err(anyhow!(
                "no free output name available near {} (tried up to {stem}_9999.zip)",
                req.desired_output.display()
            ));
        }
        std::fs::remove_file(req.temp)
            .with_context(|| format!("failed to remove temporary file {}", req.temp.display()))?;
        sync_dir(dir)?;
        journal.state = "Committed".to_string();
        journal.backup = Some(absolutize_clean(source));
        journal.write()?;
        verify_final(&candidate)?;
        if identity_of(source).ok() != Some(req.source_identity.clone()) {
            return Err(anyhow!(
                "source {} changed before disposal; preserving both archives (journal at {})",
                source.display(),
                journal_path_for(source).display()
            ));
        }
        dispose_original(source, req.uses_recycle_bin).map_err(|e| {
            anyhow!(
                "new archive is published at {} but disposing the original {} failed: {e:#}; \
                 both archives are preserved",
                candidate.display(),
                source.display()
            )
        })?;
        journal.remove();
        Ok(candidate)
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum Recovery {
    None,
    /// Original restored (or stale temp/journal cleaned); process normally.
    Restored,
    /// A verified new archive is already published; do not reprocess.
    Completed,
}

fn hash_matches(path: &Path, expected: &str) -> bool {
    !expected.is_empty() && hash_file(path).map(|h| h == expected).unwrap_or(false)
}

fn ambiguous(journal_path: &Path, what: &str) -> anyhow::Error {
    anyhow!(
        "cannot safely recover from journal {}: {what}; keeping all files untouched \
         (inspect the preserved paths manually)",
        journal_path.display()
    )
}

/// Best-effort cleanup after an ordinary (non-crash) failure: when the
/// journal is still Prepared and the source is intact, the transaction
/// never moved anything, so its temp and journal can be discarded. Caller
/// must hold the archive lock. Committed/BackedUp journals are kept.
pub fn discard_prepared_journal(source: &Path) {
    let journal_path = journal_path_for(source);
    if !journal_path.exists() || !source.exists() {
        return;
    }
    if let Ok(journal) = Journal::read(&journal_path) {
        if journal.state == "Prepared" && same_source_identity(&journal.source, source) {
            if let Some(t) = &journal.temp {
                let _ = std::fs::remove_file(t);
            }
            journal.remove();
        }
    }
}

/// Recover an interrupted transaction for `source`, if one is pending.
/// Caller must hold the archive lock. On any ambiguity nothing is deleted
/// and an error names the preserved paths. The recorded output path itself
/// is never disposed of.
pub fn recover(source: &Path, uses_recycle_bin: bool) -> Result<Recovery> {
    let journal_path = journal_path_for(source);
    if !journal_path.exists() {
        adopt_orphan_journal(source, &journal_path);
    }
    if !journal_path.exists() {
        return Ok(Recovery::None);
    }
    let journal = Journal::read(&journal_path).map_err(|e| {
        ambiguous(
            &journal_path,
            &format!(
                "unreadable journal ({e:#}); preserved: {}",
                source.display()
            ),
        )
    })?;
    // The journal must belong to the locked target: a journal copied from
    // another directory records absolute paths of its original location
    // and must never drive disposal there.
    if !same_source_identity(&journal.source, source) {
        return Err(ambiguous(
            &journal_path,
            &format!(
                "journal belongs to {} but the locked target is {}; preserved: {}, {}",
                journal.source.display(),
                source.display(),
                journal.source.display(),
                source.display()
            ),
        ));
    }
    {
        let journal_dir = dir_of(&journal.source);
        let belong = [&journal.temp, &journal.output, &journal.backup]
            .iter()
            .filter_map(|recorded| recorded.as_ref().map(|path| path.as_path()))
            .all(|path| recorded_in_journal_dir(path, journal_dir));
        if !belong {
            return Err(ambiguous(
                &journal_path,
                &format!(
                    "recorded paths are not all inside {}; preserved: {}",
                    journal_dir.display(),
                    source.display()
                ),
            ));
        }
    }
    let src_exists = source.exists();
    let backup = journal.backup.clone();
    let backup_exists = backup.as_ref().is_some_and(|b| b.exists());
    let output = journal.output.clone();
    let output_exists = output.as_ref().is_some_and(|o| o.exists());
    let cleanup_temp = |journal: &Journal| {
        if let Some(t) = &journal.temp {
            let _ = std::fs::remove_file(t);
        }
    };
    // Dispose of the backup/original path only after proving by hash that
    // it still holds the recorded original bytes, and never when it is the
    // published output path itself.
    let dispose_backup_verified =
        |journal: &Journal, journal_path: &Path| -> Result<Option<Recovery>> {
            let Some(b) = journal.backup.clone() else {
                return Ok(None);
            };
            if let Some(out) = &journal.output {
                if paths_equal(out, &b) {
                    return Err(ambiguous(
                        journal_path,
                        &format!(
                            "refusing to dispose the published output {}; preserved: {}",
                            out.display(),
                            b.display()
                        ),
                    ));
                }
                finalize_output(out, journal.zip_unix_time)?;
            }
            if !b.exists() {
                return Ok(None);
            }
            if !hash_matches(&b, &journal.source_sha256) {
                return Err(ambiguous(
                    journal_path,
                    &format!(
                        "backup {} does not match the recorded source hash; preserved: {}",
                        b.display(),
                        b.display()
                    ),
                ));
            }
            dispose_original(&b, uses_recycle_bin)?;
            cleanup_temp(journal);
            journal.remove();
            Ok(Some(Recovery::Completed))
        };

    match journal.state.as_str() {
        "Prepared" => {
            // A Prepared journal never proves publication: the recorded
            // output may be the original itself (same entry, different
            // spelling) or a pre-existing identical file. Only BackedUp /
            // Committed states may complete a transaction.
            // Crash during move-aside (hard link created, source name not
            // yet unlinked) leaves both names with identical content:
            // removing the backup name restores the pre-move state.
            if src_exists {
                if let Some(b) = &backup {
                    if backup_exists
                        && !paths_equal(b, source)
                        && !same_directory_entry(b, source)
                        && hash_matches(b, &journal.source_sha256)
                        && hash_matches(source, &journal.source_sha256)
                    {
                        let _ = std::fs::remove_file(b);
                    }
                }
            }
            if backup_exists
                && !src_exists
                && backup.as_deref().is_some_and(|b| !paths_equal(b, source))
            {
                // The move aside already happened but the journal did not
                // advance past Prepared: restore the original only. A
                // Prepared journal never completes a publish/disposal.
                let b = backup.clone().unwrap();
                if !hash_matches(&b, &journal.source_sha256) {
                    return Err(ambiguous(
                        &journal_path,
                        &format!(
                            "backup {} does not match the recorded source hash; preserved: {}",
                            b.display(),
                            b.display()
                        ),
                    ));
                }
                move_no_replace(&b, source).with_context(|| {
                    format!("failed to restore {} to {}", b.display(), source.display())
                })?;
                cleanup_temp(&journal);
                journal.remove();
                return Ok(Recovery::Restored);
            }
            if !src_exists {
                return Err(ambiguous(
                    &journal_path,
                    &format!(
                        "source {} is missing and no backup exists",
                        source.display()
                    ),
                ));
            }
            cleanup_temp(&journal);
            journal.remove();
            Ok(Recovery::Restored)
        }
        "BackedUp" => recover_backed_up(&journal, &journal_path, source, uses_recycle_bin),
        "Published" => {
            let Some(out) = &output else {
                return Err(ambiguous(
                    &journal_path,
                    "published journal has no output path",
                ));
            };
            // Proof this transaction placed the output: recorded identity.
            let identity_ok = (journal.output_ino != 0 || journal.output_id_hi != 0)
                && identity_of(out)
                    .map(|id| {
                        id.dev == journal.output_dev
                            && id.ino == journal.output_ino
                            && id.id_hi == journal.output_id_hi
                    })
                    .unwrap_or(false);
            if !identity_ok {
                return Err(ambiguous(
                    &journal_path,
                    &format!(
                        "published output {} does not match the recorded identity; preserved: {}, {}",
                        out.display(),
                        out.display(),
                        source.display()
                    ),
                ));
            }
            if hash_matches(out, &journal.output_sha256) {
                if backup_exists {
                    if let Some(rec) = dispose_backup_verified(&journal, &journal_path)? {
                        return Ok(rec);
                    }
                }
                cleanup_temp(&journal);
                journal.remove();
                return Ok(Recovery::Completed);
            }
            Err(ambiguous(
                &journal_path,
                &format!(
                    "published output {} does not match the verified hash; preserved: {}, {}",
                    out.display(),
                    out.display(),
                    source.display()
                ),
            ))
        }
        "Committed" => {
            let Some(out) = &output else {
                return Err(ambiguous(
                    &journal_path,
                    "committed journal has no output path",
                ));
            };
            if output_exists && hash_matches(out, &journal.output_sha256) {
                // A replaced output with identical bytes but a different
                // identity was not placed by this transaction: keep both.
                if (journal.output_ino != 0 || journal.output_id_hi != 0)
                    && identity_of(out)
                        .map(|id| {
                            id.dev != journal.output_dev
                                || id.ino != journal.output_ino
                                || id.id_hi != journal.output_id_hi
                        })
                        .unwrap_or(true)
                {
                    return Err(ambiguous(
                        &journal_path,
                        &format!(
                            "published output {} identity changed since commit; preserved: {}, {}",
                            out.display(),
                            out.display(),
                            source.display()
                        ),
                    ));
                }
                if backup_exists {
                    if let Some(rec) = dispose_backup_verified(&journal, &journal_path)? {
                        return Ok(rec);
                    }
                }
                cleanup_temp(&journal);
                journal.remove();
                return Ok(Recovery::Completed);
            }
            if !output_exists {
                // Nothing was published after all: restore if we moved the source.
                let moved =
                    backup_exists && backup.as_deref().is_some_and(|b| !paths_equal(b, source));
                if moved {
                    let b = backup.clone().unwrap();
                    if src_exists {
                        return Err(ambiguous(
                            &journal_path,
                            &format!(
                                "both output source {} and backup {} exist; preserved: {}, {}",
                                source.display(),
                                b.display(),
                                source.display(),
                                b.display()
                            ),
                        ));
                    }
                    if !hash_matches(&b, &journal.source_sha256) {
                        return Err(ambiguous(
                            &journal_path,
                            &format!(
                                "backup {} does not match the recorded source hash; preserved: {}",
                                b.display(),
                                b.display()
                            ),
                        ));
                    }
                    move_no_replace(&b, source).with_context(|| {
                        format!("failed to restore {} to {}", b.display(), source.display())
                    })?;
                    cleanup_temp(&journal);
                    journal.remove();
                    return Ok(Recovery::Restored);
                }
                if src_exists {
                    cleanup_temp(&journal);
                    journal.remove();
                    return Ok(Recovery::Restored);
                }
                return Err(ambiguous(
                    &journal_path,
                    &format!(
                        "output {} and source {} are both missing; preserved paths: {}",
                        out.display(),
                        source.display(),
                        journal_path.display()
                    ),
                ));
            }
            Err(ambiguous(
                &journal_path,
                &format!(
                    "published output {} does not match the verified hash; preserved: {}, {}",
                    out.display(),
                    out.display(),
                    backup
                        .as_ref()
                        .map(|b| b.display().to_string())
                        .unwrap_or_default()
                ),
            ))
        }
        other => Err(ambiguous(
            &journal_path,
            &format!(
                "unknown journal state {other:?}; preserved: {}",
                source.display()
            ),
        )),
    }
}

/// A tmp sibling is complete only if every field written by Journal::write is
/// present, including the final newline. Journal::read accepts older journals
/// with missing optional fields, so it alone cannot detect a truncated write.
fn complete_journal_tmp(path: &Path) -> bool {
    let Ok(text) = std::fs::read_to_string(path) else {
        return false;
    };
    let keys = [
        "state",
        "source",
        "temp",
        "output",
        "backup",
        "source_sha256",
        "output_sha256",
        "zip_unix_time",
        "output_dev",
        "output_ino",
        "output_id_hi",
    ];
    if !text.ends_with('\n') || text.lines().count() != keys.len() {
        return false;
    }
    if !text
        .lines()
        .zip(keys)
        .all(|(line, key)| line.strip_prefix(key).is_some_and(|rest| rest.starts_with('=')))
    {
        return false;
    }
    Journal::read(path).is_ok()
}

/// Adopt a complete tmp sibling from an interrupted install (same lock held).
fn adopt_orphan_journal(source: &Path, journal_path: &Path) {
    let dir = dir_of(source);
    let source_name = source
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "archive.zip".to_string());
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let mut candidates: Vec<PathBuf> = entries
        .flatten()
        .map(|e| e.path())
        .filter(|p| {
            p.file_name()
                .map(|n| is_journal_tmp_name(&n.to_string_lossy(), &source_name))
                .unwrap_or(false)
        })
        .collect();
    candidates.sort();
    if candidates.len() == 1 {
        if complete_journal_tmp(&candidates[0]) {
            let _ = move_no_replace(&candidates[0], journal_path);
        } else {
            let _ = std::fs::remove_file(&candidates[0]);
        }
    }
}

fn recover_backed_up(
    journal: &Journal,
    journal_path: &Path,
    source: &Path,
    uses_recycle_bin: bool,
) -> Result<Recovery> {
    let Some(backup) = journal.backup.clone() else {
        return Err(ambiguous(
            journal_path,
            "backed-up journal has no backup path",
        ));
    };
    if !backup.exists() {
        // The backup was already disposed of before a crash that preceded
        // journal removal: if the verified output is in place, recovery is
        // already complete and only cleanup remains.
        if let Some(out) = &journal.output {
            if out.exists() && hash_matches(out, &journal.output_sha256) {
                finalize_output(out, journal.zip_unix_time)?;
                if let Some(t) = &journal.temp {
                    let _ = std::fs::remove_file(t);
                }
                journal.remove();
                return Ok(Recovery::Completed);
            }
        }
        return Err(ambiguous(
            journal_path,
            &format!(
                "backup {} is missing; preserved: {}",
                backup.display(),
                journal_path.display()
            ),
        ));
    }
    let output = journal.output.clone();
    let output_exists = output.as_ref().is_some_and(|o| o.exists());
    // Publish already happened (same-name flow): output and backup coexist,
    // both hash-verified -> disposal of the backup completes the commit.
    if output_exists {
        let out = output.clone().unwrap();
        if !paths_equal(&out, &backup)
            && hash_matches(&out, &journal.output_sha256)
            && hash_matches(&backup, &journal.source_sha256)
        {
            finalize_output(&out, journal.zip_unix_time)?;
            dispose_original(&backup, uses_recycle_bin)?;
            if let Some(t) = &journal.temp {
                let _ = std::fs::remove_file(t);
            }
            journal.remove();
            return Ok(Recovery::Completed);
        }
        return Err(ambiguous(
            journal_path,
            &format!(
                "output {} does not match the verified hash (or backup {} changed); preserved: {}, {}",
                out.display(),
                backup.display(),
                out.display(),
                backup.display()
            ),
        ));
    }
    if !hash_matches(&backup, &journal.source_sha256) {
        return Err(ambiguous(
            journal_path,
            &format!(
                "backup {} does not match the recorded source hash; preserved: {}",
                backup.display(),
                backup.display()
            ),
        ));
    }
    let temp_ok = journal
        .temp
        .as_ref()
        .is_some_and(|t| t.exists() && hash_matches(t, &journal.output_sha256));
    if temp_ok {
        let out = output.ok_or_else(|| ambiguous(journal_path, "no output path recorded"))?;
        let temp = journal.temp.clone().unwrap();
        try_publish(&temp, &out)
            .map_err(|e| anyhow!("recovery failed to publish {}: {e}", out.display()))?;
        finalize_output(&out, journal.zip_unix_time)?;
        dispose_original(&backup, uses_recycle_bin)?;
        journal.remove();
        return Ok(Recovery::Completed);
    }
    // Temp is missing or unverifiable: put the original back (no-replace).
    if source.exists() {
        return Err(ambiguous(
            journal_path,
            &format!(
                "source {} already exists and backup {} also exists; preserved: {}, {}",
                source.display(),
                backup.display(),
                source.display(),
                backup.display()
            ),
        ));
    }
    move_no_replace(&backup, source).with_context(|| {
        format!(
            "failed to restore {} to {}",
            backup.display(),
            source.display()
        )
    })?;
    if let Some(t) = &journal.temp {
        let _ = std::fs::remove_file(t);
    }
    journal.remove();
    Ok(Recovery::Restored)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn setup(dir: &Path, name: &str, content: &[u8]) -> PathBuf {
        let p = dir.join(name);
        let mut f = File::create(&p).unwrap();
        f.write_all(content).unwrap();
        f.sync_all().unwrap();
        p
    }

    fn write_journal(dir: &Path, j: &Journal) {
        // Journal::write derives the path from j.source; write directly.
        let path = journal_path_for(&j.source);
        let enc = |p: &Option<PathBuf>| {
            p.as_ref()
                .map(|p| hex_encode(&p.to_string_lossy()))
                .unwrap_or_default()
        };
        let text = format!(
            "state={}\nsource={}\ntemp={}\noutput={}\nbackup={}\nsource_sha256={}\noutput_sha256={}\nzip_unix_time={}\n",
            j.state,
            hex_encode(&j.source.to_string_lossy()),
            enc(&j.temp),
            enc(&j.output),
            enc(&j.backup),
            j.source_sha256,
            j.output_sha256,
            j.zip_unix_time,
        );
        std::fs::write(path.join(""), "").ok();
        std::fs::write(&path, text).unwrap();
        let _ = dir;
    }

    #[test]
    fn recovery_discards_truncated_orphan_and_adopts_complete_prepared_journal() {
        let dir = tempfile::tempdir().unwrap();
        let src = setup(dir.path(), "book.zip", b"original-bytes");
        let temp = setup(dir.path(), ".unify_zip-x.tmp", b"partial");
        let j = Journal {
            state: "Prepared".into(),
            source: src.clone(),
            temp: Some(temp.clone()),
            output: Some(src.clone()),
            backup: None,
            source_sha256: hash_file(&src).unwrap(),
            output_sha256: "0".repeat(64),
            zip_unix_time: 0,
            output_dev: 0,
            output_ino: 0,
            output_id_hi: 0,
        };
        j.write().unwrap();
        let journal_path = journal_path_for(&src);
        let bytes = std::fs::read(&journal_path).unwrap();
        std::fs::remove_file(&journal_path).unwrap();
        let orphan = dir.path().join("book.zip.unify_zip.journal.tmp-abcd");
        for end in 0..bytes.len() {
            std::fs::write(&orphan, &bytes[..end]).unwrap();
            assert_eq!(recover(&src, false).unwrap(), Recovery::None);
            assert!(!orphan.exists(), "truncated at {end}");
            assert_eq!(std::fs::read(&src).unwrap(), b"original-bytes");
            assert!(temp.exists());
        }
        std::fs::write(&orphan, &bytes).unwrap();
        assert_eq!(recover(&src, false).unwrap(), Recovery::Restored);
        assert_eq!(std::fs::read(&src).unwrap(), b"original-bytes");
        assert!(!temp.exists());
        assert!(!orphan.exists());
    }

    #[test]
    fn recovery_prepared_restores_and_cleans_temp() {
        let dir = tempfile::tempdir().unwrap();
        let src = setup(dir.path(), "book.zip", b"original-bytes");
        let temp = setup(dir.path(), ".unify_zip-x.tmp", b"partial");
        let j = Journal {
            state: "Prepared".into(),
            source: src.clone(),
            temp: Some(temp.clone()),
            output: Some(src.clone()),
            backup: Some(src.clone()),
            source_sha256: hash_file(&src).unwrap(),
            output_sha256: "0".repeat(64),
            zip_unix_time: 0,
            output_dev: 0,
            output_ino: 0,
            output_id_hi: 0,
        };
        write_journal(dir.path(), &j);
        assert_eq!(recover(&src, false).unwrap(), Recovery::Restored);
        assert!(src.exists());
        assert!(!temp.exists());
        assert!(!journal_path_for(&src).exists());
    }

    #[test]
    fn recovery_backed_up_without_valid_temp_restores_source() {
        let dir = tempfile::tempdir().unwrap();
        let src = setup(dir.path(), "book.zip", b"original-bytes");
        let sha = hash_file(&src).unwrap();
        let backup = dir.path().join(".book.zip.unify_zip-backup-1.bak");
        std::fs::rename(&src, &backup).unwrap();
        let j = Journal {
            state: "BackedUp".into(),
            source: src.clone(),
            temp: Some(dir.path().join(".unify_zip-y.tmp")),
            output: Some(src.clone()),
            backup: Some(backup.clone()),
            source_sha256: sha,
            output_sha256: "0".repeat(64),
            zip_unix_time: 0,
            output_dev: 0,
            output_ino: 0,
            output_id_hi: 0,
        };
        write_journal(dir.path(), &j);
        assert_eq!(recover(&src, false).unwrap(), Recovery::Restored);
        assert_eq!(std::fs::read(&src).unwrap(), b"original-bytes");
        assert!(!backup.exists());
    }

    #[test]
    fn recovery_backed_up_with_valid_temp_completes() {
        let dir = tempfile::tempdir().unwrap();
        let src = setup(dir.path(), "book.zip", b"original-bytes");
        let sha = hash_file(&src).unwrap();
        let backup = dir.path().join(".book.zip.unify_zip-backup-1.bak");
        let temp = setup(dir.path(), ".unify_zip-z.tmp", b"new-normalized-bytes");
        let out_sha = hash_file(&temp).unwrap();
        std::fs::rename(&src, &backup).unwrap();
        let j = Journal {
            state: "BackedUp".into(),
            source: src.clone(),
            temp: Some(temp.clone()),
            output: Some(src.clone()),
            backup: Some(backup.clone()),
            source_sha256: sha,
            output_sha256: out_sha,
            zip_unix_time: 0,
            output_dev: 0,
            output_ino: 0,
            output_id_hi: 0,
        };
        write_journal(dir.path(), &j);
        assert_eq!(recover(&src, false).unwrap(), Recovery::Completed);
        assert_eq!(std::fs::read(&src).unwrap(), b"new-normalized-bytes");
        assert!(!backup.exists());
        assert!(!temp.exists());
    }

    #[test]
    fn recovery_committed_disposes_backup() {
        let dir = tempfile::tempdir().unwrap();
        let src = setup(dir.path(), "book.zip", b"original-bytes");
        let sha = hash_file(&src).unwrap();
        let backup = dir.path().join(".book.zip.unify_zip-backup-1.bak");
        std::fs::rename(&src, &backup).unwrap();
        let out = setup(dir.path(), "book.zip", b"new-bytes");
        let out_sha = hash_file(&out).unwrap();
        let j = Journal {
            state: "Committed".into(),
            source: src.clone(),
            temp: Some(dir.path().join(".unify_zip-w.tmp")),
            output: Some(out.clone()),
            backup: Some(backup.clone()),
            source_sha256: sha,
            output_sha256: out_sha,
            zip_unix_time: 0,
            output_dev: 0,
            output_ino: 0,
            output_id_hi: 0,
        };
        write_journal(dir.path(), &j);
        assert_eq!(recover(&src, false).unwrap(), Recovery::Completed);
        assert!(!backup.exists());
        assert_eq!(std::fs::read(&out).unwrap(), b"new-bytes");
    }

    #[test]
    fn recovery_ambiguous_keeps_everything() {
        let dir = tempfile::tempdir().unwrap();
        let src = setup(dir.path(), "book.zip", b"original-bytes");
        let backup = setup(dir.path(), ".book.zip.unify_zip-backup-1.bak", b"other");
        let j = Journal {
            state: "BackedUp".into(),
            source: src.clone(),
            temp: None,
            output: Some(src.clone()),
            backup: Some(backup.clone()),
            source_sha256: hash_file(&src).unwrap(),
            output_sha256: "0".repeat(64),
            zip_unix_time: 0,
            output_dev: 0,
            output_ino: 0,
            output_id_hi: 0,
        };
        write_journal(dir.path(), &j);
        assert!(recover(&src, false).is_err());
        assert!(src.exists() && backup.exists());
        assert_eq!(std::fs::read(&src).unwrap(), b"original-bytes");
        assert_eq!(std::fs::read(&backup).unwrap(), b"other");
    }

    #[test]
    fn recovery_prepared_with_canonical_source_does_not_delete() {
        // Regression: an interrupted Prepared journal whose output path is
        // the source itself (same-name, byte-identical candidate) must be
        // treated as not-yet-published. The source is the only good copy.
        let dir = tempfile::tempdir().unwrap();
        let src = setup(dir.path(), "book.zip", b"canonical-bytes");
        let sha = hash_file(&src).unwrap();
        let temp = setup(dir.path(), ".unify_zip-q.tmp", b"canonical-bytes");
        let temp_sha = hash_file(&temp).unwrap();
        assert_eq!(sha, temp_sha);
        let j = Journal {
            state: "Prepared".into(),
            source: src.clone(),
            temp: Some(temp.clone()),
            output: Some(src.clone()),
            backup: Some(src.clone()),
            source_sha256: sha.clone(),
            output_sha256: sha,
            zip_unix_time: 0,
            output_dev: 0,
            output_ino: 0,
            output_id_hi: 0,
        };
        write_journal(dir.path(), &j);
        assert_eq!(recover(&src, false).unwrap(), Recovery::Restored);
        assert_eq!(std::fs::read(&src).unwrap(), b"canonical-bytes");
        assert!(!temp.exists());
        assert!(!journal_path_for(&src).exists());
    }

    #[test]
    fn recovery_backed_up_after_publish_completes() {
        // Crash after the new archive was published but before disposal:
        // output and backup coexist, both hash-verified -> complete.
        let dir = tempfile::tempdir().unwrap();
        let src = setup(dir.path(), "book.zip", b"original-bytes");
        let sha = hash_file(&src).unwrap();
        let backup = dir.path().join(".book.zip.unify_zip-backup-1.bak");
        let out = setup(dir.path(), "book.zip.new", b"placeholder");
        let _ = out;
        // Publish at the source path (same-name flow).
        std::fs::rename(&src, &backup).unwrap();
        let published = setup(dir.path(), "book.zip", b"new-bytes");
        let out_sha = hash_file(&published).unwrap();
        let j = Journal {
            state: "BackedUp".into(),
            source: src.clone(),
            temp: Some(dir.path().join(".unify_zip-w.tmp")),
            output: Some(published.clone()),
            backup: Some(backup.clone()),
            source_sha256: sha,
            output_sha256: out_sha,
            zip_unix_time: 0,
            output_dev: 0,
            output_ino: 0,
            output_id_hi: 0,
        };
        write_journal(dir.path(), &j);
        assert_eq!(recover(&src, false).unwrap(), Recovery::Completed);
        assert_eq!(std::fs::read(&published).unwrap(), b"new-bytes");
        assert!(!backup.exists());
        assert!(!journal_path_for(&src).exists());
    }

    #[test]
    fn recovery_prepared_case_spelling_does_not_complete() {
        // On a case-insensitive filesystem the journal's output spelling
        // (Book.zip) and the source spelling (Book.ZIP) are the same entry;
        // even lexically different spellings must never be treated as a
        // published different output from a Prepared journal.
        let dir = tempfile::tempdir().unwrap();
        let src = setup(dir.path(), "Book.ZIP", b"canonical-bytes");
        let sha = hash_file(&src).unwrap();
        let temp = setup(dir.path(), ".unify_zip-q.tmp", b"canonical-bytes");
        let j = Journal {
            state: "Prepared".into(),
            source: src.clone(),
            temp: Some(temp.clone()),
            output: Some(dir.path().join("Book.zip")),
            backup: Some(src.clone()),
            source_sha256: sha.clone(),
            output_sha256: sha,
            zip_unix_time: 0,
            output_dev: 0,
            output_ino: 0,
            output_id_hi: 0,
        };
        write_journal(dir.path(), &j);
        assert_eq!(recover(&src, false).unwrap(), Recovery::Restored);
        assert_eq!(std::fs::read(&src).unwrap(), b"canonical-bytes");
    }

    #[test]
    fn lock_is_exclusive() {
        let dir = tempfile::tempdir().unwrap();
        let src = setup(dir.path(), "book.zip", b"x");
        let first = LockGuard::acquire(&src).unwrap();
        assert!(LockGuard::acquire(&src).is_err());
        drop(first);
        assert!(LockGuard::acquire(&src).is_ok());
    }
}
