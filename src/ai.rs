//! Machine interface for AI tools and scripts.
//!
//! - `dynolens mcp`            : Model Context Protocol server over stdin/stdout (JSON-RPC 2.0,
//!                                   one message per line). Add it to Claude Code, Claude Desktop,
//!                                   Cursor and similar as a local "stdio" server.
//! - `dynolens tools`          : print every tool with its input schema (JSON).
//! - `dynolens call <tool> [json-args]` : run one tool and print its JSON result.
//!
//! Every tool is read-only except `export_csv`, which writes the CSV file it is given.

use crate::dyno::{self, Vehicle};
use crate::hlg::{self, Log};
use crate::pulls::{self, ChannelPick, Pull, PullOptions};
use crate::tune::{self, TuneEntry};
use crate::units::{unit_type_name, Converter, UnitSystem};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::io::{BufRead, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;

const SERVER_NAME: &str = "dynolens";
const PROTOCOL_VERSION: &str = "2024-11-05";

struct TuneCache {
    meta: tune::MapMeta,
    gearing: Option<tune::EcuGearing>,
    definition: Option<String>,
    entries: Vec<TuneEntry>,
}

#[derive(Default)]
pub struct Session {
    logs: HashMap<String, Arc<Log>>,
    tunes: HashMap<String, Arc<TuneCache>>,
}

fn num(v: f64) -> Value {
    if v.is_finite() {
        json!((v * 1e6).round() / 1e6)
    } else {
        Value::Null
    }
}

fn arg_str<'a>(a: &'a Value, k: &str) -> Option<&'a str> {
    a.get(k).and_then(|v| v.as_str())
}

fn arg_f64(a: &Value, k: &str) -> Option<f64> {
    a.get(k).and_then(|v| v.as_f64())
}

fn arg_bool(a: &Value, k: &str, d: bool) -> bool {
    a.get(k).and_then(|v| v.as_bool()).unwrap_or(d)
}

fn units(a: &Value) -> UnitSystem {
    match arg_str(a, "units").map(|s| s.to_ascii_lowercase()) {
        Some(s) if s.starts_with("imp") => UnitSystem::Imperial,
        _ => UnitSystem::Metric,
    }
}

fn need_path(a: &Value) -> Result<PathBuf, String> {
    arg_str(a, "path").map(PathBuf::from).ok_or_else(|| "Missing \"path\" (absolute path of a .hlgzip or .hlg file).".into())
}

impl Session {
    fn log(&mut self, a: &Value) -> Result<Arc<Log>, String> {
        let p = need_path(a)?;
        let key = p.to_string_lossy().to_string();
        if let Some(l) = self.logs.get(&key) {
            return Ok(l.clone());
        }
        let l = Arc::new(hlg::open(&p)?);
        if self.logs.len() > 8 {
            self.logs.clear();
        }
        self.logs.insert(key, l.clone());
        Ok(l)
    }

    fn tune(&mut self, a: &Value) -> Result<Arc<TuneCache>, String> {
        let p = need_path(a)?;
        let key = p.to_string_lossy().to_string();
        if let Some(t) = self.tunes.get(&key) {
            return Ok(t.clone());
        }
        let log = self.log(a)?;
        let (_, bytes) = log.bundled_map.clone().ok_or("This log has no tune bundled with it.")?;
        let map = tune::open_map(&bytes)?;
        let dir = arg_str(a, "definitions_dir").map(PathBuf::from).unwrap_or_else(|| PathBuf::from(tune::DEFAULT_DEFINITIONS_DIR));
        let def = tune::find_definition(&dir, &map.meta).and_then(|p| tune::load_definition(&p).ok());
        let entries = tune::build_entries(&map, def.as_ref());
        let gearing = tune::ecu_gearing(&map, def.as_ref());
        let t = Arc::new(TuneCache { meta: map.meta.clone(), gearing, definition: def.map(|d| d.file), entries });
        self.tunes.insert(key, t.clone());
        Ok(t)
    }
}

/// Find a channel by id ("384"), exact name or a unique part of a name.
fn find_channel(log: &Log, q: &Value) -> Result<usize, String> {
    if let Some(id) = q.as_u64() {
        return log.channel_by_id(id as u16).ok_or_else(|| format!("No channel with id {id}."));
    }
    let s = q.as_str().ok_or("A channel is given by its id (number) or name (text).")?;
    if let Ok(id) = s.trim().parse::<u16>() {
        if let Some(i) = log.channel_by_id(id) {
            return Ok(i);
        }
    }
    if let Some(i) = log.channel_by_name(s) {
        return Ok(i);
    }
    let low = s.to_lowercase();
    let hits: Vec<usize> = (0..log.channels.len()).filter(|&i| log.channels[i].name.to_lowercase().contains(&low)).collect();
    match hits.len() {
        1 => Ok(hits[0]),
        0 => Err(format!("No channel matches \"{s}\". Use list_channels to see the names.")),
        _ => Err(format!(
            "\"{s}\" matches {} channels: {}. Use the exact name or id.",
            hits.len(),
            hits.iter().take(12).map(|&i| log.channels[i].name.clone()).collect::<Vec<_>>().join(", ")
        )),
    }
}

fn channel_json(log: &Log, i: usize, sys: UnitSystem, stats: bool) -> Value {
    let c = &log.channels[i];
    let conv = Converter::for_type(c.unit_type, sys);
    let mut o = json!({
        "id": c.id,
        "name": c.name,
        "short_name": c.short_name,
        "unit": conv.unit,
        "unit_type": unit_type_name(c.unit_type),
        "samples": log.raw(i).len(),
    });
    if !c.description.is_empty() {
        o["description"] = json!(c.description);
    }
    if stats {
        let vals: Vec<f64> = log.raw(i).iter().map(|&r| conv.convert_raw(r)).filter(|v| v.is_finite()).collect();
        if !vals.is_empty() {
            let mn = vals.iter().cloned().fold(f64::INFINITY, f64::min);
            let mx = vals.iter().cloned().fold(f64::NEG_INFINITY, f64::max);
            o["min"] = num(mn);
            o["max"] = num(mx);
        }
    }
    o
}

