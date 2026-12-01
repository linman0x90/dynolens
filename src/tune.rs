//! The tune bundled in a log (.nexmap) and the ECU definition (.hdef) that names its settings.

use crate::crypto;
use crate::units::{Converter, UnitSystem};
use md5::{Digest, Md5};
use quick_xml::events::Event;
use quick_xml::Reader;
use std::collections::HashMap;
use std::io::{Cursor, Read};
use std::path::{Path, PathBuf};

pub const DEFAULT_DEFINITIONS_DIR: &str = r"C:\ProgramData\Haltech\Nexus\Definitions";

#[derive(Default, Clone)]
pub struct MapMeta {
    pub serial: String,
    pub hdef_md5: String,
    pub product: u32,
    pub variant: u32,
    pub version: String,
    pub profile_name: String,
    pub profile_description: String,
}

#[derive(Default)]
pub struct MapFile {
    pub meta: MapMeta,
    /// (setting id, attribute id) -> raw bytes
    pub values: Vec<(u32, u32, Vec<u8>)>,
}

fn hex_to_bytes(s: &str) -> Vec<u8> {
    let s = s.trim();
    (0..s.len() / 2)
        .filter_map(|i| u8::from_str_radix(&s[2 * i..2 * i + 2], 16).ok())
        .collect()
}

fn hex_to_text(s: &str) -> String {
    hex_to_bytes(s)
        .into_iter()
        .take_while(|&b| b != 0)
        .map(|b| b as char)
        .collect()
}

fn hex_to_u32(s: &str) -> u32 {
    hex_to_bytes(s).iter().fold(0u32, |a, &b| (a << 8) | b as u32)
}

/// Open a .nexmap (WinZip-AES zip, entry "_map") and read its settings.
pub fn open_map(bytes: &[u8]) -> Result<MapFile, String> {
    let mut zip = zip::ZipArchive::new(Cursor::new(bytes)).map_err(|e| format!("The tune is not a valid zip: {e}"))?;
    let pw = crypto::map_password();
    let mut xml = Vec::new();
    {
        let mut f = zip
            .by_name_decrypt("_map", pw.as_bytes())
            .map_err(|e| format!("Could not open the tune: {e}"))?;
        f.read_to_end(&mut xml).map_err(|e| format!("Could not read the tune: {e}"))?;
    }
    let text = String::from_utf8_lossy(&xml).trim_start_matches('\u{feff}').to_string();
    parse_map_xml(&text)
}

fn parse_map_xml(text: &str) -> Result<MapFile, String> {
    let mut r = Reader::from_str(text);
    let mut map = MapFile::default();
    let mut cur_tag = String::new();
    let mut cur_id = 0u32;
    let mut cur_attr = 0u32;
    loop {
        match r.read_event() {
            Ok(Event::Start(e)) => {
                cur_tag = String::from_utf8_lossy(e.name().as_ref()).to_string();
                cur_id = 0;
                cur_attr = 0;
                for a in e.attributes().flatten() {
                    let v = String::from_utf8_lossy(&a.value).to_string();
                    match a.key.as_ref() {
                        b"id" => cur_id = v.parse().unwrap_or(0),
                        b"attrId" => cur_attr = v.parse().unwrap_or(0),
                        _ => {}
                    }
                }
            }
            Ok(Event::Text(t)) => {
                let v = t.unescape().map(|c| c.to_string()).unwrap_or_default();
                match cur_tag.as_str() {
                    "G" => map.values.push((cur_id, cur_attr, hex_to_bytes(&v))),
                    "SerialNumber" => map.meta.serial = v,
                    "HDEF_MD5" => map.meta.hdef_md5 = v.to_ascii_uppercase(),
                    "Framework" => map.meta.product = hex_to_u32(&v),
                    "Variant" => map.meta.variant = hex_to_u32(&v),
                    "Version" => map.meta.version = hex_to_text(&v),
                    "ProfileName" => map.meta.profile_name = hex_to_text(&v),
                    "ProfileDescription" => map.meta.profile_description = hex_to_text(&v),
                    _ => {}
                }
            }
            Ok(Event::End(_)) => cur_tag.clear(),
            Ok(Event::Eof) => break,
            Err(e) => return Err(format!("The tune's XML could not be read: {e}")),
            _ => {}
        }
    }
    Ok(map)
}

