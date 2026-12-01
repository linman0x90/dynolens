//! A folder of logs: find them, read date and log number from their names, filter them.

use chrono::{NaiveDate, NaiveDateTime, NaiveTime};
use regex::Regex;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

#[derive(Clone, Debug, serde::Serialize)]
pub struct LogFile {
    pub path: PathBuf,
    /// Path relative to the chosen folder.
    pub rel: String,
    pub name: String,
    /// Date and time from the file name (NSP names logs by when they were recorded or downloaded).
    pub date: Option<NaiveDateTime>,
    /// ECU log number ("…_Log432", or the first of "…_Logs429to440").
    pub log_number: Option<u32>,
    /// Last number of a "Logs429to440" range.
    pub log_number_end: Option<u32>,
    /// "ECU log", "PC log", "Auto log" or "Log".
    pub kind: &'static str,
    pub bytes: u64,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct NameInfo {
    pub date: Option<NaiveDateTime>,
    pub log_number: Option<u32>,
    pub log_number_end: Option<u32>,
    pub kind: &'static str,
}

fn re_date() -> &'static Regex {
    static R: OnceLock<Regex> = OnceLock::new();
    R.get_or_init(|| Regex::new(r"(\d{1,4})-(\d{2})-(\d{2})_(\d{2})(\d{2})(am|pm)").unwrap())
}

fn re_range() -> &'static Regex {
    static R: OnceLock<Regex> = OnceLock::new();
    R.get_or_init(|| Regex::new(r"Logs(\d+)to(\d+)").unwrap())
}

fn re_number() -> &'static Regex {
    static R: OnceLock<Regex> = OnceLock::new();
    R.get_or_init(|| Regex::new(r"(?:^|_)Log(\d+)").unwrap())
}

/// Read date, log number and kind from a log's file name, e.g. `2026-10-06_0500pm_Log432.hlgzip`,
/// `PCLog_2026-10-03_1020am.hlgzip`, `AutoLog_…`, `Log385_partial.hlgzip`, `…_Logs429to440.hlgzip`.
pub fn parse_name(name: &str) -> NameInfo {
    let mut info = NameInfo { kind: "Log", ..Default::default() };
    if let Some(c) = re_date().captures(name) {
        let n = |i: usize| c[i].parse::<u32>().unwrap_or(0);
        let (y, mo, d, h, mi) = (n(1) as i32, n(2), n(3), n(4), n(5));
        let pm = &c[6] == "pm";
        let h24 = match (h % 12, pm) {
            (h, true) => h + 12,
            (h, false) => h,
        };
        if y >= 1990 {
            if let (Some(date), Some(time)) = (NaiveDate::from_ymd_opt(y, mo, d), NaiveTime::from_hms_opt(h24, mi, 0)) {
                info.date = Some(date.and_time(time));
            }
        }
    }
    if let Some(c) = re_range().captures(name) {
        info.log_number = c[1].parse().ok();
        info.log_number_end = c[2].parse().ok();
    } else if let Some(c) = re_number().captures(name) {
        info.log_number = c[1].parse().ok();
    }
    info.kind = if name.starts_with("PCLog") {
        "PC log"
    } else if name.starts_with("AutoLog") {
        "Auto log"
    } else if info.log_number.is_some() {
        "ECU log"
    } else {
        "Log"
    };
    info
}

/// Every .hlgzip / .hlg in a folder (and its sub-folders when `recursive`), oldest first.
/// The repair backup folder is skipped.
pub fn scan(folder: &Path, recursive: bool) -> Vec<LogFile> {
    let mut out = Vec::new();
    let mut stack = vec![folder.to_path_buf()];
    while let Some(d) = stack.pop() {
        let Ok(rd) = std::fs::read_dir(&d) else { continue };
        for e in rd.flatten() {
            let p = e.path();
            if p.is_dir() {
                let skip = p.file_name().map(|n| n == crate::repair::BACKUP_FOLDER).unwrap_or(false);
                if recursive && !skip {
                    stack.push(p);
                }
                continue;
            }
            let ext_ok = p.extension().map(|x| x.eq_ignore_ascii_case("hlgzip") || x.eq_ignore_ascii_case("hlg")).unwrap_or(false);
            if !ext_ok {
                continue;
            }
            let name = p.file_name().map(|s| s.to_string_lossy().to_string()).unwrap_or_default();
            let info = parse_name(&name);
            out.push(LogFile {
                rel: p.strip_prefix(folder).map(|r| r.to_string_lossy().to_string()).unwrap_or_else(|_| name.clone()),
                bytes: e.metadata().map(|m| m.len()).unwrap_or(0),
                path: p,
                name,
                date: info.date,
                log_number: info.log_number,
                log_number_end: info.log_number_end,
                kind: info.kind,
            });
        }
    }
    out.sort_by(|a, b| a.date.cmp(&b.date).then(a.log_number.cmp(&b.log_number)).then(a.name.cmp(&b.name)));
    out
}

#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub enum Filter {
    All,
    /// Logs dated on or after this day.
    FromDate(NaiveDate),
    /// ECU logs numbered at or above this (logs without a number are left out).
    FromLogNumber(u32),
}

impl Default for Filter {
    fn default() -> Self {
        Filter::All
    }
}

impl Filter {
    pub fn keeps(&self, f: &LogFile) -> bool {
        match self {
            Filter::All => true,
            Filter::FromDate(d) => f.date.map(|x| x.date() >= *d).unwrap_or(false),
            Filter::FromLogNumber(n) => f.log_number_end.or(f.log_number).map(|x| x >= *n).unwrap_or(false),
        }
    }
    pub fn describe(&self) -> String {
        match self {
            Filter::All => "all logs".into(),
            Filter::FromDate(d) => format!("logs from {d} on"),
            Filter::FromLogNumber(n) => format!("logs numbered {n} and up"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn names() {
        let a = parse_name("2026-10-06_0500pm_Log432.hlgzip");
        assert_eq!(a.log_number, Some(432));
        assert_eq!(a.date.unwrap().to_string(), "2026-10-06 17:00:00");
        assert_eq!(a.kind, "ECU log");
        let b = parse_name("PCLog_2026-10-03_1020am.hlgzip");
        assert_eq!(b.log_number, None);
        assert_eq!(b.kind, "PC log");
        assert_eq!(b.date.unwrap().to_string(), "2026-10-03 10:20:00");
        let c = parse_name("2026-11-01_0207pm_Logs429to440.hlgzip");
        assert_eq!((c.log_number, c.log_number_end), (Some(429), Some(440)));
        assert_eq!(parse_name("Log385_partial.hlgzip").log_number, Some(385));
        assert_eq!(parse_name("1-01-01_0000am_Log69_corrupt.hlgzip").date, None);
        assert_eq!(parse_name("2026-10-02_1200am_Log1.hlgzip").date.unwrap().to_string(), "2026-10-02 00:00:00");
    }
}
