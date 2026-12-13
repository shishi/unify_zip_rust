use anyhow::{anyhow, Context, Result};
use sha2::{Digest, Sha256};
use std::fs::File;
use std::io::{Read, Write};
use std::path::Path;
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, System, ZipArchive, ZipWriter};

use crate::normalize::PlanEntry;

/// A DOS timestamp (ZIP native format, 2-second resolution, no time zone).
/// All conversions follow the fixed UTC convention required by the spec.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct DosDateTime {
    pub year: u16,
    pub month: u8,
    pub day: u8,
    pub hour: u8,
    pub minute: u8,
    pub second: u8,
}

fn month_from_number(n: u8) -> Option<time::Month> {
    use time::Month::*;
    match n {
        1 => Some(January),
        2 => Some(February),
        3 => Some(March),
        4 => Some(April),
        5 => Some(May),
        6 => Some(June),
        7 => Some(July),
        8 => Some(August),
        9 => Some(September),
        10 => Some(October),
        11 => Some(November),
        12 => Some(December),
        _ => None,
    }
}

pub const DOS_MIN: DosDateTime = DosDateTime {
    year: 1980,
    month: 1,
    day: 1,
    hour: 0,
    minute: 0,
    second: 0,
};
pub const DOS_MAX: DosDateTime = DosDateTime {
    year: 2107,
    month: 12,
    day: 31,
    hour: 23,
    minute: 59,
    second: 58,
};

impl DosDateTime {
    pub fn validate(&self) -> Result<()> {
        if self < &DOS_MIN || self > &DOS_MAX {
            return Err(anyhow!(
                "DOS timestamp out of range (1980-01-01 00:00:00 ..= 2107-12-31 23:59:58): {:04}-{:02}-{:02} {:02}:{:02}:{:02}",
                self.year, self.month, self.day, self.hour, self.minute, self.second
            ));
        }
        let month = month_from_number(self.month)
            .ok_or_else(|| anyhow!("invalid month: {}", self.month))?;
        time::Date::from_calendar_date(self.year as i32, month, self.day).map_err(|_| {
            anyhow!(
                "invalid calendar date: {:04}-{:02}-{:02}",
                self.year,
                self.month,
                self.day
            )
        })?;
        if self.hour > 23 || self.minute > 59 || self.second > 59 {
            return Err(anyhow!(
                "invalid time of day: {:02}:{:02}:{:02}",
                self.hour,
                self.minute,
                self.second
            ));
        }
        Ok(())
    }

    /// Parse the strict `YYYY/MM/DD HH:MM:SS` format used in the INI file.
    /// An odd second is rounded down to the previous even second (DOS resolution).
    pub fn parse_str(s: &str) -> Result<Self> {
        let b = s.as_bytes();
        let shape_ok = b.len() == 19
            && b[4] == b'/'
            && b[7] == b'/'
            && b[10] == b' '
            && b[13] == b':'
            && b[16] == b':'
            && b.iter()
                .enumerate()
                .all(|(i, c)| matches!(i, 4 | 7 | 10 | 13 | 16) || c.is_ascii_digit());
        if !shape_ok {
            return Err(anyhow!(
                "invalid timestamp format (expected YYYY/MM/DD HH:MM:SS): {s:?}"
            ));
        }
        let num = |range: std::ops::Range<usize>| -> u32 {
            s[range].parse().expect("digits checked above")
        };
        let mut dt = Self {
            year: num(0..4) as u16,
            month: num(5..7) as u8,
            day: num(8..10) as u8,
            hour: num(11..13) as u8,
            minute: num(14..16) as u8,
            second: num(17..19) as u8,
        };
        // Round odd seconds down before the range check so that
        // 2107-12-31 23:59:59 lands on the representable maximum 23:59:58.
        if dt.second % 2 == 1 && dt.second < 60 {
            dt.second -= 1;
        }
        dt.validate()?;
        Ok(dt)
    }

    pub fn from_zip(dt: zip::DateTime) -> Self {
        Self {
            year: dt.year(),
            month: dt.month(),
            day: dt.day(),
            hour: dt.hour(),
            minute: dt.minute(),
            second: dt.second(),
        }
    }

    pub fn to_zip(&self) -> zip::DateTime {
        zip::DateTime::from_date_and_time(
            self.year,
            self.month,
            self.day,
            self.hour,
            self.minute,
            self.second,
        )
        .expect("validated DOS timestamp")
    }

    /// DOS fields for a Unix timestamp, treating the fields as UTC.
    /// Odd seconds are rounded down to the DOS 2-second resolution.
    pub fn from_unix_seconds(secs: i64) -> Self {
        let dt = time::OffsetDateTime::from_unix_timestamp(secs)
            .expect("timestamp in DOS range")
            .to_utc();
        let (y, m, d) = dt.date().to_calendar_date();
        let mut second = dt.time().second();
        if second % 2 == 1 {
            second -= 1;
        }
        Self {
            year: y as u16,
            month: m as u8,
            day: d,
            hour: dt.time().hour(),
            minute: dt.time().minute(),
            second,
        }
    }

