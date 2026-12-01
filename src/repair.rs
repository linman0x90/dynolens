//! Diagnose and repair Haltech logs so Haltech NSP can open them again.
//!
//! NSP's log reader (NSP.dll a.aC.A(ref uint, bool), RVA 0x6a1f4) stops with "Packet read error"
//! when, among other things, a data record's timestamp is lower than the one before it (across all
//! logging groups) or a data record doesn't match its group's channel list. ECU-stored logs stamp
//! their slower logging groups with a fixed 0x4B851EB8 ms offset, so time keeps jumping back and NSP
//! refuses them. Repair removes that offset and, when the ECU clock wasn't set (header date
//! 0000-00-00), fills the header date from the file name. Nothing else is changed.

use crate::crypto;
use crate::hlg::{self, SLOW_GROUP_CLOCK_OFFSET_MS};
use chrono::{Datelike, NaiveDateTime, Timelike};
use std::io::{Cursor, Write};
use std::path::Path;

#[derive(Clone, Debug, Default, serde::Serialize)]
pub struct Diagnosis {
    pub data_records: usize,
    /// Data records carrying the slow-group clock offset.
    pub slow_clock_records: usize,
    /// Times a data record's timestamp is lower than the previous one (what NSP trips on).
    pub backwards: usize,
    /// The same count once the slow-group offset is removed.
    pub backwards_after_fix: usize,
    pub headers: usize,
    /// Header records whose date is not a real date (ECU clock not set).
    pub headers_without_date: usize,
    /// Data records whose length doesn't match their group's channel list.
    pub length_mismatch: usize,
    /// Data records for a group whose channel list never appeared.
    pub missing_list: usize,
    /// The record stream ended in a damaged record.
    pub truncated: bool,
}

impl Diagnosis {
    pub fn empty(&self) -> bool {
        self.data_records == 0
    }
    /// Would Haltech NSP open this log?
    pub fn nsp_readable(&self) -> bool {
        !self.empty() && self.backwards == 0 && self.length_mismatch == 0 && self.missing_list == 0
    }
    /// Can `repair` make NSP open it?
    pub fn repair_fixes_nsp(&self) -> bool {
        !self.nsp_readable()
            && !self.empty()
            && self.backwards_after_fix == 0
            && self.length_mismatch == 0
            && self.missing_list == 0
    }
    pub fn summary(&self) -> String {
        if self.empty() {
            return "No recorded data (empty ECU log memory).".into();
        }
        let mut parts = Vec::new();
        if self.slow_clock_records > 0 {
            parts.push(format!(
                "{} records in the slower channel groups carry a {:.1}-day clock offset, so time jumps backwards {} times",
                self.slow_clock_records,
                SLOW_GROUP_CLOCK_OFFSET_MS as f64 / 86_400_000.0,
                self.backwards
            ));
        } else if self.backwards > 0 {
            parts.push(format!("time jumps backwards {} times", self.backwards));
        }
        if self.length_mismatch > 0 {
            parts.push(format!("{} records don't match their channel list", self.length_mismatch));
        }
        if self.missing_list > 0 {
            parts.push(format!("{} records belong to an unknown channel group", self.missing_list));
        }
        if self.headers_without_date > 0 {
            parts.push(format!("{} of {} headers have no date (ECU clock not set)", self.headers_without_date, self.headers));
        }
        if self.truncated {
            parts.push("the file ends part-way through a record".into());
        }
        if parts.is_empty() {
            "No problems found.".into()
        } else {
            let mut s = parts.join("; ");
            s.push('.');
            s[..1].to_uppercase() + &s[1..]
        }
    }
}

fn be_u32(b: &[u8]) -> u32 {
    u32::from_be_bytes([b[0], b[1], b[2], b[3]])
}

struct Rec {
    start: usize,
    len: usize,
    t: u8,
    group: usize,
    body: usize,
}

/// Walk the records with NSP's stop rule.
fn records(d: &[u8]) -> (Vec<Rec>, bool) {
    let mut out = Vec::new();
    let mut i = 0;
    while i < d.len() {
        let t = d[i];
        if t == 0xFF {
            i += 1;
            continue;
        }
        if i + 5 > d.len() {
            return (out, true);
        }
        let len = be_u32(&d[i + 1..]) as usize;
        if len < 5 || len == u32::MAX as usize || (len > 131_072 && t != 2 && t & 0x0F != 9 && t != 13) || i + len > d.len() {
            return (out, true);
        }
        let wide = (t == 11 || t == 12 || t == 13) && len >= 7;
        let (group, body) = if wide { (u16::from_be_bytes([d[i + 5], d[i + 6]]) as usize, 7) } else { ((t >> 4) as usize, 5) };
        out.push(Rec { start: i, len, t, group, body });
        i += len;
    }
    (out, false)
}

