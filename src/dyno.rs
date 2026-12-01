//! Virtual dyno: power from how fast the car gains speed.
//! Same approach as the NSP_Dyno project: road speed from RPM and gearing, local-linear
//! (tricube LOESS) smoothing of speed over time to get acceleration, force = mass × accel +
//! aero drag, power = force × speed, times a dyno-brand factor.

use crate::hlg::Log;
use crate::pulls::{value_at, ChannelPick, Pull};
use crate::units::UnitSystem;

pub const RHO_AIR: f64 = 1.180; // kg/m³
/// Local polynomial degree for speed v(t) (NSP_Dyno: 1).
const FIT_DEGREE: usize = 2;
/// At least this many samples inside the fitting window (NSP_Dyno: 6).
const MIN_POINTS: usize = 8;
const SQFT_TO_SQM: f64 = 0.092903;
const LBS_TO_KG: f64 = 0.45359237;
const INCH_TO_M: f64 = 0.0254;
const WATTS_PER_HP: f64 = 745.699872;
const KPA_TO_PSI: f64 = 0.1450377;

#[derive(Clone, Copy, PartialEq, Debug, serde::Serialize, serde::Deserialize)]
pub enum DynoType {
    Dynojet,
    Mustang,
    VirtualDyno,
    Custom,
}

impl DynoType {
    pub fn label(&self) -> &'static str {
        match self {
            DynoType::Dynojet => "Dynojet (×1.09)",
            DynoType::Mustang => "Mustang (×0.95)",
            DynoType::VirtualDyno => "Virtual Dyno (×1.00)",
            DynoType::Custom => "Custom factor",
        }
    }
    pub fn factor(&self, custom: f64) -> f64 {
        match self {
            DynoType::Dynojet => 1.09,
            DynoType::Mustang => 0.95,
            DynoType::VirtualDyno => 1.00,
            DynoType::Custom => custom,
        }
    }
}

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct Vehicle {
    pub name: String,
    pub weight_lbs: f64,
    pub occupant_lbs: f64,
    pub tire_diameter_in: f64,
    pub final_drive: f64,
    pub gears: Vec<f64>,
    pub drag_cd: f64,
    pub frontal_area_sqft: f64,
    pub dyno_type: DynoType,
    pub custom_factor: f64,
    pub smoothing: u32,
    /// Where each pull's overall gearing comes from.
    #[serde(default)]
    pub gearing: GearingSource,
    /// Gear ratios read from the log's tune (filled in when a log is opened; not saved).
    #[serde(skip)]
    pub ecu: Option<crate::tune::EcuGearing>,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default, serde::Serialize, serde::Deserialize)]
pub enum GearingSource {
    /// The gear ratios in the ECU's gear detection (falls back to logged speed, then the ratios below).
    #[default]
    EcuTune,
    /// Measured per pull from logged vehicle speed and RPM (falls back to the ratios below).
    LoggedSpeed,
    /// The gearbox ratios and final drive typed in by the person.
    Manual,
}

impl GearingSource {
    pub fn label(&self) -> &'static str {
        match self {
            GearingSource::EcuTune => "ECU gear ratios",
            GearingSource::LoggedSpeed => "Logged road speed",
            GearingSource::Manual => "Ratios below",
        }
    }
}

impl Default for Vehicle {
    fn default() -> Self {
        // Placeholder numbers for a compact front-drive car; the person edits them.
        Vehicle {
            name: "My car".into(),
            weight_lbs: 2900.0,
            occupant_lbs: 170.0,
            tire_diameter_in: 24.9,
            final_drive: 4.76,
            gears: vec![3.267, 2.130, 1.517, 1.147, 0.921, 0.738],
            drag_cd: 0.33,
            frontal_area_sqft: 21.5,
            dyno_type: DynoType::Dynojet,
            custom_factor: 1.0,
            smoothing: 4,
            gearing: GearingSource::EcuTune,
            ecu: None,
        }
    }
}