/// "01.33.01.000:0000000000" -> "1.33.1"
pub fn short_version(v: &str) -> String {
    let main = v.split(':').next().unwrap_or("");
    let parts: Vec<u32> = main.split('.').filter_map(|p| p.trim().parse().ok()).collect();
    if parts.len() >= 3 {
        format!("{}.{}.{}", parts[0], parts[1], parts[2])
    } else {
        main.to_string()
    }
}

fn md5_file(p: &Path) -> Option<String> {
    let data = std::fs::read(p).ok()?;
    Some(Md5::digest(&data).iter().map(|b| format!("{b:02X}")).collect())
}

/// Find the .hdef whose MD5 matches the tune; first among files named for its version.
pub fn find_definition(dir: &Path, meta: &MapMeta) -> Option<PathBuf> {
    let entries: Vec<PathBuf> = std::fs::read_dir(dir)
        .ok()?
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().map(|x| x.eq_ignore_ascii_case("hdef")).unwrap_or(false))
        .collect();
    let ver = short_version(&meta.version);
    let tag = format!("_{ver} ");
    let (likely, rest): (Vec<_>, Vec<_>) = entries
        .into_iter()
        .partition(|p| p.file_name().map(|n| n.to_string_lossy().contains(&tag)).unwrap_or(false));
    for p in likely.iter() {
        if meta.hdef_md5.is_empty() || md5_file(p).as_deref() == Some(meta.hdef_md5.as_str()) {
            return Some(p.clone());
        }
    }
    if meta.hdef_md5.is_empty() {
        return None;
    }
    rest.into_iter().find(|p| md5_file(p).as_deref() == Some(meta.hdef_md5.as_str()))
}

#[derive(Default, Clone, Debug)]
pub struct SettingDef {
    pub id: u32,
    pub key: String,
    pub long_name: String,
    pub description: String,
    pub menu_name: String,
    pub module: String,
    /// The setting this one sits inside (tables: data and axes sit inside the table output).
    pub parent: Option<u32>,
    /// "ColumnAxis", "RowAxis", "SliceAxis" or empty.
    pub axis_role: String,
    pub type_code: i32,
    pub dims: Vec<usize>,
    pub unit_type: Option<u16>,
    pub unit_ref: Option<u32>,
    pub list: Vec<(i64, String)>,
    pub min: Option<i64>,
    pub max: Option<i64>,
    /// Unit types that apply when another setting has a given value
    /// (`<CondProperties><C equ="sNs == K"/><P name="UnitType" val="U"/>`): (N, K, U).
    pub cond_units: Vec<(u32, i64, u16)>,
}

#[derive(Default)]
pub struct Definition {
    pub name: String,
    pub settings: HashMap<u32, SettingDef>,
    pub children: HashMap<u32, Vec<u32>>,
    pub file: String,
}

fn utf16_to_string(b: &[u8]) -> String {
    if b.len() >= 2 && b[0] == 0xFF && b[1] == 0xFE {
        let u: Vec<u16> = b[2..].chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect();
        String::from_utf16_lossy(&u)
    } else if b.len() >= 2 && b[0] == 0xFE && b[1] == 0xFF {
        let u: Vec<u16> = b[2..].chunks_exact(2).map(|c| u16::from_be_bytes([c[0], c[1]])).collect();
        String::from_utf16_lossy(&u)
    } else {
        String::from_utf8_lossy(b).trim_start_matches('\u{feff}').to_string()
    }
}

