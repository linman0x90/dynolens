//! Knock threshold from the logs: how loud the knock sensors are when the engine isn't knocking,
//! averaged over the tune's own Knock Threshold Table grid (RPM × manifold pressure), plus a margin.
//!
//! Haltech's own advice for this table (channel 186 "Knock Threshold" description): tune the engine
//! so it isn't knocking, then set the table about 3–5 dB above the knock signal at every RPM and load.
//! Each knock-signal sample is spread over the four surrounding table cells by the same bilinear
//! weights the ECU uses to read the table, so every cell gets the average signal the ECU compared with
//! it. Samples the ECU already called knock (signal above the logged threshold) and samples with the
//! engine stopped are left out. Cells with no data keep the tune's value.

use crate::hlg::Log;
use crate::tune::{self, Definition, TuneEntry};
use crate::units::{Converter, UnitSystem};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, OnceLock};

/// The tune table this works on.
pub const TABLE_NAME: &str = "Knock Threshold Table";
/// Logged threshold the ECU used (dB); samples above it were knock, not background noise.
const THRESHOLD_CHANNEL: u16 = 186;
/// Engine running.
const MIN_RPM: f64 = 400.0;
/// A cell needs at least this much sample weight before its average is trusted.
pub const MIN_CELL_WEIGHT: f64 = 20.0;

/// Knock signal gathered on the tune's table grid for one or more logs.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct KnockGrid {
    /// Row axis (normally RPM), ascending as stored.
    pub rows: Vec<f64>,
    pub row_name: String,
    pub row_unit: String,
    /// Column axis (normally manifold pressure, kPa gauge in metric).
    pub cols: Vec<f64>,
    pub col_name: String,
    pub col_unit: String,
    /// The tune's table, dB, [row][col].
    pub tune: Vec<Vec<f64>>,
    /// Weighted sum of knock signal (dB) and the weights, [row][col].
    pub sum: Vec<Vec<f64>>,
    pub weight: Vec<Vec<f64>>,
    /// Knock-signal samples used, and how many were left out as knock.
    pub samples: usize,
    pub knock_samples: usize,
    /// Knock sensors that had a signal.
    pub sensors: Vec<String>,
}

impl KnockGrid {
    pub fn same_grid(&self, o: &KnockGrid) -> bool {
        self.rows == o.rows && self.cols == o.cols
    }
    /// Add another log's data (same grid only).
    pub fn add(&mut self, o: &KnockGrid) {
        for r in 0..self.rows.len() {
            for c in 0..self.cols.len() {
                self.sum[r][c] += o.sum[r][c];
                self.weight[r][c] += o.weight[r][c];
            }
        }
        self.samples += o.samples;
        self.knock_samples += o.knock_samples;
        for s in &o.sensors {
            if !self.sensors.contains(s) {
                self.sensors.push(s.clone());
            }
        }
    }
    /// Average signal of a cell, when it has enough data.
    pub fn average(&self, r: usize, c: usize) -> Option<f64> {
        let w = self.weight[r][c];
        (w >= MIN_CELL_WEIGHT).then(|| self.sum[r][c] / w)
    }
    /// The suggested table: average + margin where there is data, the tune's value elsewhere.
    pub fn suggested(&self, margin_db: f64) -> Vec<Vec<f64>> {
        (0..self.rows.len())
            .map(|r| (0..self.cols.len()).map(|c| round01(self.average(r, c).map(|a| a + margin_db).unwrap_or(self.tune[r][c]))).collect())
            .collect()
    }
    pub fn cells_with_data(&self) -> usize {
        (0..self.rows.len()).map(|r| (0..self.cols.len()).filter(|&c| self.average(r, c).is_some()).count()).sum()
    }
}

fn round01(v: f64) -> f64 {
    (v * 10.0).round() / 10.0
}

/// How a pasted table is laid out, to match how NSP shows the table.
#[derive(Clone, Copy, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct PasteLayout {
    /// NSP shows the table's row axis across the top (its "Swap Columns and Rows").
    pub swap: bool,
    /// NSP shows the vertical axis with its highest value at the top (NSP's default).
    pub high_at_top: bool,
}

impl Default for PasteLayout {
    fn default() -> Self {
        PasteLayout { swap: false, high_at_top: true }
    }
}

/// A table arranged the way NSP shows it: (top axis values, side axis values, cells [side][top]).
/// NSP (NSP.dll Table.CopyCellValuesToClipboard / paste) reads tab-separated values, one line per
/// displayed row, from the selected top-left cell, in its display units.
pub fn arrange(g: &KnockGrid, table: &[Vec<f64>], layout: PasteLayout) -> (Vec<f64>, Vec<f64>, Vec<Vec<f64>>) {
    let (top, mut side, mut cells): (Vec<f64>, Vec<f64>, Vec<Vec<f64>>) = if layout.swap {
        (g.rows.clone(), g.cols.clone(), (0..g.cols.len()).map(|c| (0..g.rows.len()).map(|r| table[r][c]).collect()).collect())
    } else {
        (g.cols.clone(), g.rows.clone(), table.to_vec())
    };
    if layout.high_at_top {
        side.reverse();
        cells.reverse();
    }
    (top, side, cells)
}