fn pull_json(p: &Pull) -> Value {
    json!({
        "number": p.number,
        "gear": p.gear,
        "start_s": num(p.t_start),
        "end_s": num(p.t_end),
        "duration_s": num(p.duration()),
        "rpm_start": num(p.rpm_start),
        "rpm_end": num(p.rpm_end),
        "speed_start_kmh": num(p.speed_start),
        "speed_end_kmh": num(p.speed_end),
        "peak_map_kpa_gauge": num(p.peak_map),
    })
}

fn pull_options(a: &Value) -> PullOptions {
    let mut o = PullOptions::default();
    if let Some(v) = arg_f64(a, "min_throttle") {
        o.min_throttle = v;
    }
    if let Some(v) = arg_f64(a, "min_duration") {
        o.min_duration = v;
    }
    if let Some(v) = arg_f64(a, "min_rpm_rise") {
        o.min_rpm_rise = v;
    }
    if let Some(v) = arg_f64(a, "dip_tolerance") {
        o.dip_tolerance = v;
    }
    o
}

fn vehicle(a: &Value) -> Result<Vehicle, String> {
    let mut base = serde_json::to_value(Vehicle::default()).map_err(|e| e.to_string())?;
    if let Some(Value::Object(over)) = a.get("vehicle") {
        if let Value::Object(b) = &mut base {
            for (k, v) in over {
                if !b.contains_key(k) {
                    return Err(format!("Unknown vehicle field \"{k}\". Fields: {}", b.keys().cloned().collect::<Vec<_>>().join(", ")));
                }
                b.insert(k.clone(), v.clone());
            }
        }
    }
    serde_json::from_value(base).map_err(|e| format!("Bad vehicle settings: {e}"))
}

fn entry_json(e: &TuneEntry, sys: UnitSystem, full: bool) -> Value {
    let conv = e.converter(sys);
    let mut o = json!({
        "id": e.id,
        "section": e.module,
        "name": e.name,
        "value": e.display(sys),
        "is_table": e.is_table(),
    });
    if !conv.unit.is_empty() {
        o["unit"] = json!(conv.unit);
    }
    if !e.is_table() {
        if let Some(&r) = e.raw.first() {
            o["stored_value"] = json!(r);
            if e.list.is_empty() {
                o["number"] = num(conv.convert(r as f64));
            }
        }
    } else {
        o["dims"] = json!(e.dims);
    }
    if full {
        o["description"] = json!(e.description);
        if !e.list.is_empty() {
            o["choices"] = json!(e.list.iter().map(|(k, t)| json!({"stored_value": k, "text": t})).collect::<Vec<_>>());
        }
        if e.is_table() {
            let dims = &e.dims;
            let (pages, rows, cols) = match dims.len() {
                3 => (dims[0].max(1), dims[1].max(1), dims[2].max(1)),
                2 => (1, dims[0].max(1), dims[1].max(1)),
                _ => (1, 1, e.raw.len().max(1)),
            };
            let axis = |a: &Option<(Vec<i64>, Option<u16>, String)>, n: usize| -> (Value, usize) {
                match a {
                    Some((v, u, name)) if !v.is_empty() && v.len() <= n => {
                        let c = u.map(|u| Converter::for_type(u, sys)).unwrap_or_else(Converter::identity);
                        (json!({"channel": name, "unit": c.unit, "values": v.iter().map(|&x| num(c.convert(x as f64))).collect::<Vec<_>>()}), v.len())
                    }
                    _ => (Value::Null, n),
                }
            };
            let (col_axis, used_cols) = axis(&e.col_axis, cols);
            let (row_axis, used_rows) = axis(&e.row_axis, rows);
            let mut layers = Vec::new();
            #[allow(clippy::never_loop)]
            for p in 0..pages {
                let mut grid = Vec::new();
                for r in 0..used_rows {
                    let row: Vec<Value> = (0..used_cols)
                        .map(|c| e.raw.get(p * rows * cols + r * cols + c).map(|&v| num(conv.convert(v as f64))).unwrap_or(Value::Null))
                        .collect();
                    grid.push(Value::Array(row));
                }
                layers.push(Value::Array(grid));
                // Only the first layer: the rest repeat the layout and would swamp the reply.
                break;
            }
            o["columns_axis"] = col_axis;
            o["rows_axis"] = row_axis;
            o["layers_total"] = json!(pages);
            o["table"] = layers.into_iter().next().unwrap_or(Value::Null);
        }
    }
    o
}