fn kind(t: u8) -> u8 {
    match t {
        11 => 6,
        12 => 7,
        13 => 9,
        _ => t & 0x0F,
    }
}

fn header_date_valid(r: &[u8]) -> bool {
    if r.len() < 57 {
        return false;
    }
    let year = ((r[53] as u16) << 8) | r[54] as u16;
    (1..=9999).contains(&year) && (1..=12).contains(&r[55]) && (1..=31).contains(&r[56]) && r[49] <= 23 && r[50] <= 59 && r[51] <= 59
}

pub fn diagnose(d: &[u8]) -> Diagnosis {
    let (recs, truncated) = records(d);
    let mut dg = Diagnosis { truncated, ..Default::default() };
    let mut lists: Vec<Option<usize>> = Vec::new();
    let (mut last, mut last_fixed): (Option<u32>, Option<u32>) = (None, None);
    for r in &recs {
        let rec = &d[r.start..r.start + r.len];
        match kind(r.t) {
            1 if r.t == 1 => {
                dg.headers += 1;
                if !header_date_valid(rec) {
                    dg.headers_without_date += 1;
                }
            }
            6 => {
                while lists.len() <= r.group {
                    lists.push(None);
                }
                if lists[r.group].is_none() {
                    lists[r.group] = Some((r.len - r.body) / 2);
                }
            }
            7 => {
                if r.len < r.body + 4 {
                    dg.length_mismatch += 1;
                    continue;
                }
                dg.data_records += 1;
                let ms = be_u32(&rec[r.body..]);
                if ms >= SLOW_GROUP_CLOCK_OFFSET_MS {
                    dg.slow_clock_records += 1;
                }
                let fixed = hlg::fix_slow_clock(ms);
                if last.map(|l| ms < l).unwrap_or(false) {
                    dg.backwards += 1;
                }
                if last_fixed.map(|l| fixed < l).unwrap_or(false) {
                    dg.backwards_after_fix += 1;
                }
                last = Some(ms);
                last_fixed = Some(fixed);
                match lists.get(r.group).copied().flatten() {
                    None => dg.missing_list += 1,
                    Some(n) => {
                        if r.len != r.body + 4 + 4 * n {
                            dg.length_mismatch += 1;
                        }
                    }
                }
            }
            _ => {}
        }
    }
    dg
}

#[derive(Clone, Debug, Default, serde::Serialize)]
pub struct RepairStats {
    pub timestamps_fixed: usize,
    pub header_dates_filled: usize,
}

/// Fix the record stream in a copy of the bytes.
pub fn repair_bytes(d: &[u8], date: Option<NaiveDateTime>) -> (Vec<u8>, RepairStats) {
    let mut out = d.to_vec();
    let mut st = RepairStats::default();
    let (recs, _) = records(d);
    for r in &recs {
        match kind(r.t) {
            7 if r.len >= r.body + 4 => {
                let at = r.start + r.body;
                let ms = be_u32(&out[at..]);
                if ms >= SLOW_GROUP_CLOCK_OFFSET_MS {
                    out[at..at + 4].copy_from_slice(&(ms - SLOW_GROUP_CLOCK_OFFSET_MS).to_be_bytes());
                    st.timestamps_fixed += 1;
                }
            }
            1 if r.t == 1 && r.len >= 57 => {
                let rec = &out[r.start..r.start + r.len];
                if !header_date_valid(rec) {
                    if let Some(dt) = date {
                        let b = r.start;
                        out[b + 49] = dt.hour() as u8;
                        out[b + 50] = dt.minute() as u8;
                        out[b + 51] = dt.second() as u8;
                        let y = dt.year() as u16;
                        out[b + 53] = (y >> 8) as u8;
                        out[b + 54] = (y & 0xFF) as u8;
                        out[b + 55] = dt.month() as u8;
                        out[b + 56] = dt.day() as u8;
                        st.header_dates_filled += 1;
                    }
                }
            }
            _ => {}
        }
    }
    (out, st)
}

#[derive(Clone, Debug, serde::Serialize)]
pub struct RepairReport {
    pub file: String,
    pub written: String,
    pub backup: Option<String>,
    pub before: Diagnosis,
    pub after: Diagnosis,
    pub stats: RepairStats,
}