impl Vehicle {
    pub fn gear_ratio(&self, gear: Option<i32>) -> f64 {
        let g = gear.unwrap_or(3).max(1) as usize;
        self.gears.get(g - 1).copied().or(self.gears.last().copied()).unwrap_or(1.0)
    }
    pub fn tire_circ_m(&self) -> f64 {
        self.tire_diameter_in * INCH_TO_M * std::f64::consts::PI
    }
    /// Overall ratio (engine revs per wheel rev) from the ECU's gear detection for this gear.
    /// km/h per 1000 RPM already includes the tyre, so it is turned into an equivalent ratio for
    /// the tyre size set here (the speed it gives does not depend on that size).
    pub fn ecu_total_ratio(&self, gear: Option<i32>) -> Option<f64> {
        let e = self.ecu.as_ref()?;
        let g = gear?;
        if g < 1 {
            return None;
        }
        let v = *e.gears.get(g as usize - 1)?;
        if v <= 0.0 {
            return None;
        }
        Some(match e.kind {
            crate::tune::GearRatioKind::KmhPer1000Rpm => 60.0 * self.tire_circ_m() / v,
            crate::tune::GearRatioKind::Transmission => v * self.final_drive,
        })
    }
    /// Gearbox ratios equivalent to the ECU's, for the final drive and tyre set here.
    pub fn ecu_as_gearbox_ratios(&self) -> Option<Vec<f64>> {
        let e = self.ecu.as_ref()?;
        Some(
            (1..=e.gears.len() as i32)
                .filter_map(|g| self.ecu_total_ratio(Some(g)).map(|t| (t / self.final_drive * 1000.0).round() / 1000.0))
                .collect(),
        )
    }
}

#[derive(Clone, Copy, Default)]
struct Sample {
    t: f64,
    rpm: f64,
    boost_psi: f64,
    lambda: f64,
    ignition: f64,
    iat: f64,
    target_lambda: f64,
    n: u32,
}

#[derive(Clone, Copy, Default, Debug)]
pub struct CurvePoint {
    pub rpm: f64,
    pub t: f64,
    pub speed_mph: f64,
    pub hp: f64,
    pub torque_lbft: f64,
    pub boost_psi: f64,
    pub lambda: f64,
    pub ignition: f64,
    pub iat: f64,
    pub target_lambda: f64,
}

#[derive(Clone, Default, Debug)]
pub struct DynoResult {
    pub points: Vec<CurvePoint>,
    pub peak_hp: f64,
    pub peak_hp_rpm: f64,
    pub peak_tq: f64,
    pub peak_tq_rpm: f64,
    pub peak_boost: f64,
    pub avg_lambda: f64,
    pub duration: f64,
    pub total_ratio: f64,
    /// Where the overall ratio came from: "ECU gear ratios", "logged road speed" or "your gear ratios".
    pub ratio_source: &'static str,
    pub gear: Option<i32>,
}

/// Collect the pull's samples on the RPM channel's timeline.
fn collect(log: &Log, pick: &ChannelPick, pull: &Pull) -> Vec<Sample> {
    let sys = UnitSystem::Metric;
    let Some(rpm_ch) = pick.rpm else { return Vec::new() };
    let times = log.times(rpm_ch);
    let mut out = Vec::new();
    for &t in times.iter() {
        if t < pull.t_start || t > pull.t_end {
            continue;
        }
        let rpm = value_at(log, Some(rpm_ch), t, sys);
        if !rpm.is_finite() {
            continue;
        }
        let map_kpa = value_at(log, pick.map, t, UnitSystem::Metric); // kPa gauge
        out.push(Sample {
            t,
            rpm: rpm.max(1.0),
            boost_psi: map_kpa * KPA_TO_PSI,
            lambda: value_at(log, pick.lambda, t, sys),
            ignition: value_at(log, pick.ignition, t, sys),
            iat: value_at(log, pick.iat, t, UnitSystem::Imperial),
            target_lambda: value_at(log, pick.target_lambda, t, sys),
            n: 1,
        });
    }
    out
}

