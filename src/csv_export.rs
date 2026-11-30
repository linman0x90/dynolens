//! Export a log as CSV in the layout Haltech NSP writes (MECHANICS.md, section 8).
//! Behaviour follows NSP.dll `B.Be.B(object, DoWorkEventArgs)` "CreateLegacyVersionOfLogFile"
//! (RVA 0xdae58), with two deliberate differences: ECU-stored logs' group clocks are lined up the way
//! the viewer does (NSP stops at the first backwards timestamp), and the final sample row is written
//! (NSP drops it).

use crate::hlg;
use crate::units::unit_type_name;
use chrono::{Duration, Local, NaiveDate, NaiveDateTime};
use std::io::{BufWriter, Write};
use std::path::Path;

pub struct ExportSummary {
    pub rows: usize,
    pub channels: usize,
    pub note: Option<String>,
}

fn be_u32(b: &[u8]) -> u32 {
    u32::from_be_bytes([b[0], b[1], b[2], b[3]])
}

/// NSP's fallback date when a header date is invalid.
fn fallback_date() -> NaiveDateTime {
    NaiveDate::from_ymd_opt(1980, 1, 1).unwrap().and_hms_opt(1, 0, 0).unwrap()
}

struct Header {
    date: NaiveDateTime,
    source: u8,
    number: u32,
}

fn parse_header(rec: &[u8]) -> Header {
    let get = |i: usize| rec.get(i).copied().unwrap_or(0);
    let year = ((get(53) as i32) << 8) | get(54) as i32;
    let (mo, day, h, m, s) = (get(55) as u32, get(56) as u32, get(49) as u32, get(50) as u32, get(51) as u32);
    let date = if (1..=9999).contains(&year) && (1..=12).contains(&mo) && (1..=31).contains(&day) && h <= 23 && m <= 59 && s <= 59 {
        NaiveDate::from_ymd_opt(year, mo, day).and_then(|d| d.and_hms_opt(h, m, s)).unwrap_or_else(fallback_date)
    } else {
        fallback_date()
    };
    let number = if rec.len() >= 61 { be_u32(&rec[57..61]) } else { 0 };
    Header { date, source: get(65), number }
}

struct Rec<'a> {
    t: u8,
    group: usize,
    body: usize,
    bytes: &'a [u8],
}

/// Walk records with NSP's stop rule; 0x0B/0x0C/0x0D carry a 16-bit group number.
fn records(d: &[u8]) -> Vec<Rec<'_>> {
    let mut out = Vec::new();
    let mut i = 0;
    while i < d.len() {
        let t = d[i];
        if t == 0xFF {
            i += 1;
            continue;
        }
        if i + 5 > d.len() {
            break;
        }
        let len = be_u32(&d[i + 1..]) as usize;
        if len == 0 || len < 5 || len == u32::MAX as usize || (len > 131_072 && t != 2 && t & 0x0F != 9 && t != 13) || i + len > d.len() {
            break;
        }
        let rec = &d[i..i + len];
        let wide = (t == 11 || t == 12 || t == 13) && len >= 7;
        let (group, body) = if wide { (u16::from_be_bytes([rec[5], rec[6]]) as usize, 7) } else { ((t >> 4) as usize, 5) };
        out.push(Rec { t, group, body, bytes: rec });
        i += len;
    }
    out
}