    /// Seconds since the Unix epoch, treating the DOS fields as UTC.
    pub fn to_unix_seconds(&self) -> i64 {
        let month = month_from_number(self.month).expect("validated month");
        let date = time::Date::from_calendar_date(self.year as i32, month, self.day)
            .expect("validated date");
        let time =
            time::Time::from_hms(self.hour, self.minute, self.second).expect("validated time");
        time::PrimitiveDateTime::new(date, time)
            .assume_utc()
            .unix_timestamp()
    }
}

impl std::fmt::Display for DosDateTime {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "{:04}-{:02}-{:02} {:02}:{:02}:{:02}",
            self.year, self.month, self.day, self.hour, self.minute, self.second
        )
    }
}

/// CRC-32 (IEEE) streaming hasher, implemented here to avoid an extra dependency.
#[derive(Clone)]
pub struct Crc32(u32);

const CRC_TABLE: [u32; 256] = {
    let mut table = [0u32; 256];
    let mut i = 0;
    while i < 256 {
        let mut c = i as u32;
        let mut k = 0;
        while k < 8 {
            c = if c & 1 != 0 {
                0xEDB88320 ^ (c >> 1)
            } else {
                c >> 1
            };
            k += 1;
        }
        table[i] = c;
        i += 1;
    }
    table
};

impl Default for Crc32 {
    fn default() -> Self {
        Self::new()
    }
}

impl Crc32 {
    pub fn new() -> Self {
        Self(0xFFFF_FFFF)
    }
    pub fn update(&mut self, data: &[u8]) {
        let mut c = self.0;
        for &b in data {
            c = CRC_TABLE[((c ^ b as u32) & 0xFF) as usize] ^ (c >> 8);
        }
        self.0 = c;
    }
    pub fn finish(&self) -> u32 {
        self.0 ^ 0xFFFF_FFFF
    }
}

pub fn crc32_of(data: &[u8]) -> u32 {
    let mut h = Crc32::new();
    h.update(data);
    h.finish()
}

/// CP437 decoding for bytes >= 0x80 (ASCII range is identity, matching the
/// `zip` crate's own CP437 handling).
const CP437_HIGH: [char; 128] = [
    '\u{00C7}', '\u{00FC}', '\u{00E9}', '\u{00E2}', '\u{00E4}', '\u{00E0}', '\u{00E5}', '\u{00E7}',
    '\u{00EA}', '\u{00EB}', '\u{00E8}', '\u{00EF}', '\u{00EE}', '\u{00EC}', '\u{00C4}', '\u{00C5}',
    '\u{00C9}', '\u{00E6}', '\u{00C6}', '\u{00F4}', '\u{00F6}', '\u{00F2}', '\u{00FB}', '\u{00F9}',
    '\u{00FF}', '\u{00D6}', '\u{00DC}', '\u{00A2}', '\u{00A3}', '\u{00A5}', '\u{20A7}', '\u{0192}',
    '\u{00E1}', '\u{00ED}', '\u{00F3}', '\u{00FA}', '\u{00F1}', '\u{00D1}', '\u{00AA}', '\u{00BA}',
    '\u{00BF}', '\u{2310}', '\u{00AC}', '\u{00BD}', '\u{00BC}', '\u{00A1}', '\u{00AB}', '\u{00BB}',
    '\u{2591}', '\u{2592}', '\u{2593}', '\u{2502}', '\u{2524}', '\u{2561}', '\u{2562}', '\u{2556}',
    '\u{2555}', '\u{2563}', '\u{2551}', '\u{2557}', '\u{255D}', '\u{255C}', '\u{255B}', '\u{2510}',
    '\u{2514}', '\u{2534}', '\u{252C}', '\u{251C}', '\u{2500}', '\u{253C}', '\u{255E}', '\u{255F}',
    '\u{255A}', '\u{2554}', '\u{2569}', '\u{2566}', '\u{2560}', '\u{2550}', '\u{256C}', '\u{2567}',
    '\u{2568}', '\u{2564}', '\u{2565}', '\u{2559}', '\u{2558}', '\u{2552}', '\u{2553}', '\u{256B}',
    '\u{256A}', '\u{2518}', '\u{250C}', '\u{2588}', '\u{2584}', '\u{258C}', '\u{2590}', '\u{2580}',
    '\u{03B1}', '\u{00DF}', '\u{0393}', '\u{03C0}', '\u{03A3}', '\u{03C3}', '\u{00B5}', '\u{03C4}',
    '\u{03A6}', '\u{0398}', '\u{03A9}', '\u{03B4}', '\u{221E}', '\u{03C6}', '\u{03B5}', '\u{2229}',
    '\u{2261}', '\u{00B1}', '\u{2265}', '\u{2264}', '\u{2320}', '\u{2321}', '\u{00F7}', '\u{2248}',
    '\u{00B0}', '\u{2219}', '\u{00B7}', '\u{221A}', '\u{207F}', '\u{00B2}', '\u{25A0}', '\u{00A0}',
];

