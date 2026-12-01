//! Reading Haltech .hlgzip / .hlg data logs.

use crate::crypto;
use std::io::{Cursor, Read};
use std::path::Path;

#[derive(Clone, Debug)]
pub struct Channel {
    pub id: u16,
    pub short_name: String,
    pub name: String,
    pub description: String,
    pub unit_type: u16,
    pub units_order: i8,
    pub display_min: i32,
    pub display_max: i32,
    pub group: usize,
    pub column: usize,
}

#[derive(Default, Clone)]
pub struct Group {
    pub ids: Vec<u16>,
    /// Seconds from the start of the log.
    pub times: Vec<f64>,
    /// Raw integer values, one vector per channel column.
    pub columns: Vec<Vec<i32>>,
    raw_first_ms: Option<u32>,
}

#[derive(Default)]
pub struct Log {
    pub file_name: String,
    pub path: String,
    pub serial: String,
    pub start: String,
    pub log_number: Option<u32>,
    pub channels: Vec<Channel>,
    pub groups: Vec<Group>,
    /// The tune bundled with the log: (entry name, .nexmap bytes).
    pub bundled_map: Option<(String, Vec<u8>)>,
    pub hlg_name: String,
    pub notes: Vec<String>,
    pub record_counts: Vec<(u8, usize)>,
    /// How NSP would get on with this log (see repair.rs).
    pub diagnosis: crate::repair::Diagnosis,
}

impl Log {
    pub fn duration(&self) -> f64 {
        self.groups
            .iter()
            .filter_map(|g| g.times.last().copied())
            .fold(0.0, f64::max)
    }

    pub fn channel_by_id(&self, id: u16) -> Option<usize> {
        self.channels.iter().position(|c| c.id == id)
    }

    pub fn channel_by_name(&self, name: &str) -> Option<usize> {
        self.channels.iter().position(|c| c.name.eq_ignore_ascii_case(name))
    }

    pub fn times(&self, ch: usize) -> &[f64] {
        &self.groups[self.channels[ch].group].times
    }

    pub fn raw(&self, ch: usize) -> &[i32] {
        let c = &self.channels[ch];
        &self.groups[c.group].columns[c.column]
    }

    /// The raw value in effect at time t (last sample at or before t).
    pub fn raw_at(&self, ch: usize, t: f64) -> Option<i32> {
        let times = self.times(ch);
        if times.is_empty() {
            return None;
        }
        let idx = match times.binary_search_by(|x| x.partial_cmp(&t).unwrap()) {
            Ok(i) => i,
            Err(0) => 0,
            Err(i) => i - 1,
        };
        self.raw(ch).get(idx).copied()
    }

    pub fn sample_count(&self) -> usize {
        self.groups.iter().map(|g| g.times.len()).sum()
    }
}

/// ECU-stored logs stamp the slower logging groups 1 267 015 352 ms (0x4B851EB8, about 14.7 days)
/// ahead of the fast group. The value is identical in every affected log (314 checked), so it is a
/// fixed offset: removing it puts all groups on one clock. Haltech NSP does not remove it; its reader
/// (a.aC 0x6a1f4) then sees time go backwards and stops with "Packet read error".
pub const SLOW_GROUP_CLOCK_OFFSET_MS: u32 = 0x4B85_1EB8;

pub fn fix_slow_clock(ms: u32) -> u32 {
    if ms >= SLOW_GROUP_CLOCK_OFFSET_MS {
        ms - SLOW_GROUP_CLOCK_OFFSET_MS
    } else {
        ms
    }
}

fn be_u32(b: &[u8]) -> u32 {
    u32::from_be_bytes([b[0], b[1], b[2], b[3]])
}

fn read_cstr(b: &[u8], pos: &mut usize) -> String {
    let start = *pos;
    while *pos < b.len() && b[*pos] != 0 {
        *pos += 1;
    }
    let s: String = b[start..*pos].iter().map(|&c| c as char).collect();
    if *pos < b.len() {
        *pos += 1;
    }
    s
}

pub struct Unpacked {
    pub hlg: Vec<u8>,
    pub hlg_name: String,
    pub map: Option<(String, Vec<u8>)>,
    pub notes: Vec<String>,
}