pub fn load_definition(path: &Path) -> Result<Definition, String> {
    let data = std::fs::read(path).map_err(|e| format!("Could not read the definition: {e}"))?;
    let plain = if crypto::is_heps(&data) {
        crypto::heps_decrypt(&data, &crypto::definition_password())?
    } else {
        data
    };
    let xml_bytes = if plain.starts_with(b"PK") {
        let mut zip = zip::ZipArchive::new(Cursor::new(&plain[..])).map_err(|e| format!("Bad definition zip: {e}"))?;
        let mut f = zip.by_name("structure.xml").map_err(|e| format!("No structure.xml: {e}"))?;
        let mut v = Vec::new();
        f.read_to_end(&mut v).map_err(|e| e.to_string())?;
        v
    } else {
        plain
    };
    let text = utf16_to_string(&xml_bytes);
    let text = text.replacen("encoding=\"utf-16\"", "encoding=\"utf-8\"", 1);
    let mut def = parse_structure(&text)?;
    def.file = path.file_name().map(|s| s.to_string_lossy().to_string()).unwrap_or_default();
    Ok(def)
}

fn pretty_module(m: &str) -> String {
    let mut out = String::new();
    let chars: Vec<char> = m.chars().collect();
    for (i, &c) in chars.iter().enumerate() {
        if c == '_' {
            out.push(' ');
            continue;
        }
        if i > 0 && c.is_uppercase() && chars[i - 1].is_lowercase() {
            out.push(' ');
        }
        out.push(c);
    }
    out
}

enum Frame {
    M(String),
    S(u32),
    O(String),
    P { owner: Option<u32>, name: String },
    /// `<CondProperties>` directly under a setting: its single condition and unit, if simple.
    Cond { owner: u32, cond: Option<(u32, i64)>, unit: Option<u16>, simple: bool },
    Other,
}

/// "s17595s == 1" -> (17595, 1)
fn parse_simple_condition(equ: &str) -> Option<(u32, i64)> {
    let (l, r) = equ.split_once("==")?;
    let l = l.trim();
    let id = l.strip_prefix('s')?.strip_suffix('s')?.parse().ok()?;
    let v = r.trim().parse().ok()?;
    Some((id, v))
}