pub fn estimate_total_ratio(log: &Log, pick: &ChannelPick, pull: &Pull, tire_circ_m: f64) -> Option<f64> {
    let (Some(rpm_ch), Some(_)) = (pick.rpm, pick.speed) else { return None };
    let mut ratios = Vec::new();
    for &t in log.times(rpm_ch) {
        if t < pull.t_start || t > pull.t_end {
            continue;
        }
        let rpm = value_at(log, pick.rpm, t, UnitSystem::Metric);
        let kmh = value_at(log, pick.speed, t, UnitSystem::Metric);
        if rpm > 1000.0 && kmh > 10.0 {
            let v = kmh / 3.6;
            ratios.push((rpm / 60.0) * tire_circ_m / v);
        }
    }
    if ratios.len() < 5 {
        return None;
    }
    ratios.sort_by(|a, b| a.partial_cmp(b).unwrap());
    Some(ratios[ratios.len() / 2])
}

fn nanmix(a: f64, b: f64, n: f64) -> f64 {
    if a.is_nan() {
        b
    } else if b.is_nan() {
        a
    } else {
        a + (b - a) / n
    }
}

pub fn calculate(log: &Log, pick: &ChannelPick, pull: &Pull, car: &Vehicle) -> Result<DynoResult, String> {
    let raw = collect(log, pick, pull);
    if raw.len() < 5 {
        return Err("Not enough samples in this pull.".into());
    }
    let mass_kg = (car.weight_lbs + car.occupant_lbs) * LBS_TO_KG;
    let circ = car.tire_circ_m();
    let manual = (car.gear_ratio(pull.gear) * car.final_drive, "your gear ratios");
    let logged = || estimate_total_ratio(log, pick, pull, circ).map(|r| (r, "logged road speed"));
    let ecu = || car.ecu_total_ratio(pull.gear).map(|r| (r, "ECU gear ratios"));
    let (total_ratio, ratio_source) = match car.gearing {
        GearingSource::EcuTune => ecu().or_else(logged).unwrap_or(manual),
        GearingSource::LoggedSpeed => logged().unwrap_or(manual),
        GearingSource::Manual => manual,
    };
    let cd = car.drag_cd;
    let area = car.frontal_area_sqft * SQFT_TO_SQM;
    let factor = car.dyno_type.factor(car.custom_factor);
    let smoothing = car.smoothing.min(10) as f64;
    let rpm_to_v = |rpm: f64| (rpm / 60.0) / total_ratio * circ;

    // 1. Merge samples that share a timestamp.
    let mut dedup: Vec<Sample> = Vec::new();
    for s in raw {
        if let Some(prev) = dedup.last_mut() {
            if (s.t - prev.t).abs() < 1e-5 {
                prev.n += 1;
                let n = prev.n as f64;
                prev.rpm += (s.rpm - prev.rpm) / n;
                prev.boost_psi = nanmix(prev.boost_psi, s.boost_psi, n);
                continue;
            }
        }
        dedup.push(s);
    }
    // 2. Drop repeated RPM values from a logger polling faster than RPM updates.
    let mut stepped: Vec<Sample> = Vec::new();
    for s in dedup.iter() {
        if let Some(p) = stepped.last() {
            if (s.rpm - p.rpm).abs() < 1e-3 && s.t - p.t < 0.08 {
                continue;
            }
        }
        stepped.push(*s);
    }
    let base = if stepped.len() >= 8 { stepped } else { dedup.clone() };

    // 3a. Skip the tip-in: start at the lowest RPM in the first 1.2 s (and stay while within 35 RPM for 0.4 s).
    let t0 = base[0].t;
    let mut min_i = 0;
    for (i, s) in base.iter().enumerate() {
        if s.t - t0 > 1.2 {
            break;
        }
        if s.rpm < base[min_i].rpm {
            min_i = i;
        }
    }
    let mut start = min_i;
    let min_rpm = base[min_i].rpm;
    for i in min_i..base.len() {
        if base[i].t - base[min_i].t > 0.4 {
            break;
        }
        if base[i].rpm <= min_rpm + 35.0 {
            start = i;
        }
    }
    // 3b. End at the highest 3-point-median RPM (cuts off rev limiter and lift-off).
    let med = |i: usize| {
        let a = base[start.max(i.saturating_sub(1))].rpm;
        let b = base[i].rpm;
        let c = base[(i + 1).min(base.len() - 1)].rpm;
        a + b + c - a.min(b).min(c) - a.max(b).max(c)
    };
    let mut max_i = start;
    let mut max_med = f64::NEG_INFINITY;
    for i in start..base.len() {
        let m = med(i);
        if m >= max_med {
            max_med = m;
            max_i = i;
        }
    }
    // 3c. Cut a clutch-in / free-rev spike in the last quarter.
    let mut slopes = Vec::new();
    for i in (start + 2)..=max_i {
        let mut j = i - 1;
        while j > start && base[i].t - base[j].t < 0.15 {
            j -= 1;
        }
        let dt = base[i].t - base[j].t;
        if dt >= 0.08 {
            let slope = (base[i].rpm - base[j].rpm) / dt;
            if slope > 100.0 {
                slopes.push(slope);
            }
        }
    }
    let mut end = max_i;
    if slopes.len() >= 6 {
        let lo = (slopes.len() as f64 * 0.15).floor() as usize;
        let hi = (slopes.len() as f64 * 0.80).ceil() as usize;
        let mut core = slopes[lo..hi.min(slopes.len())].to_vec();
        core.sort_by(|a, b| a.partial_cmp(b).unwrap());
        let p75 = core.get((core.len() as f64 * 0.75) as usize).copied().unwrap_or(1500.0);
        let spike = (p75 * 2.4).max(3800.0);
        let tail = start + ((max_i - start) as f64 * 0.75) as usize;
        for i in tail..=max_i {
            let dt = base[max_i].t - base[i].t;
            let dr = base[max_i].rpm - base[i].rpm;
            if (0.02..=0.15).contains(&dt) && dr >= 140.0 && dr / dt > spike {
                end = i;
                break;
            }
        }
    }
    let clean: Vec<(Sample, f64)> = base[start..=end].iter().map(|s| (*s, rpm_to_v(s.rpm))).collect();
    if clean.len() < 5 {
        return Err("Not enough clean acceleration in this pull.".into());
    }
    let t_first = clean[0].0.t;
    let t_last = clean[clean.len() - 1].0.t;
    if t_last - t_first < 0.4 {
        return Err("The pull is too short to measure.".into());
    }
    let telem: Vec<Sample> = dedup.iter().filter(|s| s.t >= t_first && s.t <= t_last).copied().collect();

    // 4. Tricube LOESS local-linear fit of speed over time; bandwidth adapts to the sample rate.
    let mut dts: Vec<f64> = clean.windows(2).map(|w| w[1].0.t - w[0].0.t).collect();
    dts.sort_by(|a, b| a.partial_cmp(b).unwrap());
    let median_dt = dts.get(dts.len() / 2).copied().unwrap_or(0.01);
    // Window (half-width, seconds). NSP_Dyno uses a local-linear fit over 0.24 + 0.10·s s, which
    // follows the ±10–30 RPM sample noise of 10–20 Hz ECU/PC logs and gives a bumpy curve. A local
    // quadratic fit over a wider window keeps the curve's shape while averaging that noise out
    // (tuned on a log of a real chassis-dyno run).
    let half = (0.40 + 0.15 * smoothing).max(median_dt * (3.0 + 1.5 * smoothing));
    let telem_half = (median_dt * 2.5).max(half.min(0.12 + smoothing * 0.025));
    let n_eval = clean.len().clamp(50, 160);

    struct Smoothed {
        t: f64,
        rpm: f64,
        v: f64,
        a: f64,
        x: [f64; 5],
    }
    let mut smoothed: Vec<Smoothed> = Vec::new();
    for k in 0..n_eval {
        let tk = t_first + (k as f64 / (n_eval - 1) as f64) * (t_last - t_first);
        let mut h = half;
        let mut dists: Vec<f64> = clean.iter().map(|(s, _)| (s.t - tk).abs()).collect();
        dists.sort_by(|a, b| a.partial_cmp(b).unwrap());
        if dists.len() >= MIN_POINTS && dists[MIN_POINTS - 1] * 1.08 > h {
            h = dists[MIN_POINTS - 1] * 1.08;
        }
        let Some((v, a)) = local_fit(&clean, tk, h, FIT_DEGREE) else { continue };
        let rpm = v / circ * total_ratio * 60.0;
        // Extra channels: tricube-weighted average over a crisper window.
        let mut th = telem_half;
        let mut td: Vec<f64> = telem.iter().map(|s| (s.t - tk).abs()).collect();
        td.sort_by(|a, b| a.partial_cmp(b).unwrap());
        if td.len() >= 3 && td[2] * 1.1 > th {
            th = td[2] * 1.1;
        }
        let mut sums = [0.0f64; 5];
        let mut wts = [0.0f64; 5];
        for s in telem.iter() {
            let u = (s.t - tk).abs() / th;
            if u >= 1.0 {
                continue;
            }
            let w = (1.0 - u * u * u).powi(3);
            for (j, val) in [s.boost_psi, s.lambda, s.ignition, s.iat, s.target_lambda].iter().enumerate() {
                if val.is_finite() {
                    sums[j] += w * val;
                    wts[j] += w;
                }
            }
        }
        let mut x = [f64::NAN; 5];
        for j in 0..5 {
            if wts[j] > 0.0 {
                x[j] = sums[j] / wts[j];
            }
        }
        smoothed.push(Smoothed { t: tk, rpm, v, a, x });
    }
    // Keep RPM rising.
    let mut mono: Vec<&Smoothed> = Vec::new();
    for s in smoothed.iter() {
        if mono.last().map(|m| s.rpm > m.rpm).unwrap_or(true) {
            mono.push(s);
        }
    }
    if mono.len() < 3 {
        return Err("RPM did not climb steadily in this pull.".into());
    }

    // 5. 25-RPM grid.
    let lo = mono[0].rpm;
    let hi = mono[mono.len() - 1].rpm;
    let margin = if hi - lo > 400.0 { 50.0 } else { 25.0 };
    let grid_start = ((lo + margin) / 25.0).ceil() * 25.0;
    let grid_end = ((hi - margin) / 25.0).floor() * 25.0;
    let mut res = DynoResult {
        total_ratio,
        ratio_source,
        gear: pull.gear,
        duration: t_last - t_first,
        peak_boost: f64::NAN,
        ..Default::default()
    };
    let mut lam_sum = 0.0;
    let mut lam_n = 0;
    let mut r = grid_start;
    while r <= grid_end {
        let mut idx = 0;
        while idx < mono.len() - 1 && mono[idx + 1].rpm < r {
            idx += 1;
        }
        let pa = mono[idx];
        let pb = mono[(idx + 1).min(mono.len() - 1)];
        let f = if pb.rpm > pa.rpm { ((r - pa.rpm) / (pb.rpm - pa.rpm)).clamp(0.0, 1.0) } else { 0.0 };
        let lerp = |a: f64, b: f64| {
            if a.is_nan() {
                b
            } else if b.is_nan() {
                a
            } else {
                a + f * (b - a)
            }
        };
        let v = lerp(pa.v, pb.v);
        let a = lerp(pa.a, pb.a);
        let f_accel = mass_kg * a.max(0.0);
        let f_aero = 0.5 * RHO_AIR * cd * area * v * v;
        let watts = (f_accel + f_aero) * v;
        let hp = ((watts / WATTS_PER_HP) * factor).max(0.0);
        let tq = if r > 0.0 { hp * 5252.0 / r } else { 0.0 };
        let x: Vec<f64> = (0..5).map(|j| lerp(pa.x[j], pb.x[j])).collect();
        if x[0].is_finite() && !(res.peak_boost >= x[0]) {
            res.peak_boost = x[0];
        }
        if x[1].is_finite() && x[1] > 0.4 && x[1] < 1.6 {
            lam_sum += x[1];
            lam_n += 1;
        }
        let in_peak_band = (2200.0..=7800.0).contains(&r);
        if in_peak_band && hp > res.peak_hp {
            res.peak_hp = hp;
            res.peak_hp_rpm = r;
        }
        if in_peak_band && tq > res.peak_tq {
            res.peak_tq = tq;
            res.peak_tq_rpm = r;
        }
        res.points.push(CurvePoint {
            rpm: r,
            t: lerp(pa.t, pb.t),
            speed_mph: v * 2.23694,
            hp,
            torque_lbft: tq,
            boost_psi: x[0],
            lambda: x[1],
            ignition: x[2],
            iat: x[3],
            target_lambda: x[4],
        });
        r += 25.0;
    }
    if res.points.is_empty() {
        return Err("The pull's RPM range is too narrow.".into());
    }
    res.avg_lambda = if lam_n > 0 { lam_sum / lam_n as f64 } else { f64::NAN };
    Ok(res)
}