/// Decrypt a .hlgzip and take out the .hlg log bytes and the bundled tune (a bare .hlg is returned as is).
pub fn unpack(path: &Path) -> Result<Unpacked, String> {
    let data = std::fs::read(path).map_err(|e| format!("Could not read the file: {e}"))?;
    let plain = if crypto::is_heps(&data) {
        crypto::heps_decrypt(&data, &crypto::log_password())?
    } else {
        data
    };
    let mut out = Unpacked { hlg: Vec::new(), hlg_name: String::new(), map: None, notes: Vec::new() };
    if plain.starts_with(b"PK") {
        let mut zip = zip::ZipArchive::new(Cursor::new(&plain[..]))
            .map_err(|e| format!("The decrypted log is not a valid zip: {e}"))?;
        let mut hlg: Option<Vec<u8>> = None;
        for i in 0..zip.len() {
            let mut f = match zip.by_index(i) {
                Ok(f) => f,
                Err(e) => {
                    out.notes.push(format!("Skipped a damaged zip entry: {e}"));
                    continue;
                }
            };
            let name = f.name().to_string();
            let mut buf = Vec::new();
            if let Err(e) = f.read_to_end(&mut buf) {
                out.notes.push(format!("{name}: read stopped early ({e}); using what was read."));
            }
            if name.to_ascii_lowercase().ends_with(".hlg") {
                out.hlg_name = name;
                hlg = Some(buf);
            } else if name.to_ascii_lowercase().ends_with(".nexmap") {
                out.map = Some((name, buf));
            }
        }
        out.hlg = hlg.ok_or("No .hlg log was found inside the file.")?;
    } else {
        out.hlg_name = path.file_name().map(|s| s.to_string_lossy().to_string()).unwrap_or_default();
        out.hlg = plain;
    }
    Ok(out)
}

/// Open a .hlgzip (encrypted zip with the log and its tune) or a bare .hlg.
pub fn open(path: &Path) -> Result<Log, String> {
    open_unpacked(path, unpack(path)?)
}

/// Read a log from already-unpacked bytes.
pub fn open_unpacked(path: &Path, u: Unpacked) -> Result<Log, String> {
    let file_name = path.file_name().map(|s| s.to_string_lossy().to_string()).unwrap_or_default();
    let mut log = Log { file_name, path: path.to_string_lossy().to_string(), ..Default::default() };
    log.hlg_name = u.hlg_name;
    log.bundled_map = u.map;
    log.notes = u.notes;
    let hlg_bytes = u.hlg;
    log.diagnosis = crate::repair::diagnose(&hlg_bytes);

    parse_records(&hlg_bytes, &mut log);
    if log.channels.is_empty() {
        if hlg_bytes.iter().all(|&b| b == 0xFF) || log.record_counts.is_empty() {
            if log.bundled_map.is_some() {
                log.notes.push("This log holds no recorded data (the ECU's log memory was empty). Its tune can still be viewed.".into());
                return Ok(log);
            }
            return Err("This log holds no recorded data (the ECU's log memory was empty).".into());
        }
        return Err("No channels were found in this log.".into());
    }
    Ok(log)
}

fn ensure_group(log: &mut Log, g: usize) {
    while log.groups.len() <= g {
        log.groups.push(Group::default());
    }
}