fn parse_structure(text: &str) -> Result<Definition, String> {
    let mut r = Reader::from_str(text);
    let mut def = Definition::default();
    let mut stack: Vec<Frame> = Vec::new();

    fn attrs(e: &quick_xml::events::BytesStart) -> HashMap<String, String> {
        e.attributes()
            .flatten()
            .map(|a| {
                (
                    String::from_utf8_lossy(a.key.as_ref()).to_string(),
                    a.unescape_value().map(|v| v.to_string()).unwrap_or_default(),
                )
            })
            .collect()
    }

    // Handles a <P> (start or empty) directly under a setting.
    fn apply_p(s: &mut SettingDef, a: &HashMap<String, String>) {
        let name = a.get("name").map(|s| s.as_str()).unwrap_or("");
        let val = a.get("val");
        match name {
            "Type" => {
                if let Some(v) = val.and_then(|v| v.parse().ok()) {
                    s.type_code = v
                }
            }
            "Dimensions" => {
                if let Some(v) = val {
                    s.dims = v
                        .trim_matches(|c| c == '{' || c == '}')
                        .split(',')
                        .filter_map(|x| x.trim().parse().ok())
                        .collect();
                }
            }
            "UnitType" => {
                if let Some(v) = val.and_then(|v| v.parse().ok()) {
                    s.unit_type = Some(v);
                } else if let Some(r) = a.get("id") {
                    s.unit_ref = r.split(':').next().and_then(|x| x.parse().ok());
                }
            }
            "Min" => s.min = val.and_then(|v| v.parse().ok()),
            "Max" => s.max = val.and_then(|v| v.parse().ok()),
            n if n.starts_with("ListItem_") => {
                if let (Some(v), Some(t)) = (val.and_then(|v| v.parse::<i64>().ok()), a.get("_text")) {
                    s.list.push((v, t.clone()));
                }
            }
            _ => {}
        }
    }

    loop {
        let ev = r.read_event().map_err(|e| format!("Definition XML error: {e}"))?;
        match &ev {
            Event::Start(e) | Event::Empty(e) => {
                let is_empty = matches!(ev, Event::Empty(_));
                let tag = e.name().as_ref().to_vec();
                let a = attrs(e);
                let frame = match tag.as_slice() {
                    b"M" => Frame::M(a.get("name").cloned().unwrap_or_default()),
                    b"O" => Frame::O(a.get("name").cloned().unwrap_or_default()),
                    b"S" => {
                        let id: u32 = a.get("id").and_then(|v| v.parse().ok()).unwrap_or(0);
                        let parent = stack.iter().rev().find_map(|f| if let Frame::S(p) = f { Some(*p) } else { None });
                        let module = stack
                            .iter()
                            .rev()
                            .find_map(|f| if let Frame::M(m) = f { Some(pretty_module(m)) } else { None })
                            .unwrap_or_default();
                        // Axis role: an O between this setting and its parent setting.
                        let mut axis_role = String::new();
                        for f in stack.iter().rev() {
                            match f {
                                Frame::O(n) if n.ends_with("Axis") => {
                                    axis_role = n.clone();
                                    break;
                                }
                                Frame::S(_) => break,
                                _ => {}
                            }
                        }
                        let sd = SettingDef {
                            id,
                            key: a.get("name").cloned().unwrap_or_default(),
                            module,
                            parent,
                            axis_role,
                            ..Default::default()
                        };
                        if let Some(p) = parent {
                            def.children.entry(p).or_default().push(id);
                        }
                        def.settings.insert(id, sd);
                        Frame::S(id)
                    }
                    b"CondProperties" if matches!(stack.last(), Some(Frame::S(_))) => {
                        let owner = if let Some(Frame::S(id)) = stack.last() { *id } else { 0 };
                        Frame::Cond { owner, cond: None, unit: None, simple: true }
                    }
                    b"C" if matches!(stack.last(), Some(Frame::Cond { .. })) => {
                        if let Some(Frame::Cond { cond, simple, .. }) = stack.last_mut() {
                            match (cond.is_none(), a.get("equ").and_then(|e| parse_simple_condition(e))) {
                                (true, Some(c)) if is_empty => *cond = Some(c),
                                _ => *simple = false,
                            }
                        }
                        Frame::Other
                    }
                    b"P" if matches!(stack.last(), Some(Frame::Cond { .. })) => {
                        if a.get("name").map(|n| n == "UnitType").unwrap_or(false) {
                            if let Some(Frame::Cond { unit, .. }) = stack.last_mut() {
                                *unit = a.get("val").and_then(|v| v.parse().ok());
                            }
                        }
                        Frame::Other
                    }
                    b"P" => {
                        // Only properties sitting directly under a setting count.
                        let owner = match stack.last() {
                            Some(Frame::S(id)) => Some(*id),
                            _ => None,
                        };
                        if let Some(id) = owner {
                            if let Some(s) = def.settings.get_mut(&id) {
                                apply_p(s, &a);
                            }
                        }
                        Frame::P { owner, name: a.get("name").cloned().unwrap_or_default() }
                    }
                    b"Name" if def.name.is_empty() => Frame::P { owner: None, name: "__fwname".into() },
                    _ => Frame::Other,
                };
                if !is_empty {
                    stack.push(frame);
                }
            }
            Event::Text(t) => {
                if let Some(Frame::P { owner, name }) = stack.last() {
                    let v = t.unescape().map(|c| c.to_string()).unwrap_or_default();
                    if name == "__fwname" {
                        def.name = v;
                    } else if let Some(id) = owner {
                        if let Some(s) = def.settings.get_mut(id) {
                            match name.as_str() {
                                "LongName" => s.long_name = v,
                                "Description" => s.description = v,
                                "MenuName" => s.menu_name = v,
                                _ => {}
                            }
                        }
                    }
                }
            }
            Event::End(_) => {
                if let Some(Frame::Cond { owner, cond: Some((cid, cval)), unit: Some(u), simple: true }) = stack.pop() {
                    if let Some(sd) = def.settings.get_mut(&owner) {
                        sd.cond_units.push((cid, cval, u));
                    }
                }
            }
            Event::Eof => break,
            _ => {}
        }
    }
    Ok(def)
}