/// Tool list with JSON-Schema inputs (also used for MCP tools/list).
pub fn tool_list() -> Value {
    let path = json!({"type": "string", "description": "Absolute path of a Haltech .hlgzip (or .hlg) log file."});
    let units = json!({"type": "string", "enum": ["metric", "imperial"], "description": "Units for values (default metric)."});
    let channel = json!({"description": "Channel id (number) or name (text, exact or a unique part)."});
    json!([
        {"name": "list_logs", "description": "List Haltech log files (.hlgzip/.hlg) in a folder and its sub-folders, newest first, with size and date.",
         "inputSchema": {"type": "object", "properties": {"folder": {"type": "string", "description": "Absolute folder path."}, "limit": {"type": "integer", "default": 200}}, "required": ["folder"]}},
        {"name": "log_info", "description": "Decrypt and summarise a log: start time, ECU serial, log number, duration, logging groups and sample rates, channel count, bundled tune name, notes.",
         "inputSchema": {"type": "object", "properties": {"path": path}, "required": ["path"]}},
        {"name": "list_channels", "description": "Channels logged in the file with id, name, unit, sample count and min/max in real units. Optional text filter.",
         "inputSchema": {"type": "object", "properties": {"path": path, "filter": {"type": "string"}, "units": units}, "required": ["path"]}},
        {"name": "channel_data", "description": "Time series of one or more channels in real units between start_s and end_s (seconds from log start), thinned to at most max_points per channel. Invalid readings are null.",
         "inputSchema": {"type": "object", "properties": {"path": path, "channels": {"type": "array", "items": channel}, "start_s": {"type": "number"}, "end_s": {"type": "number"}, "max_points": {"type": "integer", "default": 1000}, "units": units}, "required": ["path", "channels"]}},
        {"name": "channel_stats", "description": "Min, max, mean and time of min/max for channels over a time range.",
         "inputSchema": {"type": "object", "properties": {"path": path, "channels": {"type": "array", "items": channel}, "start_s": {"type": "number"}, "end_s": {"type": "number"}, "units": units}, "required": ["path", "channels"]}},
        {"name": "values_at", "description": "Every channel's value (or the listed ones) at one moment, in real units.",
         "inputSchema": {"type": "object", "properties": {"path": path, "time_s": {"type": "number"}, "channels": {"type": "array", "items": channel}, "units": units}, "required": ["path", "time_s"]}},
        {"name": "find_pulls", "description": "Full-throttle pulls that stay in one gear. Defaults: throttle ≥ 85 %, ≥ 1.5 s, RPM climb ≥ 1200, dips < 0.1 s ignored.",
         "inputSchema": {"type": "object", "properties": {"path": path, "min_throttle": {"type": "number"}, "min_duration": {"type": "number"}, "min_rpm_rise": {"type": "number"}, "dip_tolerance": {"type": "number"}, "sort": {"type": "string", "enum": ["time", "longest"]}}, "required": ["path"]}},
        {"name": "dyno", "description": "Virtual dyno for one pull (number from find_pulls): peak wheel power/torque and a curve every rpm_step RPM with power, torque, MAP, lambda and ignition. Optional vehicle overrides (weight_lbs, occupant_lbs, tire_diameter_in, final_drive, gears, drag_cd, frontal_area_sqft, dyno_type Dynojet|Mustang|VirtualDyno|Custom, custom_factor, smoothing 0-10, gearing EcuTune|LoggedSpeed|Manual) and known_peak_hp to scale to a real dyno sheet.",
         "inputSchema": {"type": "object", "properties": {"path": path, "pull": {"type": "integer"}, "vehicle": {"type": "object"}, "known_peak_hp": {"type": "number"}, "rpm_step": {"type": "number", "default": 100}, "min_throttle": {"type": "number"}, "min_duration": {"type": "number"}, "min_rpm_rise": {"type": "number"}}, "required": ["path", "pull"]}},
        {"name": "tune_info", "description": "The tune bundled in the log: profile name and notes, firmware version, ECU serial, which ECU definition file named the settings, the gear ratios set up for gear detection, and the sections with setting counts.",
         "inputSchema": {"type": "object", "properties": {"path": path, "definitions_dir": {"type": "string"}}, "required": ["path"]}},
        {"name": "tune_settings", "description": "Read-only list of ECU settings from the bundled tune, with values in real units. Filter by text and/or section; paged with offset/limit.",
         "inputSchema": {"type": "object", "properties": {"path": path, "search": {"type": "string"}, "section": {"type": "string"}, "include_internal": {"type": "boolean", "default": false}, "offset": {"type": "integer", "default": 0}, "limit": {"type": "integer", "default": 100}, "units": units}, "required": ["path"]}},
        {"name": "tune_setting", "description": "One ECU setting in full by id or name: description, choices, and for tables the grid with its row/column axes.",
         "inputSchema": {"type": "object", "properties": {"path": path, "setting": {"description": "Setting id (number) or name."}, "units": units}, "required": ["path", "setting"]}},
        {"name": "folder_logs", "description": "Logs in a folder (and sub-folders) with the date and log number read from each file name; optional filter from_date (YYYY-MM-DD) or from_log_number.",
         "inputSchema": {"type": "object", "properties": {"folder": {"type": "string"}, "recursive": {"type": "boolean", "default": true}, "from_date": {"type": "string"}, "from_log_number": {"type": "integer"}}, "required": ["folder"]}},
        {"name": "list_checks", "description": "The built-in check library: id, name, severity, what it finds, the rule (channel, threshold, condition, duration) and whether it has a fix action.",
         "inputSchema": {"type": "object", "properties": {}}},
        {"name": "run_checks", "description": "Run checks over the logs in a folder (filter like folder_logs). Returns, per check, how many logs failed/passed and the failing files with what was found. Optional check_ids to run only some, or checks (full check definitions as returned by list_checks) to run your own.",
         "inputSchema": {"type": "object", "properties": {"folder": {"type": "string"}, "recursive": {"type": "boolean", "default": true}, "from_date": {"type": "string"}, "from_log_number": {"type": "integer"}, "check_ids": {"type": "array", "items": {"type": "string"}}, "checks": {"type": "array"}, "max_files_per_check": {"type": "integer", "default": 50}}, "required": ["folder"]}},
        {"name": "knock_threshold_table", "description": "Build a Knock Threshold Table from the logs in a folder (filter like folder_logs): the logged knock signal averaged on the tune's own Knock Threshold Table grid (RPM × manifold pressure, samples the ECU already called knock left out) plus margin_db (default 5). Cells without enough data keep the tune's value. Returns the axes, the tune's table, the averages, the suggested table and paste_text: tab-separated rows to paste into NSP's table (select its top-left cell, Ctrl+V), laid out as NSP shows it (default: pressure across the top, highest RPM at the top; swap/high_at_top change that).",
         "inputSchema": {"type": "object", "properties": {"folder": {"type": "string"}, "recursive": {"type": "boolean", "default": true}, "from_date": {"type": "string"}, "from_log_number": {"type": "integer"}, "margin_db": {"type": "number", "default": 5.0}, "swap": {"type": "boolean", "default": false}, "high_at_top": {"type": "boolean", "default": true}}, "required": ["folder"]}},
        {"name": "check_log", "description": "Whether Haltech NSP can open one log and what's wrong if not (slow-group clock offset, missing dates, damaged records).",
         "inputSchema": {"type": "object", "properties": {"path": path}, "required": ["path"]}},
        {"name": "repair_logs", "description": "Repair logs so Haltech NSP opens them again (removes the slow-group clock offset, fills missing header dates from the file name). CHANGES FILES: each is fixed in place after its original is copied to a 'DynoLens backup' folder in root (default: the file's folder). Give paths, or folder (+ filter) to repair every log there that needs it. Use output_path with a single path to write a copy instead.",
         "inputSchema": {"type": "object", "properties": {"paths": {"type": "array", "items": {"type": "string"}}, "folder": {"type": "string"}, "recursive": {"type": "boolean", "default": true}, "from_date": {"type": "string"}, "from_log_number": {"type": "integer"}, "root": {"type": "string"}, "output_path": {"type": "string"}}}},
        {"name": "list_backups", "description": "Files DynoLens changed under a folder (or one file's status): where the original backup is, when it was changed, and whether it can be reverted.",
         "inputSchema": {"type": "object", "properties": {"folder": {"type": "string"}, "path": {"type": "string"}}}},
        {"name": "revert_to_backup", "description": "CHANGES FILES: put files back exactly as they were before DynoLens changed them, from their recorded backups (the current version is backed up first, and the restore is checked). Give paths, or folder to revert every changed file there.",
         "inputSchema": {"type": "object", "properties": {"paths": {"type": "array", "items": {"type": "string"}}, "folder": {"type": "string"}}}},
        {"name": "export_csv", "description": "Write the log as a CSV in the layout Haltech NSP uses. Writes the file at output_path.",
         "inputSchema": {"type": "object", "properties": {"path": path, "output_path": {"type": "string", "description": "Absolute path of the .csv to write."}}, "required": ["path", "output_path"]}}
    ])
}