/// Tricube-weighted local polynomial fit of speed v(t) around t0: returns (speed, acceleration).
/// Degree 1 is NSP_Dyno's local-linear fit; degree 2 also follows the curve's bend.
fn local_fit(points: &[(Sample, f64)], t0: f64, h: f64, deg: usize) -> Option<(f64, f64)> {
    let n = deg + 1;
    let mut m = [[0.0f64; 4]; 3];
    for (s, v) in points.iter() {
        let dt = s.t - t0;
        let u = dt.abs() / h;
        if u >= 1.0 {
            continue;
        }
        let w = (1.0 - u * u * u).powi(3);
        let pw = [1.0, dt, dt * dt];
        for r in 0..n {
            for c in 0..n {
                m[r][c] += w * pw[r] * pw[c];
            }
            m[r][3] += w * pw[r] * v;
        }
    }
    if m[0][0] <= 0.0 {
        return None;
    }
    // Gaussian elimination with partial pivoting on the n×n system.
    for col in 0..n {
        let piv = (col..n).max_by(|&a, &b| m[a][col].abs().partial_cmp(&m[b][col].abs()).unwrap())?;
        if m[piv][col].abs() < 1e-12 {
            return if col == 0 { None } else { Some((m[0][3] / m[0][0], 0.0)) };
        }
        m.swap(col, piv);
        for r in 0..n {
            if r != col {
                let f = m[r][col] / m[col][col];
                for c in col..4 {
                    m[r][c] -= f * m[col][c];
                }
            }
        }
    }
    let b0 = m[0][3] / m[0][0];
    let b1 = if n > 1 { m[1][3] / m[1][1] } else { 0.0 };
    Some((b0, b1))
}

/// Bumpiness of a power curve: mean absolute second difference on the 25-RPM grid, as % of peak.
pub fn roughness(r: &DynoResult) -> f64 {
    let p: Vec<f64> = r.points.iter().map(|c| c.hp).collect();
    if p.len() < 3 || r.peak_hp <= 0.0 {
        return 0.0;
    }
    let s: f64 = p.windows(3).map(|w| (w[2] - 2.0 * w[1] + w[0]).abs()).sum();
    100.0 * s / (p.len() - 2) as f64 / r.peak_hp
}