/// One tune value decoded for display.
#[derive(Clone)]
pub struct TuneEntry {
    pub id: u32,
    pub attr: u32,
    pub module: String,
    pub name: String,
    pub description: String,
    pub raw: Vec<i64>,
    pub dims: Vec<usize>,
    pub unit_code: Option<u16>,
    pub list: Vec<(i64, String)>,
    /// For a table: (column axis, row axis) as (values, unit type)
    pub col_axis: Option<(Vec<i64>, Option<u16>, String)>,
    pub row_axis: Option<(Vec<i64>, Option<u16>, String)>,
    pub internal: bool,
    pub hex: String,
}

impl TuneEntry {
    pub fn is_table(&self) -> bool {
        self.raw.len() > 1
    }

    pub fn converter(&self, sys: UnitSystem) -> Converter {
        match self.unit_code {
            Some(c) => Converter::for_type(c, sys),
            None => Converter::identity(),
        }
    }

    pub fn display(&self, sys: UnitSystem) -> String {
        if self.raw.is_empty() {
            return format!("0x{}", self.hex);
        }
        if self.raw.len() == 1 {
            let v = self.raw[0];
            if let Some((_, t)) = self.list.iter().find(|(k, _)| *k == v) {
                return t.clone();
            }
            let c = self.converter(sys);
            let s = c.format(c.convert(v as f64));
            return if c.unit.is_empty() { s } else { format!("{s} {}", c.unit) };
        }
        let shape: Vec<String> = self.dims.iter().filter(|&&d| d > 1).map(|d| d.to_string()).collect();
        format!("Table {} ({} values)", shape.join(" × "), self.raw.len())
    }
}

fn decode_values(bytes: &[u8], type_code: i32) -> Vec<i64> {
    let size = (type_code.unsigned_abs() / 8).max(1) as usize;
    let signed = type_code < 0;
    if !(1..=8).contains(&size) || bytes.len() % size != 0 {
        return Vec::new();
    }
    bytes
        .chunks_exact(size)
        .map(|c| {
            let mut v: u64 = 0;
            for &b in c {
                v = (v << 8) | b as u64;
            }
            if signed && size < 8 {
                let shift = 64 - size * 8;
                ((v << shift) as i64) >> shift
            } else {
                v as i64
            }
        })
        .collect()
}

fn unit_of(def: &Definition, s: &SettingDef, value_of: &dyn Fn(u32) -> Option<i64>) -> Option<u16> {
    for &(cid, cval, u) in &s.cond_units {
        if value_of(cid) == Some(cval) {
            return Some(u);
        }
    }
    if let Some(u) = s.unit_type {
        return Some(u);
    }
    let mut cur = s.unit_ref.or(s.parent);
    let mut guard = 0;
    while let Some(id) = cur {
        guard += 1;
        if guard > 8 {
            break;
        }
        let d = def.settings.get(&id)?;
        if let Some(u) = d.unit_type {
            return Some(u);
        }
        cur = d.unit_ref.or(d.parent);
    }
    None
}

fn looks_internal(name: &str) -> bool {
    name.is_empty()
        || name.starts_with('_')
        || (name.contains('_') && !name.chars().any(|c| c.is_lowercase()))
}