fn time_range(a: &Value, log: &Log) -> (f64, f64) {
    (arg_f64(a, "start_s").unwrap_or(0.0), arg_f64(a, "end_s").unwrap_or(log.duration()))
}

/// Run one tool. Errors come back as text the caller can show.
pub fn call(session: &mut Session, name: &str, a: &Value) -> Result<Value, String> {
    match name {
        "list_logs" => {
            let folder = arg_str(a, "folder").ok_or("Missing \"folder\".")?;
            let limit = a.get("limit").and_then(|v| v.as_u64()).unwrap_or(200) as usize;
            let mut files = Vec::new();
            let mut stack = vec![PathBuf::from(folder)];
            while let Some(d) = stack.pop() {
                let Ok(rd) = std::fs::read_dir(&d) else { continue };
                for e in rd.flatten() {
                    let p = e.path();
                    if p.is_dir() {
                        stack.push(p);
                    } else if p.extension().map(|x| x.eq_ignore_ascii_case("hlgzip") || x.eq_ignore_ascii_case("hlg")).unwrap_or(false) {
                        let md = e.metadata().ok();
                        let modified = md.as_ref().and_then(|m| m.modified().ok());
                        files.push((p, md.map(|m| m.len()).unwrap_or(0), modified));
                    }
                }
            }
            files.sort_by(|a, b| b.2.cmp(&a.2));
            let total = files.len();
            let list: Vec<Value> = files
                .into_iter()
                .take(limit)
                .map(|(p, size, m)| {
                    let modified = m.map(|t| chrono::DateTime::<chrono::Local>::from(t).format("%Y-%m-%d %H:%M:%S").to_string());
                    json!({"path": p.to_string_lossy(), "bytes": size, "modified": modified})
                })
                .collect();
            Ok(json!({"total": total, "logs": list}))
        }
        "log_info" => {
            let log = session.log(a)?;
            let groups: Vec<Value> = log
                .groups
                .iter()
                .enumerate()
                .filter(|(_, g)| !g.times.is_empty())
                .map(|(i, g)| {
                    let span = g.times.last().unwrap() - g.times[0];
                    json!({"group": i, "channels": g.ids.len(), "samples": g.times.len(), "samples_per_second": num(if span > 0.0 { (g.times.len() - 1) as f64 / span } else { 0.0 })})
                })
                .collect();
            Ok(json!({
                "file": log.path, "log_inside": log.hlg_name, "start": log.start, "ecu_serial": log.serial,
                "log_number": log.log_number, "duration_s": num(log.duration()), "channels": log.channels.len(),
                "groups": groups, "bundled_tune": log.bundled_map.as_ref().map(|m| m.0.clone()), "notes": log.notes,
            }))
        }
        "list_channels" => {
            let log = session.log(a)?;
            let sys = units(a);
            let f = arg_str(a, "filter").unwrap_or("").to_lowercase();
            let list: Vec<Value> = (0..log.channels.len())
                .filter(|&i| f.is_empty() || log.channels[i].name.to_lowercase().contains(&f) || log.channels[i].short_name.to_lowercase().contains(&f))
                .map(|i| channel_json(&log, i, sys, true))
                .collect();
            Ok(json!({"count": list.len(), "channels": list}))
        }
        "channel_data" | "channel_stats" => {
            let log = session.log(a)?;
            let sys = units(a);
            let chs = a.get("channels").and_then(|v| v.as_array()).ok_or("Missing \"channels\" (a list of ids or names).")?;
            let (t0, t1) = time_range(a, &log);
            let max_points = a.get("max_points").and_then(|v| v.as_u64()).unwrap_or(1000).max(2) as usize;
            let mut out = Vec::new();
            for q in chs {
                let i = find_channel(&log, q)?;
                let conv = Converter::for_type(log.channels[i].unit_type, sys);
                let times = log.times(i);
                let raw = log.raw(i);
                let idx: Vec<usize> = (0..times.len()).filter(|&k| times[k] >= t0 && times[k] <= t1).collect();
                let mut o = channel_json(&log, i, sys, false);
                if name == "channel_data" {
                    let step = (idx.len() as f64 / max_points as f64).ceil().max(1.0) as usize;
                    let pick: Vec<usize> = idx.iter().step_by(step).copied().collect();
                    o["thinned_every"] = json!(step);
                    o["t"] = json!(pick.iter().map(|&k| num(times[k])).collect::<Vec<_>>());
                    o["v"] = json!(pick.iter().map(|&k| num(conv.convert_raw(raw[k]))).collect::<Vec<_>>());
                } else {
                    let vals: Vec<(f64, f64)> = idx.iter().map(|&k| (times[k], conv.convert_raw(raw[k]))).filter(|x| x.1.is_finite()).collect();
                    if let (Some(mn), Some(mx)) = (
                        vals.iter().cloned().min_by(|a, b| a.1.partial_cmp(&b.1).unwrap()),
                        vals.iter().cloned().max_by(|a, b| a.1.partial_cmp(&b.1).unwrap()),
                    ) {
                        let mean = vals.iter().map(|x| x.1).sum::<f64>() / vals.len() as f64;
                        o["min"] = num(mn.1);
                        o["min_at_s"] = num(mn.0);
                        o["max"] = num(mx.1);
                        o["max_at_s"] = num(mx.0);
                        o["mean"] = num(mean);
                        o["valid_samples"] = json!(vals.len());
                    }
                }
                out.push(o);
            }
            Ok(json!({"start_s": num(t0), "end_s": num(t1), "channels": out}))
        }
        "values_at" => {
            let log = session.log(a)?;
            let sys = units(a);
            let t = arg_f64(a, "time_s").ok_or("Missing \"time_s\".")?;
            let which: Vec<usize> = match a.get("channels").and_then(|v| v.as_array()) {
                Some(l) => l.iter().map(|q| find_channel(&log, q)).collect::<Result<_, _>>()?,
                None => (0..log.channels.len()).collect(),
            };
            let vals: Vec<Value> = which
                .iter()
                .map(|&i| {
                    let conv = Converter::for_type(log.channels[i].unit_type, sys);
                    json!({"id": log.channels[i].id, "name": log.channels[i].name, "value": num(log.raw_at(i, t).map(|r| conv.convert_raw(r)).unwrap_or(f64::NAN)), "unit": conv.unit})
                })
                .collect();
            Ok(json!({"time_s": num(t), "values": vals}))
        }
        "find_pulls" => {
            let log = session.log(a)?;
            let pick = ChannelPick::auto(&log);
            let mut ps = pulls::find_pulls(&log, &pick, &pull_options(a))?;
            if arg_str(a, "sort") == Some("longest") {
                ps.sort_by(|x, y| y.duration().partial_cmp(&x.duration()).unwrap());
            }
            let used = |c: Option<usize>| c.map(|i| log.channels[i].name.clone());
            Ok(json!({
                "count": ps.len(),
                "channels_used": {"rpm": used(pick.rpm), "throttle": used(pick.throttle), "gear": used(pick.gear), "speed": used(pick.speed), "map": used(pick.map)},
                "pulls": ps.iter().map(pull_json).collect::<Vec<_>>()
            }))
        }
        "dyno" => {
            let log = session.log(a)?;
            let pick = ChannelPick::auto(&log);
            let ps = pulls::find_pulls(&log, &pick, &pull_options(a))?;
            let n = a.get("pull").and_then(|v| v.as_u64()).ok_or("Missing \"pull\" (a pull number from find_pulls).")? as usize;
            let p = ps.iter().find(|p| p.number == n).ok_or_else(|| format!("No pull {n}; this log has {} pulls.", ps.len()))?;
            let mut car = vehicle(a)?;
            car.ecu = session.tune(a).ok().and_then(|t| t.gearing.clone());
            let mut r = dyno::calculate(&log, &pick, p, &car)?;
            if let Some(k) = arg_f64(a, "known_peak_hp").filter(|k| *k > 0.0) {
                if r.peak_hp > 0.0 {
                    car.custom_factor = car.dyno_type.factor(car.custom_factor) * k / r.peak_hp;
                    car.dyno_type = dyno::DynoType::Custom;
                    r = dyno::calculate(&log, &pick, p, &car)?;
                }
            }
            let step = arg_f64(a, "rpm_step").unwrap_or(100.0).max(25.0);
            let mut next = f64::NEG_INFINITY;
            let mut curve = Vec::new();
            for c in &r.points {
                if c.rpm >= next {
                    curve.push(json!({"rpm": c.rpm, "whp": num(c.hp), "torque_lbft": num(c.torque_lbft), "map_psi_gauge": num(c.boost_psi), "lambda": num(c.lambda), "ignition_deg": num(c.ignition)}));
                    next = c.rpm + step - 1e-6;
                }
            }
            Ok(json!({
                "pull": pull_json(p),
                "peak_whp": num(r.peak_hp), "peak_whp_rpm": num(r.peak_hp_rpm),
                "peak_torque_lbft": num(r.peak_tq), "peak_torque_rpm": num(r.peak_tq_rpm),
                "peak_kw": num(r.peak_hp * 0.745699872), "peak_torque_nm": num(r.peak_tq * 1.355818),
                "avg_lambda": num(r.avg_lambda), "duration_s": num(r.duration),
                "overall_ratio": num(r.total_ratio), "ratio_source": r.ratio_source,
                "dyno_factor": num(car.dyno_type.factor(car.custom_factor)),
                "vehicle": serde_json::to_value(&car).unwrap_or(Value::Null),
                "curve": curve,
            }))
        }
        "tune_info" => {
            let t = session.tune(a)?;
            let mut sections: Vec<(String, usize)> = Vec::new();
            for e in t.entries.iter().filter(|e| !e.internal) {
                match sections.iter_mut().find(|s| s.0 == e.module) {
                    Some(s) => s.1 += 1,
                    None => sections.push((e.module.clone(), 1)),
                }
            }
            Ok(json!({
                "profile_name": t.meta.profile_name, "profile_description": t.meta.profile_description,
                "firmware": tune::short_version(&t.meta.version), "ecu_serial": t.meta.serial,
                "definition_file": t.definition, "settings": t.entries.len(),
                "ecu_gearing": t.gearing.as_ref().map(|g| json!({"kind": g.kind, "unit": g.unit(), "gears": g.gears})),
                "sections": sections.iter().map(|(s, n)| json!({"section": s, "settings": n})).collect::<Vec<_>>(),
            }))
        }
        "tune_settings" => {
            let t = session.tune(a)?;
            let sys = units(a);
            let q = arg_str(a, "search").unwrap_or("").to_lowercase();
            let sec = arg_str(a, "section").map(|s| s.to_lowercase());
            let inc = arg_bool(a, "include_internal", false);
            let offset = a.get("offset").and_then(|v| v.as_u64()).unwrap_or(0) as usize;
            let limit = a.get("limit").and_then(|v| v.as_u64()).unwrap_or(100).clamp(1, 2000) as usize;
            let hits: Vec<&TuneEntry> = t
                .entries
                .iter()
                .filter(|e| inc || !e.internal)
                .filter(|e| sec.as_ref().map(|s| e.module.to_lowercase() == *s).unwrap_or(true))
                .filter(|e| q.is_empty() || e.name.to_lowercase().contains(&q) || e.description.to_lowercase().contains(&q))
                .collect();
            Ok(json!({
                "total": hits.len(), "offset": offset,
                "settings": hits.iter().skip(offset).take(limit).map(|e| entry_json(e, sys, false)).collect::<Vec<_>>()
            }))
        }
        "tune_setting" => {
            let t = session.tune(a)?;
            let sys = units(a);
            let q = a.get("setting").ok_or("Missing \"setting\" (id or name).")?;
            let id = q.as_u64().or_else(|| q.as_str().and_then(|s| s.trim().parse().ok()));
            let e = match id {
                Some(id) => t.entries.iter().find(|e| e.id as u64 == id),
                None => {
                    let s = q.as_str().unwrap_or("").to_lowercase();
                    t.entries.iter().find(|e| e.name.to_lowercase() == s).or_else(|| t.entries.iter().find(|e| e.name.to_lowercase().contains(&s)))
                }
            }
            .ok_or("No setting matches. Use tune_settings to search.")?;
            Ok(entry_json(e, sys, true))
        }
        "export_csv" => {
            let p = need_path(a)?;
            let out = arg_str(a, "output_path").ok_or("Missing \"output_path\".")?;
            let s = crate::csv_export::export(&p, Path::new(out))?;
            Ok(json!({"written": out, "rows": s.rows, "channels": s.channels, "note": s.note}))
        }
        "folder_logs" => {
            let files = folder_files(a)?;
            Ok(json!({"count": files.len(), "logs": files.iter().map(|f| json!({"path": f.path.to_string_lossy(), "date": f.date.map(|d| d.to_string()), "log_number": f.log_number, "log_number_end": f.log_number_end, "kind": f.kind, "bytes": f.bytes})).collect::<Vec<_>>()}))
        }
        "list_checks" => Ok(json!({"checks": crate::checks::builtin_checks().iter().map(|c| {
            let mut v = serde_json::to_value(c).unwrap_or(Value::Null);
            v["has_fix_action"] = json!(c.action().is_some());
            v
        }).collect::<Vec<_>>()})),
        "run_checks" => {
            let files = folder_files(a)?;
            let mut defs = match a.get("checks") {
                Some(v) => serde_json::from_value::<Vec<crate::checks::CheckDef>>(v.clone()).map_err(|e| format!("Bad checks: {e}"))?,
                None => crate::checks::builtin_checks(),
            };
            if let Some(ids) = a.get("check_ids").and_then(|v| v.as_array()) {
                let ids: Vec<&str> = ids.iter().filter_map(|x| x.as_str()).collect();
                defs.retain(|c| ids.contains(&c.id.as_str()));
            }
            let max = a.get("max_files_per_check").and_then(|v| v.as_u64()).unwrap_or(50) as usize;
            let results: Vec<crate::checks::FileResult> = files.iter().map(|f| crate::checks::check_file(f, &defs)).collect();
            let per: Vec<Value> = defs.iter().filter(|c| c.enabled).map(|c| {
                let t = crate::checks::tally(&results, &c.id);
                let failing: Vec<Value> = results.iter().filter_map(|r| r.outcomes.iter().find(|(id, _)| id == &c.id).and_then(|(_, o)| match o {
                    crate::checks::Outcome::Fail { message, at_s, fixable } => Some(json!({"path": r.file.path.to_string_lossy(), "log_number": r.file.log_number, "date": r.file.date.map(|d| d.to_string()), "found": message, "at_s": at_s, "fixable": fixable})),
                    _ => None,
                })).take(max).collect();
                json!({"id": c.id, "name": c.name, "severity": c.severity, "failed": t.failed, "fixable": t.fixable, "passed": t.passed, "not_applicable": t.not_applicable, "errors": t.errors, "failing_files": failing})
            }).collect();
            Ok(json!({"logs_checked": results.len(), "checks": per}))
        }
        "knock_threshold_table" => {
            let mut files = folder_files(a)?;
            files.sort_by(|x, y| y.date.cmp(&x.date).then(y.log_number.cmp(&x.log_number)));
            let margin = arg_f64(a, "margin_db").unwrap_or(5.0);
            let layout = crate::knock::PasteLayout { swap: arg_bool(a, "swap", false), high_at_top: arg_bool(a, "high_at_top", true) };
            let defs: Vec<crate::checks::CheckDef> = crate::checks::builtin_checks().into_iter().filter(|c| c.id == "knock-threshold").collect();
            let results: Vec<crate::checks::FileResult> = files.iter().map(|f| crate::checks::check_file(f, &defs)).collect();
            let Some((g, used, skipped)) = crate::knock::combine(results.iter().filter_map(|r| r.knock.as_ref())) else {
                return Err("None of these logs has a knock signal with the engine running and a tune with a Knock Threshold Table.".into());
            };
            let suggested = g.suggested(margin);
            let avg: Vec<Vec<Value>> = (0..g.rows.len()).map(|r| (0..g.cols.len()).map(|c| g.average(r, c).map(|v| json!((v * 10.0).round() / 10.0)).unwrap_or(Value::Null)).collect()).collect();
            Ok(json!({
                "logs_checked": results.len(), "logs_used": used, "logs_with_other_table_axes": skipped,
                "samples": g.samples, "knock_samples_left_out": g.knock_samples, "sensors": g.sensors,
                "rows_axis": {"channel": g.row_name, "unit": g.row_unit, "values": g.rows},
                "columns_axis": {"channel": g.col_name, "unit": g.col_unit, "values": g.cols},
                "tune_table": g.tune, "average_signal": avg, "margin_db": margin, "suggested_table": suggested,
                "paste_text": crate::knock::paste_text(&g, &suggested, layout),
            }))
        }
        "check_log" => {
            let p = need_path(a)?;
            let u = hlg::unpack(&p)?;
            let d = crate::repair::diagnose(&u.hlg);
            Ok(json!({"nsp_can_open": d.nsp_readable(), "repair_fixes_it": d.repair_fixes_nsp(), "summary": d.summary(), "details": d}))
        }
        "repair_logs" => {
            let mut paths: Vec<PathBuf> = a.get("paths").and_then(|v| v.as_array()).map(|v| v.iter().filter_map(|x| x.as_str()).map(PathBuf::from).collect()).unwrap_or_default();
            let folder_root = arg_str(a, "folder").map(PathBuf::from);
            if paths.is_empty() {
                if folder_root.is_none() {
                    return Err("Give \"paths\" or a \"folder\".".into());
                }
                for f in folder_files(a)? {
                    if let Ok(u) = hlg::unpack(&f.path) {
                        let d = crate::repair::diagnose(&u.hlg);
                        if d.repair_fixes_nsp() || (d.headers_without_date > 0 && !d.empty() && f.date.is_some()) {
                            paths.push(f.path.clone());
                        }
                    }
                }
            }
            if let Some(out) = arg_str(a, "output_path") {
                if paths.len() != 1 {
                    return Err("output_path works with exactly one path.".into());
                }
                let r = crate::repair::repair_to(&paths[0], Path::new(out))?;
                return Ok(json!({"repaired": [r]}));
            }
            let root_arg = arg_str(a, "root").map(PathBuf::from).or(folder_root);
            let mut done = Vec::new();
            let mut failed = Vec::new();
            for p in &paths {
                let root = root_arg.clone().unwrap_or_else(|| p.parent().map(|x| x.to_path_buf()).unwrap_or_default());
                match crate::repair::repair_in_place(p, &root) {
                    Ok(r) => done.push(json!({"file": r.file, "backup": r.backup, "timestamps_fixed": r.stats.timestamps_fixed, "header_dates_filled": r.stats.header_dates_filled, "nsp_can_open_now": r.after.nsp_readable()})),
                    Err(e) => failed.push(json!({"file": p.to_string_lossy(), "error": e})),
                }
            }
            for p in done.iter().filter_map(|d| d["file"].as_str()) {
                session.logs.remove(p);
                session.tunes.remove(p);
            }
            Ok(json!({"repaired": done, "not_repaired": failed}))
        }
        "list_backups" => {
            let list: Vec<crate::backup::Status> = match (arg_str(a, "path"), arg_str(a, "folder")) {
                (Some(p), _) => crate::backup::status(Path::new(p)).into_iter().collect(),
                (None, Some(f)) => crate::backup::list(Path::new(f)),
                _ => return Err("Give \"folder\" or \"path\".".into()),
            };
            Ok(json!({"count": list.len(), "files": list.iter().map(|s| {
                let mut v = serde_json::to_value(s).unwrap_or(Value::Null);
                v["can_revert"] = json!(s.can_revert());
                v
            }).collect::<Vec<_>>()}))
        }
        "revert_to_backup" => {
            let mut paths: Vec<PathBuf> = a.get("paths").and_then(|v| v.as_array()).map(|v| v.iter().filter_map(|x| x.as_str()).map(PathBuf::from).collect()).unwrap_or_default();
            if paths.is_empty() {
                let f = arg_str(a, "folder").ok_or("Give \"paths\" or a \"folder\".")?;
                paths = crate::backup::list(Path::new(f)).into_iter().filter(|s| s.can_revert()).map(|s| s.file).collect();
            }
            let mut done = Vec::new();
            let mut failed = Vec::new();
            for p in &paths {
                match crate::backup::revert(p) {
                    Ok(m) => done.push(json!({"file": p.to_string_lossy(), "result": m})),
                    Err(e) => failed.push(json!({"file": p.to_string_lossy(), "error": e})),
                }
                let k = p.to_string_lossy().to_string();
                session.logs.remove(&k);
                session.tunes.remove(&k);
            }
            Ok(json!({"reverted": done, "not_reverted": failed}))
        }
        other => Err(format!("Unknown tool \"{other}\". Run the \"tools\" command to list them.")),
    }
}