/// Tab-separated text for pasting into NSP's table (select its top-left cell, then Ctrl+V).
pub fn paste_text(g: &KnockGrid, table: &[Vec<f64>], layout: PasteLayout) -> String {
    let (_, _, cells) = arrange(g, table, layout);
    cells.iter().map(|row| row.iter().map(|v| format!("{v:.1}")).collect::<Vec<_>>().join("\t")).collect::<Vec<_>>().join("\n")
}

fn definition_cache() -> &'static Mutex<HashMap<PathBuf, Option<Arc<Definition>>>> {
    static C: OnceLock<Mutex<HashMap<PathBuf, Option<Arc<Definition>>>>> = OnceLock::new();
    C.get_or_init(|| Mutex::new(HashMap::new()))
}

/// The Knock Threshold Table from a log's bundled tune (needs NSP's definitions for its layout).
pub fn tune_table(map_bytes: &[u8]) -> Result<TuneEntry, String> {
    let map = tune::open_map(map_bytes)?;
    let dir = PathBuf::from(tune::DEFAULT_DEFINITIONS_DIR);
    let path = tune::find_definition(&dir, &map.meta).ok_or("NSP's definition for this ECU firmware isn't installed, so the tune's tables can't be read.")?;
    let def = {
        let mut cache = definition_cache().lock().unwrap();
        cache.entry(path.clone()).or_insert_with(|| tune::load_definition(&path).ok().map(Arc::new)).clone()
    }
    .ok_or("NSP's definition for this ECU firmware couldn't be read.")?;
    tune::build_entries(&map, Some(&def))
        .into_iter()
        .find(|e| e.name == TABLE_NAME && e.attr == 0 && e.is_table())
        .ok_or_else(|| format!("The tune has no {TABLE_NAME}."))
}

/// Weights of the two breakpoints around `x` (ends hold their value).
fn bracket(axis: &[f64], x: f64) -> [(usize, f64); 2] {
    let n = axis.len();
    if n == 1 || x <= axis[0] {
        return [(0, 1.0), (0, 0.0)];
    }
    if x >= axis[n - 1] {
        return [(n - 1, 1.0), (n - 1, 0.0)];
    }
    let i = axis.windows(2).position(|w| x >= w[0] && x < w[1]).unwrap_or(n - 2);
    let f = (x - axis[i]) / (axis[i + 1] - axis[i]);
    [(i, 1.0 - f), (i + 1, f)]
}