/// Build the read-only list of settings from a tune and its definition.
pub fn build_entries(map: &MapFile, def: Option<&Definition>) -> Vec<TuneEntry> {
    let by_key: HashMap<(u32, u32), &Vec<u8>> = map.values.iter().map(|(i, a, b)| ((*i, *a), b)).collect();
    let mut out = Vec::new();
    let mut axis_ids: std::collections::HashSet<u32> = Default::default();

    let raw_of = |id: u32| -> Option<Vec<i64>> {
        let d = def?.settings.get(&id)?;
        by_key.get(&(id, 0)).map(|b| decode_values(b, d.type_code))
    };

    let value_of = |id: u32| -> Option<i64> { raw_of(id).and_then(|v| v.first().copied()) };

    if let Some(def) = def {
        // Remember which ids are axis parts, so they are shown inside their table, not on their own.
        for s in def.settings.values() {
            if !s.axis_role.is_empty() {
                axis_ids.insert(s.id);
            }
        }
    }

    for (id, attr, bytes) in &map.values {
        let hex: String = bytes.iter().take(64).map(|b| format!("{b:02X}")).collect();
        let Some(def) = def else {
            out.push(TuneEntry {
                id: *id,
                attr: *attr,
                module: "Unknown (no definition)".into(),
                name: format!("Setting {id}{}", if *attr != 0 { format!(".{attr}") } else { String::new() }),
                description: String::new(),
                raw: Vec::new(),
                dims: vec![bytes.len()],
                unit_code: None,
                list: Vec::new(),
                col_axis: None,
                row_axis: None,
                internal: false,
                hex,
            });
            continue;
        };
        if axis_ids.contains(id) && *attr == 0 {
            continue;
        }
        let Some(s) = def.settings.get(id) else {
            out.push(TuneEntry {
                id: *id,
                attr: *attr,
                module: "Not in definition".into(),
                name: format!("Setting {id}"),
                description: String::new(),
                raw: Vec::new(),
                dims: vec![bytes.len()],
                unit_code: None,
                list: Vec::new(),
                col_axis: None,
                row_axis: None,
                internal: true,
                hex,
            });
            continue;
        };
        let raw = if *attr == 0 { decode_values(bytes, s.type_code) } else { decode_values(bytes, 8) };
        // A table's data sits inside the table output setting: name it after its parent.
        let parent = s.parent.and_then(|p| def.settings.get(&p));
        let mut name = if s.long_name.is_empty() { s.key.clone() } else { s.long_name.clone() };
        let mut description = s.description.clone();
        let mut col_axis = None;
        let mut row_axis = None;
        if let Some(p) = parent {
            if s.key == "Data" && raw.len() > 1 {
                let pname = if p.long_name.is_empty() { p.key.clone() } else { p.long_name.clone() };
                name = format!("{pname} Table");
                if description.is_empty() {
                    description = p.description.clone();
                }
                let kids = def.children.get(&p.id).cloned().unwrap_or_default();
                let axis = |role: &str| -> Option<(Vec<i64>, Option<u16>, String)> {
                    let find = |key: &str| kids.iter().copied().find(|k| {
                        def.settings.get(k).map(|d| d.axis_role == role && d.key == key).unwrap_or(false)
                    });
                    let data = raw_of(find("Data")?)?;
                    let count = find("Count").and_then(|c| raw_of(c)).and_then(|v| v.first().copied()).unwrap_or(data.len() as i64);
                    let chan = find("Chanel").and_then(|c| raw_of(c)).and_then(|v| v.first().copied());
                    let (unit, label) = match chan.and_then(|c| def.settings.get(&(c as u32))) {
                        Some(cd) => (unit_of(def, cd, &value_of), cd.long_name.clone()),
                        None => (None, String::new()),
                    };
                    let n = (count.max(0) as usize).min(data.len());
                    Some((data[..n].to_vec(), unit, label))
                };
                col_axis = axis("ColumnAxis");
                row_axis = axis("RowAxis");
            } else {
                let pname = if p.long_name.is_empty() { p.key.clone() } else { p.long_name.clone() };
                if !pname.is_empty() && !name.contains(&pname) && s.long_name.is_empty() {
                    name = format!("{pname} – {name}");
                }
            }
        }
        if *attr != 0 {
            name = format!("{name} (attribute {attr})");
        }
        let total: usize = s.dims.iter().product();
        let dims = if total == raw.len() && total > 0 { s.dims.clone() } else { vec![1, 1, raw.len().max(1)] };
        out.push(TuneEntry {
            id: *id,
            attr: *attr,
            module: if s.module.is_empty() { "General".into() } else { s.module.clone() },
            internal: looks_internal(&name) || *attr != 0,
            name,
            description,
            raw,
            dims,
            unit_code: unit_of(def, s, &value_of),
            list: s.list.clone(),
            col_axis,
            row_axis,
            hex,
        });
    }
    out.sort_by(|a, b| a.module.cmp(&b.module).then(a.name.to_lowercase().cmp(&b.name.to_lowercase())));
    out
}

