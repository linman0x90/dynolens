//! Finding wide-open-throttle pulls that stay in one gear (MECHANICS.md, section 6).

use crate::hlg::Log;
use crate::units::{Converter, UnitSystem};

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct PullOptions {
    /// Throttle at or above this (%) counts as full throttle.
    pub min_throttle: f64,
    /// Shortest pull kept, seconds.
    pub min_duration: f64,
    /// Smallest RPM climb kept.
    pub min_rpm_rise: f64,
    /// A throttle dip shorter than this (s) doesn't end the pull.
    pub dip_tolerance: f64,
}

impl Default for PullOptions {
    fn default() -> Self {
        PullOptions { min_throttle: 85.0, min_duration: 1.5, min_rpm_rise: 1200.0, dip_tolerance: 0.1 }
    }
}

#[derive(Clone, Copy, Default)]
pub struct ChannelPick {
    pub rpm: Option<usize>,
    pub throttle: Option<usize>,
    pub gear: Option<usize>,
    pub speed: Option<usize>,
    pub map: Option<usize>,
    pub lambda: Option<usize>,
    pub ignition: Option<usize>,
    pub iat: Option<usize>,
    pub target_lambda: Option<usize>,
}

fn find_first(log: &Log, ids: &[u16], names: &[&str]) -> Option<usize> {
    for &id in ids {
        if let Some(i) = log.channel_by_id(id) {
            return Some(i);
        }
    }
    for n in names {
        if let Some(i) = log.channel_by_name(n) {
            return Some(i);
        }
    }
    None
}

impl ChannelPick {
    /// Pick the usual Haltech channels by id (from the logs) and then by name.
    pub fn auto(log: &Log) -> ChannelPick {
        ChannelPick {
            rpm: find_first(log, &[384], &["RPM", "Engine Speed"]),
            throttle: find_first(log, &[225, 2555], &["Throttle Position", "Drive By Wire Accelerator Pedal Position"]),
            gear: find_first(log, &[405], &["Gear"]),
            speed: find_first(log, &[397, 6750], &["Vehicle Speed", "Driven Wheel Speed"]),
            map: find_first(log, &[224], &["Manifold Pressure"]),
            lambda: find_first(log, &[9882], &["Wideband Overall", "Internal Wideband 1 Lambda", "Wideband Sensor 1"]),
            ignition: find_first(log, &[518], &["Ignition Angle"]),
            iat: find_first(log, &[], &["Intake Air Temperature", "Air Temperature"]),
            target_lambda: find_first(log, &[], &["Target Lambda", "Fuel - Target Lambda"]),
        }
    }
}

#[derive(Clone, Debug)]
pub struct Pull {
    pub number: usize,
    pub gear: Option<i32>,
    pub t_start: f64,
    pub t_end: f64,
    pub rpm_start: f64,
    pub rpm_end: f64,
    pub speed_start: f64,
    pub speed_end: f64,
    pub peak_map: f64,
    pub samples: usize,
}

impl Pull {
    pub fn duration(&self) -> f64 {
        self.t_end - self.t_start
    }
}

pub fn value_at(log: &Log, ch: Option<usize>, t: f64, sys: UnitSystem) -> f64 {
    match ch {
        Some(c) => {
            let conv = Converter::for_type(log.channels[c].unit_type, sys);
            log.raw_at(c, t).map(|r| conv.convert_raw(r)).unwrap_or(f64::NAN)
        }
        None => f64::NAN,
    }
}

pub fn find_pulls(log: &Log, pick: &ChannelPick, opt: &PullOptions) -> Result<Vec<Pull>, String> {
    let rpm_ch = pick.rpm.ok_or("This log has no RPM channel.")?;
    let tps_ch = pick.throttle.ok_or("This log has no throttle or pedal channel.")?;
    let sys = UnitSystem::Metric;
    let times = log.times(rpm_ch).to_vec();
    let rpm_conv = Converter::for_type(log.channels[rpm_ch].unit_type, sys);
    let rpm_raw = log.raw(rpm_ch);

    let mut pulls = Vec::new();
    // Current run: (start index, gear, last index at WOT)
    let mut run: Option<(usize, Option<i32>, usize)> = None;

    let gear_at = |t: f64| -> Option<i32> {
        pick.gear.and_then(|g| log.raw_at(g, t)).filter(|&v| v > crate::units::INVALID_RAW)
    };

    let close = |s: usize, e: usize, gear: Option<i32>, pulls: &mut Vec<Pull>| {
        if e <= s + 2 {
            return;
        }
        let dur = times[e] - times[s];
        let rpms: Vec<f64> = (s..=e).map(|i| rpm_conv.convert_raw(rpm_raw[i])).filter(|v| v.is_finite()).collect();
        if rpms.is_empty() {
            return;
        }
        let rmin = rpms.iter().cloned().fold(f64::INFINITY, f64::min);
        let rmax = rpms.iter().cloned().fold(f64::NEG_INFINITY, f64::max);
        if dur < opt.min_duration || rmax - rmin < opt.min_rpm_rise {
            return;
        }
        if let Some(g) = gear {
            if g <= 0 {
                return;
            }
        }
        let mut peak_map = f64::NAN;
        if let Some(m) = pick.map {
            let conv = Converter::for_type(log.channels[m].unit_type, sys);
            let mt = log.times(m);
            let mr = log.raw(m);
            for (i, &t) in mt.iter().enumerate() {
                if t >= times[s] && t <= times[e] {
                    let v = conv.convert_raw(mr[i]);
                    if v.is_finite() && !(peak_map >= v) {
                        peak_map = v;
                    }
                }
            }
        }
        pulls.push(Pull {
            number: pulls.len() + 1,
            gear,
            t_start: times[s],
            t_end: times[e],
            rpm_start: rmin,
            rpm_end: rmax,
            speed_start: value_at(log, pick.speed, times[s], sys),
            speed_end: value_at(log, pick.speed, times[e], sys),
            peak_map,
            samples: e - s + 1,
        });
    };

    let mut last_wot_time = f64::NEG_INFINITY;
    for (i, &t) in times.iter().enumerate() {
        let tps = value_at(log, Some(tps_ch), t, sys);
        let wot = tps.is_finite() && tps >= opt.min_throttle;
        let gear = gear_at(t);
        match run {
            None => {
                if wot {
                    run = Some((i, gear, i));
                    last_wot_time = t;
                }
            }
            Some((s, g0, last)) => {
                let gear_changed = pick.gear.is_some() && gear != g0;
                if gear_changed {
                    close(s, last, g0, &mut pulls);
                    run = if wot { Some((i, gear, i)) } else { None };
                    last_wot_time = t;
                } else if wot {
                    run = Some((s, g0, i));
                    last_wot_time = t;
                } else if t - last_wot_time > opt.dip_tolerance {
                    close(s, last, g0, &mut pulls);
                    run = None;
                }
            }
        }
    }
    if let Some((s, g0, last)) = run {
        close(s, last, g0, &mut pulls);
    }
    for (i, p) in pulls.iter_mut().enumerate() {
        p.number = i + 1;
    }
    Ok(pulls)
}