/// Gather a log's knock signal on the tune table's grid.
pub fn gather(log: &Log, table: &TuneEntry) -> Result<KnockGrid, String> {
    let axis = |a: &Option<(Vec<i64>, Option<u16>, String)>| -> Option<(Vec<f64>, String, String)> {
        let (v, u, name) = a.as_ref()?;
        let c = u.map(|u| Converter::for_type(u, UnitSystem::Metric)).unwrap_or_else(Converter::identity);
        Some((v.iter().map(|&x| c.convert(x as f64)).collect(), name.clone(), c.unit.to_string()))
    };
    let (rows, row_name, row_unit) = axis(&table.row_axis).ok_or("The tune's knock table has no row axis.")?;
    let (cols, col_name, col_unit) = axis(&table.col_axis).ok_or("The tune's knock table has no column axis.")?;
    let (nr, nc) = (rows.len(), cols.len());
    // Stored as [layer][row][column], the first layer first (as the tune tools read it).
    let per_row = match table.dims.len() {
        3 => table.dims[2],
        2 => table.dims[1],
        _ => nc,
    };
    if nr == 0 || nc == 0 || nc > per_row || (nr - 1) * per_row + nc > table.raw.len() {
        return Err("The tune's knock table has an unexpected size.".into());
    }
    let conv = table.converter(UnitSystem::Metric);
    let tune: Vec<Vec<f64>> = (0..nr).map(|r| (0..nc).map(|c| round01(conv.convert(table.raw[r * per_row + c] as f64))).collect()).collect();

    let find = |name: &str| log.channel_by_name(name);
    let row_ch = find(&row_name).ok_or_else(|| format!("\"{row_name}\" isn't in this log."))?;
    let col_ch = find(&col_name).ok_or_else(|| format!("\"{col_name}\" isn't in this log."))?;
    let rpm_ch = log.channel_by_name("RPM").or_else(|| log.channel_by_id(384));
    let thr_ch = log.channel_by_id(THRESHOLD_CHANNEL);
    let sensors: Vec<usize> = (0..log.channels.len())
        .filter(|&i| {
            let n = &log.channels[i].name;
            n.starts_with("Knock Sensor ") && n.ends_with(" Knock Signal") && log.raw(i).iter().any(|&v| v != 0)
        })
        .collect();
    if sensors.is_empty() {
        return Err("No knock sensor signal was logged.".into());
    }
    let mconv = |i: usize| Converter::for_type(log.channels[i].unit_type, UnitSystem::Metric);
    let (rc, cc) = (mconv(row_ch), mconv(col_ch));
    let mut g = KnockGrid {
        rows,
        row_name,
        row_unit,
        cols,
        col_name,
        col_unit,
        tune,
        sum: vec![vec![0.0; nc]; nr],
        weight: vec![vec![0.0; nc]; nr],
        sensors: sensors.iter().map(|&i| log.channels[i].name.clone()).collect(),
        ..Default::default()
    };
    for &s in &sensors {
        let sc = mconv(s);
        let tc = thr_ch.map(mconv);
        let rpmc = rpm_ch.map(mconv);
        for (k, &t) in log.times(s).iter().enumerate() {
            let db = sc.convert_raw(log.raw(s)[k]);
            if !db.is_finite() || db <= 0.0 {
                continue;
            }
            if let (Some(i), Some(c)) = (rpm_ch, rpmc) {
                match log.raw_at(i, t).map(|v| c.convert_raw(v)) {
                    Some(rpm) if rpm >= MIN_RPM => {}
                    _ => continue,
                }
            }
            if let (Some(i), Some(c)) = (thr_ch, tc) {
                if let Some(th) = log.raw_at(i, t).map(|v| c.convert_raw(v)) {
                    if th > 0.0 && db > th {
                        g.knock_samples += 1;
                        continue;
                    }
                }
            }
            let (Some(x), Some(y)) = (log.raw_at(row_ch, t).map(|v| rc.convert_raw(v)), log.raw_at(col_ch, t).map(|v| cc.convert_raw(v))) else { continue };
            if !x.is_finite() || !y.is_finite() {
                continue;
            }
            for (ri, rw) in bracket(&g.rows, x) {
                for (ci, cw) in bracket(&g.cols, y) {
                    let w = rw * cw;
                    if w > 0.0 {
                        g.sum[ri][ci] += w * db;
                        g.weight[ri][ci] += w;
                    }
                }
            }
            g.samples += 1;
        }
    }
    if g.samples == 0 {
        return Err("The engine wasn't running while the knock signal was logged.".into());
    }
    Ok(g)
}

/// Combine several logs' grids: the grid of `newest` and every other grid with the same axes.
pub fn combine<'a>(grids: impl IntoIterator<Item = &'a KnockGrid>) -> Option<(KnockGrid, usize, usize)> {
    let mut out: Option<KnockGrid> = None;
    let (mut used, mut skipped) = (0, 0);
    for g in grids {
        match &mut out {
            None => {
                out = Some(g.clone());
                used = 1;
            }
            Some(o) if o.same_grid(g) => {
                o.add(g);
                used += 1;
            }
            Some(_) => skipped += 1,
        }
    }
    out.map(|o| (o, used, skipped))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn grid() -> KnockGrid {
        KnockGrid {
            rows: vec![1000.0, 2000.0],
            cols: vec![-50.0, 0.0, 50.0],
            tune: vec![vec![10.0, 10.0, 10.0], vec![20.0, 20.0, 20.0]],
            sum: vec![vec![0.0; 3]; 2],
            weight: vec![vec![0.0; 3]; 2],
            ..Default::default()
        }
    }

    #[test]
    fn bracket_weights() {
        let a = [0.0, 10.0, 20.0];
        assert_eq!(bracket(&a, -5.0)[0], (0, 1.0));
        assert_eq!(bracket(&a, 25.0)[0], (2, 1.0));
        let b = bracket(&a, 12.5);
        assert_eq!(b[0].0, 1);
        assert!((b[0].1 - 0.75).abs() < 1e-9 && (b[1].1 - 0.25).abs() < 1e-9);
    }

    #[test]
    fn suggestion_and_paste_layout() {
        let mut g = grid();
        g.sum[0][0] = 30.0 * 12.0;
        g.weight[0][0] = 30.0;
        let s = g.suggested(5.0);
        assert_eq!(s[0][0], 17.0);
        assert_eq!(s[1][2], 20.0); // no data: the tune's value
        // NSP default: columns across, highest row value at the top.
        assert_eq!(paste_text(&g, &s, PasteLayout::default()), "20.0\t20.0\t20.0\n17.0\t10.0\t10.0");
        assert_eq!(paste_text(&g, &s, PasteLayout { swap: true, high_at_top: false }), "17.0\t20.0\n10.0\t20.0\n10.0\t20.0");
    }
}