pub fn export(path: &Path, out_path: &Path) -> Result<ExportSummary, String> {
    let u = hlg::unpack(path)?;
    let recs = records(&u.hlg);

    // Pass 1: channel lists, definitions, first header, each group's first timestamp.
    let mut lists: Vec<Vec<u16>> = Vec::new();
    let mut defs: Vec<Vec<(String, u16, i32, i32)>> = Vec::new();
    let mut header: Option<Header> = None;
    let mut first_ms: Vec<Option<u32>> = Vec::new();
    for r in &recs {
        let kind = if r.t == 11 { 6 } else if r.t == 12 { 7 } else if r.t == 13 { 9 } else { r.t & 0x0F };
        match kind {
            1 if r.t == 1 && header.is_none() => header = Some(parse_header(r.bytes)),
            6 => {
                while lists.len() <= r.group {
                    lists.push(Vec::new());
                }
                if lists[r.group].is_empty() {
                    lists[r.group] = r.bytes[r.body..].chunks_exact(2).map(|c| u16::from_be_bytes([c[0], c[1]])).collect();
                }
            }
            9 => {
                while defs.len() <= r.group {
                    defs.push(Vec::new());
                }
                if defs[r.group].is_empty() {
                    let b = r.bytes;
                    let mut pos = r.body;
                    let mut list = Vec::new();
                    while pos + 11 <= b.len() {
                        let unit = u16::from_be_bytes([b[pos], b[pos + 1]]);
                        let min = be_u32(&b[pos + 3..]) as i32;
                        let max = be_u32(&b[pos + 7..]) as i32;
                        pos += 11;
                        let mut strs = Vec::new();
                        for _ in 0..3 {
                            let s = pos;
                            while pos < b.len() && b[pos] != 0 {
                                pos += 1;
                            }
                            strs.push(b[s..pos].iter().map(|&c| c as char).collect::<String>());
                            pos += 1;
                        }
                        list.push((strs[1].clone(), unit, min, max));
                    }
                    defs[r.group] = list;
                }
            }
            7 if r.bytes.len() >= r.body + 4 => {
                while first_ms.len() <= r.group {
                    first_ms.push(None);
                }
                if first_ms[r.group].is_none() {
                    first_ms[r.group] = Some(be_u32(&r.bytes[r.body..]));
                }
            }
            _ => {}
        }
    }
    if lists.iter().all(|l| l.is_empty()) {
        return Err("This log holds no recorded data to export.".into());
    }
    let header = header.unwrap_or(Header { date: fallback_date(), source: 0, number: 0 });
    let base_first = first_ms.iter().flatten().next().copied().unwrap_or(0);
    // Per-group clock correction (see MECHANICS.md section 3).
    let offsets: Vec<i64> = first_ms
        .iter()
        .map(|f| match f {
            Some(f) => {
                let diff = *f as i64 - base_first as i64;
                if diff.abs() >= 600_000 { diff } else { 0 }
            }
            None => 0,
        })
        .collect();

    let file = std::fs::File::create(out_path).map_err(|e| format!("Could not create the CSV: {e}"))?;
    let mut w = BufWriter::with_capacity(1 << 20, file);
    let io = |e: std::io::Error| format!("Could not write the CSV: {e}");
    let mut lines: Vec<String> = Vec::new();
    lines.push("%DataLog%".into());
    lines.push("DataLogVersion : 1.1".into());
    lines.push("Software : Haltech NSP".into());
    lines.push("SoftwareVersion : 999.999.999.999".into());
    lines.push(format!("DownloadDateTime : {}", Local::now().format("%Y%m%d %I:%M:%S")));
    let mut channels = 0;
    for (g, ids) in lists.iter().enumerate() {
        for (k, &id) in ids.iter().enumerate() {
            channels += 1;
            match defs.get(g).and_then(|d| d.get(k)) {
                Some((name, unit, min, max)) => {
                    lines.push(format!("Channel : {name}"));
                    lines.push(format!("ID : {id}"));
                    lines.push(format!("Type : {}", unit_type_name(*unit)));
                    if *min != 0 || *max != 0 {
                        lines.push(format!("DisplayMaxMin : {max},{min}"));
                    }
                }
                None => {
                    lines.push("Channel : Unknown".into());
                    lines.push("ID : 0".into());
                    lines.push("Type : Raw".into());
                }
            }
        }
    }
    lines.push(format!("Log Source : {}", header.source));
    // NSP lists every log number met in the file here (it rewrites this line at the end).
    let mut numbers = vec![header.number];
    for r in &recs {
        if r.t == 1 && r.bytes.len() >= 61 {
            let n = be_u32(&r.bytes[57..61]);
            if *numbers.last().unwrap() != n {
                numbers.push(n);
            }
        }
    }
    for n in &numbers {
        lines.push(format!("Log Number : {}", *n as i32));
    }
    lines.push(format!("Log : {}", header.date.format("%Y%m%d %I:%M:%S")));
    for l in lines {
        w.write_all(l.as_bytes()).map_err(io)?;
        w.write_all(b"\r\n").map_err(io)?;
    }

    // Pass 2: one row per timestamp; a cell holds a value only when its channel was sampled then.
    let mut cells: Vec<Vec<Option<i32>>> = lists.iter().map(|l| vec![None; l.len()]).collect();
    // NSP keeps the first header's date for every row, even after a new "Log :" line.
    let date = header.date;
    let mut current_number = header.number;
    let mut last_ts: Option<i64> = None;
    let mut fill_zeros = true;
    let mut rows = 0usize;
    let mut note = None;
    let mut row = String::with_capacity(8192);

    let mut flush = |ts: i64, cells: &mut Vec<Vec<Option<i32>>>, fill_zeros: &mut bool, date: NaiveDateTime, w: &mut BufWriter<std::fs::File>| -> Result<(), String> {
        row.clear();
        let t = date + Duration::milliseconds(ts);
        row.push_str(&t.format("%H:%M:%S%.3f").to_string());
        for g in cells.iter_mut() {
            for c in g.iter_mut() {
                row.push(',');
                match c.take() {
                    Some(v) => row.push_str(&v.to_string()),
                    None if *fill_zeros => row.push('0'),
                    None => {}
                }
            }
        }
        *fill_zeros = false;
        row.push_str("\r\n");
        w.write_all(row.as_bytes()).map_err(|e| format!("Could not write the CSV: {e}"))?;
        rows += 1;
        Ok(())
    };

    for r in &recs {
        let is_data = r.t & 0x0F == 7 || r.t == 12;
        if is_data {
            if r.bytes.len() < r.body + 4 {
                break;
            }
            let ms = be_u32(&r.bytes[r.body..]) as i64 - offsets.get(r.group).copied().unwrap_or(0);
            if let Some(last) = last_ts {
                if ms > last {
                    flush(last, &mut cells, &mut fill_zeros, date, &mut w)?;
                    last_ts = Some(ms);
                }
            } else {
                last_ts = Some(ms);
            }
            let count = lists.get(r.group).map(|l| l.len()).unwrap_or(0);
            if r.group >= lists.len() || r.bytes.len() != r.body + 4 + 4 * count {
                note = Some("The log ended with a record that doesn't fit its channel list; export stopped there.".to_string());
                break;
            }
            for (k, c) in r.bytes[r.body + 4..].chunks_exact(4).enumerate() {
                cells[r.group][k] = Some(be_u32(c) as i32);
            }
        } else if r.t == 1 && r.bytes.len() >= 61 {
            let h = parse_header(r.bytes);
            if h.number != current_number {
                current_number = h.number;
                w.write_all(format!("Log : {}\r\n", h.date.format("%Y%m%d %I:%M:%S")).as_bytes()).map_err(io)?;
                fill_zeros = true;
            }
        }
    }
    if let Some(last) = last_ts {
        flush(last, &mut cells, &mut fill_zeros, date, &mut w)?;
    }
    w.flush().map_err(io)?;
    Ok(ExportSummary { rows, channels, note })
}