fn folder_files(a: &Value) -> Result<Vec<crate::workspace::LogFile>, String> {
    let folder = arg_str(a, "folder").ok_or("Missing \"folder\".")?;
    let filter = if let Some(d) = arg_str(a, "from_date") {
        crate::workspace::Filter::FromDate(chrono::NaiveDate::parse_from_str(d.trim(), "%Y-%m-%d").map_err(|_| "from_date must be YYYY-MM-DD".to_string())?)
    } else if let Some(n) = a.get("from_log_number").and_then(|v| v.as_u64()) {
        crate::workspace::Filter::FromLogNumber(n as u32)
    } else {
        crate::workspace::Filter::All
    };
    let files = crate::workspace::scan(Path::new(folder), arg_bool(a, "recursive", true));
    Ok(files.into_iter().filter(|f| filter.keeps(f)).collect())
}

/// `dynolens call <tool> [json]`
pub fn run_cli(args: &[String]) -> i32 {
    let mut s = Session::default();
    let Some(name) = args.first() else {
        eprintln!("usage: dynolens call <tool> [json-arguments]   (dynolens tools lists them)");
        return 2;
    };
    let a: Value = match args.get(1) {
        Some(t) => match serde_json::from_str(t) {
            Ok(v) => v,
            Err(e) => {
                println!("{}", json!({"error": format!("Arguments are not valid JSON: {e}")}));
                return 2;
            }
        },
        None => json!({}),
    };
    match call(&mut s, name, &a) {
        Ok(v) => {
            println!("{}", serde_json::to_string_pretty(&v).unwrap_or_default());
            0
        }
        Err(e) => {
            println!("{}", json!({"error": e}));
            1
        }
    }
}