fn parse_records(d: &[u8], log: &mut Log) {
    let mut i = 0usize;
    let mut counts: std::collections::BTreeMap<u8, usize> = Default::default();
    let mut header_seen = false;
    // Channel definitions per group, in id order.
    let mut defs: Vec<Vec<Channel>> = Vec::new();
    while i < d.len() {
        let t = d[i];
        if t == 0xFF {
            i += 1;
            continue;
        }
        if i + 5 > d.len() {
            break;
        }
        let len = be_u32(&d[i + 1..i + 5]) as usize;
        // Same stop rule as NSP's readers (a.aC 0x6a1f4, B.Be): zero/all-ones length, or a record
        // over 128 KiB that isn't a definition (x9, 0x0D) or embedded-file (0x02) record.
        if len < 5 || len == u32::MAX as usize || (len > 131_072 && t != 2 && t & 0x0F != 9 && t != 13) {
            log.notes.push(format!("Stopped at byte {i}: bad record length."));
            break;
        }
        if i + len > d.len() {
            log.notes.push("The log ends part-way through a record (file was cut short).".into());
            break;
        }
        let rec = &d[i..i + len];
        *counts.entry(t).or_default() += 1;
        // 0x0B / 0x0C / 0x0D carry a big-endian 16-bit group number after the length (more than
        // 16 groups); otherwise the group is the type's high nibble (C.Cm 0x187aa0, a.aC 0x6a1f4).
        let wide = (t == 11 || t == 12 || t == 13) && rec.len() >= 7;
        let (kind, g, body) = match t {
            11 if wide => (6u8, u16::from_be_bytes([rec[5], rec[6]]) as usize, 7usize),
            12 if wide => (7u8, u16::from_be_bytes([rec[5], rec[6]]) as usize, 7usize),
            13 if wide => (9u8, u16::from_be_bytes([rec[5], rec[6]]) as usize, 7usize),
            _ => (t & 0x0F, (t >> 4) as usize, 5usize),
        };
        if kind == 1 && rec.len() >= 13 && !(rec[5..12] == *b"HALTECH" && (rec[12] == b'0' || rec[12] == b'1')) {
            log.notes.push(format!("Stopped at byte {i}: header marker is not HALTECH0/HALTECH1."));
            break;
        }
        match kind {
            1 if !header_seen && rec.len() >= 57 => {
                header_seen = true;
                let (h, m, s) = (rec[49], rec[50], rec[51]);
                let year = ((rec[53] as u16) << 8) | rec[54] as u16;
                let (mo, day) = (rec[55], rec[56]);
                if (1..=9999).contains(&year) && (1..=12).contains(&mo) && (1..=31).contains(&day) {
                    log.start = format!("{year:04}-{mo:02}-{day:02} {h:02}:{m:02}:{s:02}");
                }
                let serial: String = rec[17..49]
                    .iter()
                    .take_while(|&&c| c != 0)
                    .filter(|c| c.is_ascii_graphic())
                    .map(|&c| c as char)
                    .collect();
                let ecu_stored = serial.len() < 6;
                if !ecu_stored {
                    log.serial = serial;
                } else {
                    // ECU-stored logs keep the serial as binary right after the marker.
                    log.serial = rec[17..23].iter().map(|b| format!("{b:02X}")).collect();
                }
                if rec.len() >= 61 && ecu_stored {
                    log.log_number = Some(be_u32(&rec[57..61]));
                }
            }
            6 => {
                ensure_group(log, g);
                let ids: Vec<u16> = rec[body..]
                    .chunks_exact(2)
                    .map(|c| u16::from_be_bytes([c[0], c[1]]))
                    .collect();
                let grp = &mut log.groups[g];
                if grp.ids.is_empty() {
                    grp.columns = vec![Vec::new(); ids.len()];
                    grp.ids = ids;
                } else if grp.ids != ids {
                    log.notes.push(format!("Group {g} changed its channel list part-way; later samples use the first list."));
                }
            }
            9 => {
                let mut pos = body;
                while defs.len() <= g {
                    defs.push(Vec::new());
                }
                if !defs[g].is_empty() {
                    i += len;
                    continue;
                }
                let mut list = Vec::new();
                while pos + 11 <= rec.len() {
                    let unit_type = u16::from_be_bytes([rec[pos], rec[pos + 1]]);
                    let units_order = rec[pos + 2] as i8;
                    let display_min = be_u32(&rec[pos + 3..]) as i32;
                    let display_max = be_u32(&rec[pos + 7..]) as i32;
                    pos += 11;
                    let short_name = read_cstr(rec, &mut pos);
                    let name = read_cstr(rec, &mut pos);
                    let description = read_cstr(rec, &mut pos);
                    list.push(Channel {
                        id: 0,
                        short_name,
                        name,
                        description,
                        unit_type,
                        units_order,
                        display_min,
                        display_max,
                        group: g,
                        column: 0,
                    });
                }
                defs[g] = list;
            }
            7 => {
                ensure_group(log, g);
                if rec.len() < body + 4 {
                    i += len;
                    continue;
                }
                let ms = be_u32(&rec[body..body + 4]);
                let grp = &mut log.groups[g];
                if grp.ids.is_empty() {
                    i += len;
                    continue;
                }
                let ms = fix_slow_clock(ms);
                grp.raw_first_ms.get_or_insert(ms);
                grp.times.push(ms as f64 / 1000.0);
                let n = grp.columns.len();
                let vals = &rec[body + 4..];
                for c in 0..n {
                    let v = if (c + 1) * 4 <= vals.len() { be_u32(&vals[c * 4..]) as i32 } else { i32::MIN };
                    grp.columns[c].push(v);
                }
            }
            _ => {}
        }
        i += len;
    }
    log.record_counts = counts.into_iter().collect();

    // Count time from the earliest sample of any group (all groups share one clock once the
    // slow-group offset is removed).
    if let Some(base) = log.groups.iter().filter_map(|g| g.raw_first_ms).min() {
        let base = base as f64 / 1000.0;
        for g in log.groups.iter_mut() {
            for t in g.times.iter_mut() {
                *t -= base;
            }
        }
    }

    // Build the channel list.
    for (g, grp) in log.groups.iter().enumerate() {
        for (col, &id) in grp.ids.iter().enumerate() {
            let def = defs.get(g).and_then(|d| d.get(col)).cloned();
            let mut ch = def.unwrap_or(Channel {
                id,
                short_name: format!("Ch{id}"),
                name: format!("Channel {id}"),
                description: String::new(),
                unit_type: 0,
                units_order: 0,
                display_min: 0,
                display_max: 1000,
                group: g,
                column: col,
            });
            ch.id = id;
            ch.group = g;
            ch.column = col;
            log.channels.push(ch);
        }
    }
}