fn decode_cp437(raw: &[u8]) -> String {
    raw.iter()
        .map(|&b| {
            if b < 0x80 {
                b as char
            } else {
                CP437_HIGH[(b - 0x80) as usize]
            }
        })
        .collect()
}

/// Decode an entry name per spec 4.1: a verifiable Unicode Path extra field
/// (CRC checked) wins; otherwise the UTF-8 flag decides between strict UTF-8
/// and CP437. Unflagged names that happen to be valid UTF-8 keep that reading
/// (the previous Rust implementation's behaviour). Backslashes are normalized
/// to `/` separators.
fn decode_name(raw: &[u8], flags: u16, extra: &[u8]) -> Result<String> {
    let utf8_flag = flags & 0x800 != 0;
    // A name declaring UTF-8 must actually be UTF-8, even when a Unicode
    // Path extra field could replace it (spec 4.1: no broken names).
    if utf8_flag && std::str::from_utf8(raw).is_err() {
        return Err(anyhow!("entry name declares UTF-8 but is not valid UTF-8"));
    }
    // Info-ZIP Unicode Path extra field (0x7075): version, CRC32 of the
    // primary name, then the UTF-8 name. Only a CRC-valid field is used.
    let mut pos = 0;
    while pos + 4 <= extra.len() {
        let id = u16::from_le_bytes(extra[pos..pos + 2].try_into().unwrap());
        let len = u16::from_le_bytes(extra[pos + 2..pos + 4].try_into().unwrap()) as usize;
        let data_start = pos + 4;
        let data_end = data_start + len;
        if data_end > extra.len() {
            break;
        }
        let data = &extra[data_start..data_end];
        if id == 0x7075 && data.len() >= 5 && data[0] == 1 {
            let expected_crc = u32::from_le_bytes(data[1..5].try_into().unwrap());
            if crc32_of(raw) == expected_crc {
                let text = std::str::from_utf8(&data[5..])
                    .map_err(|e| anyhow!("Unicode Path extra field is not valid UTF-8: {e}"))?;
                return Ok(text.replace('\\', "/"));
            }
            // CRC mismatch: not usable; fall through to the primary name.
        }
        pos = data_end;
    }
    let decoded = if utf8_flag {
        std::str::from_utf8(raw)
            .expect("validated above")
            .to_string()
    } else {
        // APPNOTE: without the EFS flag the primary name is CP437, even when
        // the bytes happen to also parse as UTF-8.
        decode_cp437(raw)
    };
    Ok(decoded.replace('\\', "/"))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EntryKind {
    File,
    Dir,
    Other,
}

/// Central-directory metadata for one source entry. Reading this never
/// decompresses entry data.
#[derive(Debug, Clone)]
pub struct SourceEntry {
    pub index: usize,
    /// Name with `\` normalized to `/`; directories keep a trailing `/`.
    pub name: String,
    pub kind: EntryKind,
    /// `None` when the stored DOS date is invalid.
    pub dos_time: Option<DosDateTime>,
    pub external_attributes: u32,
    pub system: System,
    pub unix_mode: Option<u32>,
    pub encrypted: bool,
    pub compression: CompressionMethod,
    pub crc32: u32,
    pub size: u64,
    pub compressed_size: u64,
}

fn classify(name: &str, system: System, external_attributes: u32) -> (EntryKind, Option<u32>) {
    let unix_mode = if system == System::Unix {
        let mode = external_attributes >> 16;
        if mode == 0 {
            None
        } else {
            Some(mode)
        }
    } else {
        None
    };
    let slash_dir = name.ends_with('/');
    if let Some(mode) = unix_mode {
        match mode & 0o170000 {
            // Symlink / special entries are rejected as a kind before the
            // slash heuristic, and a regular-file type contradicting a
            // directory name is a structural contradiction.
            0o120000 => return (EntryKind::Other, unix_mode),
            0o040000 => return (EntryKind::Dir, unix_mode),
            0o100000 => {
                return (
                    if slash_dir {
                        EntryKind::Other
                    } else {
                        EntryKind::File
                    },
                    unix_mode,
                )
            }
            0 => {}
            _ => return (EntryKind::Other, unix_mode),
        }
    }
    if slash_dir {
        return (EntryKind::Dir, unix_mode);
    }
    if system == System::Dos && external_attributes & 0x10 != 0 {
        return (EntryKind::Dir, unix_mode);
    }
    (EntryKind::File, unix_mode)
}

fn u16le(b: &[u8]) -> u16 {
    u16::from_le_bytes(b.try_into().unwrap())
}
fn u32le(b: &[u8]) -> u32 {
    u32::from_le_bytes(b.try_into().unwrap())
}
fn u64le(b: &[u8]) -> u64 {
    u64::from_le_bytes(b.try_into().unwrap())
}

fn dos_from_packed(date: u16, time: u16) -> Option<DosDateTime> {
    let dt = DosDateTime {
        year: 1980 + (date >> 9),
        month: ((date >> 5) & 0xF) as u8,
        day: (date & 0x1F) as u8,
        hour: (time >> 11) as u8,
        minute: ((time >> 5) & 0x3F) as u8,
        second: ((time & 0x1F) * 2) as u8,
    };
    dt.validate().ok().map(|()| dt)
}

/// ZIP64 extra field (0x0001) values in order for fields that are 0xFFFFFFFF.
fn zip64_values(extra: &[u8]) -> Vec<u64> {
    let mut pos = 0;
    while pos + 4 <= extra.len() {
        let id = u16le(&extra[pos..pos + 2]);
        let len = u16le(&extra[pos + 2..pos + 4]) as usize;
        let start = pos + 4;
        let end = start + len;
        if end > extra.len() {
            break;
        }
        if id == 0x0001 {
            let data = &extra[start..end];
            let mut values = Vec::with_capacity(data.len() / 8);
            for chunk in data.chunks(8) {
                if chunk.len() == 8 {
                    values.push(u64le(chunk));
                }
            }
            return values;
        }
        pos = end;
    }
    Vec::new()
}

/// Read all central-directory metadata with our own streaming parser.
///
/// The `zip` crate's `ZipArchive` keyed indexes collapse duplicate names
/// and refuse to even list encrypted entries, both of which this tool must
/// see (duplicates are an error; excluded encrypted entries are ignored).
/// Entry *data* is still decoded by the `zip` crate during streaming.
#[allow(deprecated)]
pub fn read_entries(path: &Path) -> Result<Vec<SourceEntry>> {
    use std::io::{Read as _, Seek, SeekFrom};
    let mut file = File::open(path)
        .with_context(|| format!("failed to open ZIP archive: {}", path.display()))?;
    let file_len = file
        .metadata()
        .with_context(|| format!("failed to stat {}", path.display()))?
        .len();
    let fail = |m: &str| anyhow!("invalid ZIP archive {}: {m}", path.display());
    if file_len < 22 {
        return Err(fail("file is too small to be a ZIP archive"));
    }
    // Locate the End Of Central Directory record in the tail.
    let tail_len = file_len.min(65_557) as usize;
    let mut tail = vec![0u8; tail_len];
    file.seek(SeekFrom::Start(file_len - tail_len as u64))?;
    file.read_exact(&mut tail)
        .map_err(|e| fail(&format!("cannot read archive tail: {e}")))?;
    let mut eocd: Option<usize> = None;
    let mut i = tail_len - 22;
    loop {
        if &tail[i..i + 4] == b"PK\x05\x06" {
            let comment_len = u16le(&tail[i + 20..i + 22]) as usize;
            if i + 22 + comment_len == tail_len {
                eocd = Some(i);
                break;
            }
        }
        if i == 0 {
            break;
        }
        i -= 1;
    }
    let eocd = eocd.ok_or_else(|| fail("could not find End Of Central Directory record"))?;
    let disk = u16le(&tail[eocd + 4..eocd + 6]);
    let cd_disk = u16le(&tail[eocd + 6..eocd + 8]);
    let mut count = u16le(&tail[eocd + 10..eocd + 12]) as u64;
    let mut cd_size = u32le(&tail[eocd + 12..eocd + 16]) as u64;
    let mut cd_offset = u32le(&tail[eocd + 16..eocd + 20]) as u64;
    if disk != 0 || cd_disk != 0 {
        return Err(fail("multi-disk archives are not supported"));
    }
    // ZIP64 is signalled by the locator record (20 bytes) immediately
    // before the EOCD record, at an absolute file position. A plain ZIP32
    // archive with exactly 65,535 entries has count 0xFFFF but no locator
    // and must be read literally.
    let eocd_abs = file_len - tail_len as u64 + eocd as u64;
    let has_locator = eocd_abs >= 20 && {
        let mut sig = [0u8; 4];
        file.seek(SeekFrom::Start(eocd_abs - 20)).is_ok()
            && file.read_exact(&mut sig).is_ok()
            && &sig == b"PK\x06\x07"
    };
    if has_locator {
        let mut loc = [0u8; 20];
        file.seek(SeekFrom::Start(eocd_abs - 20))?;
        file.read_exact(&mut loc)
            .map_err(|e| fail(&format!("cannot read ZIP64 locator: {e}")))?;
        let z64_offset = u64le(&loc[8..16]);
        let mut hdr = [0u8; 56];
        file.seek(SeekFrom::Start(z64_offset))?;
        file.read_exact(&mut hdr)
            .map_err(|e| fail(&format!("cannot read ZIP64 record: {e}")))?;
        if &hdr[0..4] != b"PK\x06\x06" {
            return Err(fail("missing ZIP64 End Of Central Directory record"));
        }
        count = u64le(&hdr[32..40]);
        cd_size = u64le(&hdr[40..48]);
        cd_offset = u64le(&hdr[48..56]);
    } else if cd_size == 0xFFFF_FFFF || cd_offset == 0xFFFF_FFFF {
        return Err(fail("ZIP64 sentinel values without a ZIP64 locator record"));
    }
    if cd_offset
        .checked_add(cd_size)
        .is_none_or(|end| end > file_len)
    {
        return Err(fail("central directory extends past end of file"));
    }
    file.seek(SeekFrom::Start(cd_offset))?;
    let mut remaining = cd_size;
    let mut entries = Vec::new();
    // (local_offset, raw_name, method, flags, compressed_size) per entry for
    // post-parse local-header validation.
    let mut locals: Vec<LocalEntryRef> = Vec::new();
    for index in 0..count {
        if remaining < 46 {
            return Err(fail("truncated central directory"));
        }
        let mut head = [0u8; 46];
        file.read_exact(&mut head)
            .map_err(|e| fail(&format!("truncated central directory entry {index}: {e}")))?;
        if &head[0..4] != b"PK\x01\x02" {
            return Err(fail(&format!(
                "bad central directory signature at entry {index}"
            )));
        }
        let made_by = u16le(&head[4..6]);
        let flags = u16le(&head[8..10]);
        let method = u16le(&head[10..12]);
        let dos_time_raw = u16le(&head[12..14]);
        let dos_date = u16le(&head[14..16]);
        let crc = u32le(&head[16..20]);
        let mut csize = u32le(&head[20..24]) as u64;
        let mut usize = u32le(&head[24..28]) as u64;
        let nlen = u16le(&head[28..30]) as usize;
        let elen = u16le(&head[30..32]) as usize;
        let clen = u16le(&head[32..34]) as usize;
        let local_offset = u32le(&head[42..46]) as u64;
        let external = u32le(&head[38..42]);
        let name_len_total = (nlen + elen + clen) as u64;
        if remaining < 46 + name_len_total {
            return Err(fail("truncated central directory variable fields"));
        }
        let mut name_raw = vec![0u8; nlen];
        file.read_exact(&mut name_raw)
            .map_err(|e| fail(&format!("truncated entry name {index}: {e}")))?;
        let mut extra = vec![0u8; elen];
        file.read_exact(&mut extra)
            .map_err(|e| fail(&format!("truncated entry extra {index}: {e}")))?;
        let mut comment = vec![0u8; clen];
        file.read_exact(&mut comment)
            .map_err(|e| fail(&format!("truncated entry comment {index}: {e}")))?;
        remaining -= 46 + name_len_total;

        // Descriptor width follows the *size* fields only; an offset-only
        // ZIP64 entry (streaming writers past 4 GiB) keeps 4-byte sizes.
        let sizes_were_zip64 = csize == 0xFFFF_FFFF || usize == 0xFFFF_FFFF;
        let values = zip64_values(&extra);
        let mut vi = 0;
        let take = |current: u64, sentinel: u64, vi: &mut usize| -> Result<u64> {
            if current == sentinel {
                let v = values
                    .get(*vi)
                    .copied()
                    .ok_or_else(|| anyhow!("missing ZIP64 extra field value for entry {index}"))?;
                *vi += 1;
                Ok(v)
            } else {
                Ok(current)
            }
        };
        usize = take(usize, 0xFFFF_FFFF, &mut vi)?;
        csize = take(csize, 0xFFFF_FFFF, &mut vi)?;
        let local_offset = take(local_offset, 0xFFFF_FFFF, &mut vi)?;

        let system = System::from((made_by >> 8) as u8);
        let name = decode_name(&name_raw, flags, &extra)?;
        let (kind, unix_mode) = classify(&name, system, external);
        locals.push(LocalEntryRef {
            offset: local_offset,
            raw_name: name_raw.clone(),
            method,
            flags,
            compressed_size: csize,
            sizes_zip64: sizes_were_zip64,
            crc32: crc,
            size: usize,
        });
        entries.push(SourceEntry {
            index: index as usize,
            name,
            kind,
            dos_time: dos_from_packed(dos_date, dos_time_raw),
            external_attributes: external,
            system,
            unix_mode,
            encrypted: flags & 0x0001 != 0,
            compression: match method {
                0 => CompressionMethod::Stored,
                8 => CompressionMethod::Deflated,
                other => CompressionMethod::Unsupported(other),
            },
            crc32: crc,
            size: usize,
            compressed_size: csize,
        });
    }
    if remaining != 0 {
        return Err(fail(&format!(
            "central directory has {remaining} unconsumed byte(s) after {count} declared entr(ies)"
        )));
    }
    validate_local_headers(&mut file, &locals, cd_offset)
        .map_err(|e| anyhow!("invalid ZIP archive {}: {e}", path.display()))?;
    Ok(entries)
}

struct LocalEntryRef {
    offset: u64,
    raw_name: Vec<u8>,
    method: u16,
    flags: u16,
    compressed_size: u64,
    sizes_zip64: bool,
    crc32: u32,
    size: u64,
}

/// Verify every local file header against its central record without
/// decompressing data: signature, name bytes, and compression method must
/// match, the header+data range must precede the central directory, and
/// ranges must not overlap. Structural corruption anywhere (including in
/// entries that will be excluded) is an error (spec 4.3).
fn validate_local_headers(file: &mut File, locals: &[LocalEntryRef], cd_offset: u64) -> Result<()> {
    use std::io::{Read as _, Seek, SeekFrom};
    let mut ranges: Vec<(u64, u64, usize)> = Vec::with_capacity(locals.len());
    for (i, entry_ref) in locals.iter().enumerate() {
        let (offset, raw_name, method, flags, csize, sizes_zip64) = (
            &entry_ref.offset,
            &entry_ref.raw_name,
            &entry_ref.method,
            &entry_ref.flags,
            &entry_ref.compressed_size,
            &entry_ref.sizes_zip64,
        );
        let _ = (entry_ref.crc32, entry_ref.size);
        if offset.checked_add(30).is_none_or(|v| v > cd_offset) {
            return Err(anyhow!(
                "entry {i} local header starts outside the data region"
            ));
        }
        file.seek(SeekFrom::Start(*offset))?;
        let mut head = [0u8; 30];
        file.read_exact(&mut head)
            .map_err(|e| anyhow!("entry {i} local header unreadable: {e}"))?;
        if &head[0..4] != b"PK\x03\x04" {
            return Err(anyhow!("entry {i} local header signature mismatch"));
        }
        let local_flags = u16le(&head[6..8]);
        let local_method = u16le(&head[8..10]);
        let local_sizes_zip64 =
            u32le(&head[18..22]) == 0xFFFF_FFFF || u32le(&head[22..26]) == 0xFFFF_FFFF;
        if local_method != *method {
            return Err(anyhow!(
                "entry {i} local/central compression method mismatch"
            ));
        }
        // Structural flags must agree between local and central headers:
        // encryption (0x0001), data descriptor (0x0008), UTF-8 (0x0800).
        if local_flags & 0x0809 != flags & 0x0809 {
            return Err(anyhow!(
                "entry {i} local/central structural flag mismatch (local {local_flags:#06x}, central {flags:#06x})"
            ));
        }
        let nlen = u16le(&head[26..28]) as usize;
        let elen = u16le(&head[28..30]) as usize;
        if nlen != raw_name.len() {
            return Err(anyhow!("entry {i} local/central name length mismatch"));
        }
        let mut local_name = vec![0u8; nlen];
        file.read_exact(&mut local_name)
            .map_err(|e| anyhow!("entry {i} local name unreadable: {e}"))?;
        if local_name != *raw_name {
            return Err(anyhow!("entry {i} local/central name mismatch"));
        }
        let header_len = 30u64 + nlen as u64 + elen as u64;
        let end = offset
            .checked_add(header_len)
            .and_then(|v| v.checked_add(*csize))
            .ok_or_else(|| anyhow!("entry {i} local range overflow"))?;
        if end > cd_offset {
            return Err(anyhow!(
                "entry {i} local data extends into the central directory"
            ));
        }
        // A data descriptor (flag bit 3) follows the data. Its width is
        // decided by the *size* fields (local or central ZIP64), never by
        // an offset-only ZIP64. The signature is ambiguous (a CRC can equal
        // the signature), so try all four shapes and keep the one whose
        // CRC/sizes match the central record.
        let mut range_end = end;
        if flags & 0x0008 != 0 {
            let eight = *sizes_zip64 || local_sizes_zip64;
            // All four shapes, hinted width first; content matching decides.
            let widths: [(bool, bool); 4] = [
                (true, eight),
                (true, !eight),
                (false, eight),
                (false, !eight),
            ];
            let mut matched: Option<u64> = None;
            for (with_sig, wide) in widths {
                let desc_len: u64 = match (with_sig, wide) {
                    (true, true) => 24,
                    (true, false) => 16,
                    (false, true) => 20,
                    (false, false) => 12,
                };
                let Some(candidate_end) = end.checked_add(desc_len) else {
                    continue;
                };
                if candidate_end > cd_offset {
                    continue;
                }
                file.seek(SeekFrom::Start(end))?;
                let mut desc = vec![0u8; desc_len as usize];
                if file.read_exact(&mut desc).is_err() {
                    continue;
                }
                if with_sig && &desc[0..4] != b"PK\x07\x08" {
                    continue;
                }
                let body = if with_sig { &desc[4..] } else { &desc[..] };
                let desc_crc = u32le(&body[0..4]);
                let (desc_csize, desc_usize) = if wide {
                    (u64le(&body[4..12]), u64le(&body[12..20]))
                } else {
                    (u32le(&body[4..8]) as u64, u32le(&body[8..12]) as u64)
                };
                if desc_crc == entry_ref.crc32
                    && desc_csize == *csize
                    && desc_usize == entry_ref.size
                {
                    matched = Some(candidate_end);
                    break;
                }
            }
            range_end = matched.ok_or_else(|| {
                anyhow!(
                    "entry {i} data descriptor is missing or does not match the central directory"
                )
            })?;
        }
        ranges.push((*offset, range_end, i));
    }
    ranges.sort();
    for w in ranges.windows(2) {
        if w[1].0 < w[0].1 {
            return Err(anyhow!(
                "entries {} and {} local data ranges overlap",
                w[0].2,
                w[1].2
            ));
        }
    }
    Ok(())
}

#[derive(Debug, Clone)]
pub struct WrittenEntry {
    pub source_index: Option<usize>,
    pub sha256: Option<[u8; 32]>,
    pub crc32: u32,
    pub size: u64,
}

pub fn sha256_hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

pub fn hash_file(path: &Path) -> Result<String> {
    let mut f = File::open(path)
        .with_context(|| format!("failed to open file for hashing: {}", path.display()))?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 64 * 1024];
    loop {
        let n = f
            .read(&mut buf)
            .context("failed reading file while hashing")?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(sha256_hex(&hasher.finalize()))
}

const BUFFER_SIZE: usize = 64 * 1024;

/// Stream every planned entry from the source archive into a new ZIP written
/// to `out_file` (already created exclusively by the caller). Each file is
/// decoded with a fixed-size buffer and re-encoded; hashes are computed on
/// the fly so memory use does not grow with entry size.
pub fn write_archive(
    out_file: File,
    source_path: &Path,
    entries: &[PlanEntry],
    compress_level: i8,
    mut progress: impl FnMut(usize, usize),
) -> Result<Vec<WrittenEntry>> {
    let source_file = File::open(source_path)
        .with_context(|| format!("failed to open source ZIP: {}", source_path.display()))?;
    let mut archive = ZipArchive::new(source_file).context("failed to re-open source ZIP")?;
    // Entries crossing the ZIP64 threshold must switch to ZIP64 rather than
    // fail; small entries stay in plain ZIP32 form (deterministic either way).
    let mut writer = ZipWriter::new(out_file).set_auto_large_file();

    let (method, level): (CompressionMethod, Option<i64>) = match compress_level {
        0 => (CompressionMethod::Stored, None),
        -1 => (CompressionMethod::Deflated, Some(6)),
        1..=9 => (CompressionMethod::Deflated, Some(i64::from(compress_level))),
        other => return Err(anyhow!("unsupported compression level: {other}")),
    };

    let mut written = Vec::with_capacity(entries.len());
    for (pos, entry) in entries.iter().enumerate() {
        let options = SimpleFileOptions::default()
            .compression_method(if entry.is_dir {
                CompressionMethod::Stored
            } else {
                method
            })
            .compression_level(if entry.is_dir { None } else { level })
            .last_modified_time(entry.dos_time.to_zip())
            .system(entry.system)
            .external_attributes(entry.external_attributes)
            .large_file(entry.expected_size >= 0xFFFF_FF00);

        if entry.is_dir {
            writer
                .add_directory(entry.output_name.clone(), options)
                .with_context(|| format!("failed to add directory {}", entry.output_name))?;
            written.push(WrittenEntry {
                source_index: None,
                sha256: None,
                crc32: 0,
                size: 0,
            });
        } else {
            let src_index = entry
                .source_index
                .expect("file plan entries carry a source index");
            writer
                .start_file(entry.output_name.clone(), options)
                .with_context(|| format!("failed to start entry {}", entry.output_name))?;
            let mut src = archive
                .by_index(src_index)
                .with_context(|| format!("failed to open source entry {src_index}"))?;
            let mut hasher = Sha256::new();
            let mut crc = Crc32::new();
            let mut total: u64 = 0;
            let mut buf = vec![0u8; BUFFER_SIZE];
            loop {
                let n = src.read(&mut buf).with_context(|| {
                    format!("failed to read source entry {}", entry.output_name)
                })?;
                if n == 0 {
                    break;
                }
                let chunk = &buf[..n];
                hasher.update(chunk);
                crc.update(chunk);
                total += n as u64;
                writer
                    .write_all(chunk)
                    .with_context(|| format!("failed to write entry {}", entry.output_name))?;
            }
            if crc.finish() != entry.expected_crc32 {
                return Err(anyhow!(
                    "CRC32 mismatch while reading {} (source entry {src_index})",
                    entry.output_name
                ));
            }
            if total != entry.expected_size {
                return Err(anyhow!(
                    "size mismatch while reading {}: expected {} bytes, got {total}",
                    entry.output_name,
                    entry.expected_size
                ));
            }
            // The zip crate verifies CRC on drop of the reader as well; consume fully.
            drop(src);
            written.push(WrittenEntry {
                source_index: Some(src_index),
                sha256: Some(hasher.finalize().into()),
                crc32: crc.finish(),
                size: total,
            });
        }
        progress(pos + 1, entries.len());
    }

    writer.finish().context("failed to finalize ZIP archive")?;
    Ok(written)
}

/// Re-open a freshly written ZIP and compare every entry (name, kind, time,
/// attributes, system, compression, size, CRC32, SHA-256) with the plan.
pub fn verify_archive(path: &Path, entries: &[PlanEntry], written: &[WrittenEntry]) -> Result<()> {
    let found = read_entries(path)?;
    if found.len() != entries.len() {
        return Err(anyhow!(
            "verification entry count mismatch: expected {}, found {}",
            entries.len(),
            found.len()
        ));
    }
    let file = File::open(path).context("failed to re-open written ZIP for verification")?;
    let mut archive = ZipArchive::new(file).context("failed to parse written ZIP")?;
    for (i, (expect, got)) in entries.iter().zip(found.iter()).enumerate() {
        let fail = |msg: &str| {
            anyhow!(
                "verification failed for entry {} ({}): {msg}",
                i,
                expect.output_name
            )
        };
        if got.name != expect.output_name {
            return Err(fail(&format!("name mismatch: found {:?}", got.name)));
        }
        let want_kind = if expect.is_dir {
            EntryKind::Dir
        } else {
            EntryKind::File
        };
        if got.kind != want_kind {
            return Err(fail("kind mismatch"));
        }
        if got.dos_time != Some(expect.dos_time) {
            return Err(fail(&format!(
                "timestamp mismatch: found {:?}, expected {}",
                got.dos_time, expect.dos_time
            )));
        }
        if got.external_attributes != expect.external_attributes {
            return Err(fail(&format!(
                "external attributes mismatch: found {:#010x}, expected {:#010x}",
                got.external_attributes, expect.external_attributes
            )));
        }
        if got.system != expect.system {
            return Err(fail("creator system mismatch"));
        }
        if expect.is_dir {
            if got.compression != CompressionMethod::Stored
                || got.size != 0
                || got.compressed_size != 0
                || got.crc32 != 0
            {
                return Err(fail(
                    "directory must be Stored with size 0, compressed size 0, CRC32 0",
                ));
            }
            continue;
        }
        if got.compression != expect.compression {
            return Err(fail("compression method mismatch"));
        }
        if got.size != expect.expected_size || got.crc32 != expect.expected_crc32 {
            return Err(fail("size/CRC32 mismatch with plan"));
        }
        let w = &written[i];
        if w.crc32 != got.crc32 || w.size != got.size {
            return Err(fail("size/CRC32 mismatch with written stream"));
        }
        // Stream the written entry and compare its SHA-256 with the source hash.
        let mut f = archive
            .by_index(i)
            .map_err(|e| fail(&format!("cannot open written entry: {e}")))?;
        let mut hasher = Sha256::new();
        let mut crc = Crc32::new();
        let mut total: u64 = 0;
        let mut buf = [0u8; BUFFER_SIZE];
        loop {
            let n = f
                .read(&mut buf)
                .map_err(|e| fail(&format!("cannot read written entry: {e}")))?;
            if n == 0 {
                break;
            }
            hasher.update(&buf[..n]);
            crc.update(&buf[..n]);
            total += n as u64;
        }
        if crc.finish() != got.crc32 {
            return Err(fail("CRC32 mismatch on re-read"));
        }
        if Some(hasher.finalize().into()) != w.sha256 {
            return Err(fail(
                "SHA-256 mismatch between source stream and written ZIP",
            ));
        }
        if total != got.size {
            return Err(fail("size mismatch on re-read"));
        }
        drop(f);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(target_os = "linux")]
    use crate::normalize::PlanEntry;
    #[cfg(target_os = "linux")]
    use std::io::Write;

    #[test]
    fn crc32_known_vector() {
        // IEEE CRC-32 of "123456789" is the standard check value 0xCBF43926.
        assert_eq!(crc32_of(b"123456789"), 0xCBF4_3926);
        assert_eq!(crc32_of(b""), 0);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn write_to_full_device_fails() {
        // Disk-full injection at the write boundary (T21): writing the
        // candidate to /dev/full must error, never report success.
        let dir = tempfile::tempdir().unwrap();
        let src_path = dir.path().join("src.zip");
        {
            let f = File::create(&src_path).unwrap();
            let mut w = zip::ZipWriter::new(f);
            let opts = zip::write::SimpleFileOptions::default()
                .compression_method(CompressionMethod::Stored)
                .last_modified_time(DOS_MIN.to_zip())
                .system(System::Unix)
                .external_attributes(0o100644 << 16);
            w.start_file("a.txt", opts).unwrap();
            w.write_all(b"hello").unwrap();
            w.finish().unwrap();
        }
        let src = read_entries(&src_path).unwrap();
        let plan = vec![PlanEntry {
            output_name: "a.txt".to_string(),
            is_dir: false,
            source_index: Some(0),
            dos_time: DOS_MIN,
            external_attributes: src[0].external_attributes,
            system: src[0].system,
            compression: CompressionMethod::Stored,
            expected_crc32: src[0].crc32,
            expected_size: src[0].size,
        }];
        let full = File::create("/dev/full").unwrap();
        let result = write_archive(full, &src_path, &plan, 0, |_, _| {});
        assert!(result.is_err(), "ENOSPC on /dev/full must propagate");
    }
}