/// MCP server over stdio (newline-delimited JSON-RPC 2.0).
pub fn run_mcp() {
    let mut session = Session::default();
    let stdin = std::io::stdin();
    let mut out = std::io::stdout();
    for line in stdin.lock().lines() {
        let Ok(line) = line else { break };
        if line.trim().is_empty() {
            continue;
        }
        let msg: Value = match serde_json::from_str(&line) {
            Ok(v) => v,
            Err(e) => {
                let _ = writeln!(out, "{}", json!({"jsonrpc": "2.0", "id": null, "error": {"code": -32700, "message": e.to_string()}}));
                let _ = out.flush();
                continue;
            }
        };
        let id = msg.get("id").cloned();
        let method = msg.get("method").and_then(|m| m.as_str()).unwrap_or("");
        let params = msg.get("params").cloned().unwrap_or(json!({}));
        let result: Result<Value, (i64, String)> = match method {
            "initialize" => Ok(json!({
                "protocolVersion": params.get("protocolVersion").and_then(|v| v.as_str()).unwrap_or(PROTOCOL_VERSION),
                "capabilities": {"tools": {"listChanged": false}},
                "serverInfo": {"name": SERVER_NAME, "version": env!("CARGO_PKG_VERSION")},
                "instructions": "Reads Haltech ECU data logs (.hlgzip/.hlg): channels, full-throttle pulls, a virtual dyno, the bundled tune's ECU settings, and Haltech-style CSV export. Start with list_logs or log_info; all times are seconds from the log start."
            })),
            "ping" => Ok(json!({})),
            "tools/list" => Ok(json!({"tools": tool_list()})),
            "tools/call" => {
                let name = params.get("name").and_then(|v| v.as_str()).unwrap_or("");
                let args = params.get("arguments").cloned().unwrap_or(json!({}));
                Ok(match call(&mut session, name, &args) {
                    Ok(v) => json!({"content": [{"type": "text", "text": serde_json::to_string(&v).unwrap_or_default()}], "structuredContent": v, "isError": false}),
                    Err(e) => json!({"content": [{"type": "text", "text": e}], "isError": true}),
                })
            }
            m if m.starts_with("notifications/") => continue,
            _ => Err((-32601, format!("Method not found: {method}"))),
        };
        let Some(id) = id else { continue };
        let reply = match result {
            Ok(r) => json!({"jsonrpc": "2.0", "id": id, "result": r}),
            Err((code, message)) => json!({"jsonrpc": "2.0", "id": id, "error": {"code": code, "message": message}}),
        };
        let _ = writeln!(out, "{reply}");
        let _ = out.flush();
    }
}

/// The JSON a person pastes into an AI tool's MCP settings.
pub fn mcp_config_snippet() -> String {
    let exe = std::env::current_exe().map(|p| p.to_string_lossy().to_string()).unwrap_or_else(|_| "dynolens.exe".into());
    serde_json::to_string_pretty(&json!({"mcpServers": {"dynolens": {"command": exe, "args": ["mcp"]}}})).unwrap_or_default()
}