/// Build the repaired .hlgzip bytes for a file (same entries and names as NSP writes: tune first,
/// then the log; zip; HEPS encryption with NSP's IV).
fn repaired_container(src: &Path) -> Result<(Vec<u8>, Diagnosis, Diagnosis, RepairStats), String> {
    let u = hlg::unpack(src)?;
    let before = diagnose(&u.hlg);
    if before.empty() {
        return Err("The log holds no recorded data; there is nothing to repair.".into());
    }
    let name = src.file_name().map(|s| s.to_string_lossy().to_string()).unwrap_or_default();
    let date = crate::workspace::parse_name(&name).date;
    let (fixed, stats) = repair_bytes(&u.hlg, date);
    let after = diagnose(&fixed);
    if stats.timestamps_fixed == 0 && stats.header_dates_filled == 0 {
        return Err("Nothing to repair in this log.".into());
    }
    let is_container = src.extension().map(|e| e.eq_ignore_ascii_case("hlgzip")).unwrap_or(false);
    if !is_container {
        return Ok((fixed, before, after, stats));
    }
    let mut zip = zip::ZipWriter::new(Cursor::new(Vec::new()));
    let opts = zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Deflated);
    if let Some((map_name, map_bytes)) = &u.map {
        zip.start_file(map_name.as_str(), opts).map_err(|e| e.to_string())?;
        zip.write_all(map_bytes).map_err(|e| e.to_string())?;
    }
    let hlg_name = if u.hlg_name.is_empty() { "Log.hlg".to_string() } else { u.hlg_name.clone() };
    zip.start_file(hlg_name.as_str(), opts).map_err(|e| e.to_string())?;
    zip.write_all(&fixed).map_err(|e| e.to_string())?;
    let plain = zip.finish().map_err(|e| e.to_string())?.into_inner();
    let out = crypto::heps_encrypt(&plain, &crypto::log_password());
    Ok((out, before, after, stats))
}

/// Check the written file decrypts and reads back the same way.
fn verify(path: &Path, expect: &Diagnosis) -> Result<(), String> {
    let u = hlg::unpack(path)?;
    let d = diagnose(&u.hlg);
    if d.data_records != expect.data_records || d.backwards != expect.backwards {
        return Err("The repaired file did not read back the same; nothing was replaced.".into());
    }
    Ok(())
}

/// Write a repaired copy to `dst` (must not be the source). If `dst` already exists it is backed up
/// first (see backup.rs).
pub fn repair_to(src: &Path, dst: &Path) -> Result<RepairReport, String> {
    if src == dst {
        return Err("Choose a different file name for the repaired copy.".into());
    }
    let (bytes, before, after, stats) = repaired_container(src)?;
    let root = dst.parent().unwrap_or(Path::new(".")).to_path_buf();
    let guard = crate::backup::protect(dst, &root, "overwrite with repaired copy")?;
    std::fs::write(dst, &bytes).map_err(|e| format!("Could not write {}: {e}", dst.display()))?;
    verify(dst, &after)?;
    if let Some(g) = &guard {
        crate::backup::mark_modified(g, dst, "overwritten with repaired copy")?;
    }
    Ok(RepairReport {
        file: src.to_string_lossy().to_string(),
        written: dst.to_string_lossy().to_string(),
        backup: guard.map(|g| g.backup_path.to_string_lossy().to_string()),
        before,
        after,
        stats,
    })
}

pub use crate::backup::BACKUP_FOLDER;

/// Repair a file where it is. Before anything is written, a verified backup of the file's current
/// content must exist in `<root>/DynoLens backup/` (an earlier one is reused when its checksum still
/// matches); the repaired file is checked before it replaces the original, and the modified time is kept.
pub fn repair_in_place(src: &Path, root: &Path) -> Result<RepairReport, String> {
    let (bytes, before, after, stats) = repaired_container(src)?;
    let guard = crate::backup::protect(src, root, "repair")?.ok_or("The file to repair doesn't exist.")?;
    let modified = std::fs::metadata(src).and_then(|m| m.modified()).ok();
    let tmp = src.with_extension("dynolens-tmp");
    std::fs::write(&tmp, &bytes).map_err(|e| format!("Could not write the repaired file: {e}"))?;
    if let Err(e) = verify(&tmp, &after) {
        let _ = std::fs::remove_file(&tmp);
        return Err(e);
    }
    std::fs::rename(&tmp, src).map_err(|e| format!("Could not replace {}: {e}", src.display()))?;
    if let Some(m) = modified {
        if let Ok(f) = std::fs::File::options().write(true).open(src) {
            let _ = f.set_modified(m);
        }
    }
    crate::backup::mark_modified(&guard, src, "repaired")?;
    Ok(RepairReport {
        file: src.to_string_lossy().to_string(),
        written: src.to_string_lossy().to_string(),
        backup: Some(guard.backup_path.to_string_lossy().to_string()),
        before,
        after,
        stats,
    })
}