/// How the ECU's gear detection describes each gear.
#[derive(Clone, Copy, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub enum GearRatioKind {
    /// Road speed per engine speed (km/h per 1000 RPM): covers gearbox, final drive and tyre.
    KmhPer1000Rpm,
    /// Gearbox ratio only (engine/input shaft vs driveshaft).
    Transmission,
}

/// The gear ratios configured for the ECU's gear detection.
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct EcuGearing {
    pub kind: GearRatioKind,
    /// Gear 1 first, in km/h per 1000 RPM or as a ratio (see `kind`).
    pub gears: Vec<f64>,
}

impl EcuGearing {
    pub fn unit(&self) -> &'static str {
        match self.kind {
            GearRatioKind::KmhPer1000Rpm => "km/h per 1000 RPM",
            GearRatioKind::Transmission => ": 1",
        }
    }
}

/// Read gear detection from the tune: "Number of Forward Gears" (MAX_GEAR_NUMBER, id 2410),
/// "Gear Ratio Detection Type" (RATIO_TYPE, id 17595: 0 = km/h per 1000 RPM, 1 = transmission ratios)
/// and GEAR_RATIO_1..10 (ids 2411-2416, 10985, 10986, 15845, 15846). Stored as 16-bit values in tenths
/// (UnitType 78, GearRatio) or thousandths (UnitType 17, Ratio) by the CondProperties in the definition.
pub fn ecu_gearing(map: &MapFile, def: Option<&Definition>) -> Option<EcuGearing> {
    const FALLBACK_IDS: [u32; 10] = [2411, 2412, 2413, 2414, 2415, 2416, 10985, 10986, 15845, 15846];
    let id_of = |key: &str, fallback: u32| -> u32 {
        def.and_then(|d| d.settings.values().find(|s| s.key == key).map(|s| s.id)).unwrap_or(fallback)
    };
    let value = |id: u32| -> Option<i64> {
        let b = map.values.iter().find(|(i, a, _)| *i == id && *a == 0).map(|(_, _, b)| b)?;
        Some(b.iter().fold(0i64, |acc, &x| (acc << 8) | x as i64))
    };
    let count = value(id_of("MAX_GEAR_NUMBER", 2410))?.clamp(1, 10) as usize;
    let kind = match value(id_of("RATIO_TYPE", 17595)).unwrap_or(0) {
        1 => GearRatioKind::Transmission,
        _ => GearRatioKind::KmhPer1000Rpm,
    };
    let unit = match kind {
        GearRatioKind::KmhPer1000Rpm => 78,
        GearRatioKind::Transmission => 17,
    };
    let conv = Converter::for_type(unit, UnitSystem::Metric);
    let mut gears = Vec::new();
    for (n, fb) in FALLBACK_IDS.iter().enumerate().take(count) {
        let raw = value(id_of(&format!("GEAR_RATIO_{}", n + 1), *fb))?;
        if raw <= 1 {
            return None;
        }
        gears.push(conv.convert(raw as f64));
    }
    Some(EcuGearing { kind, gears })
}
