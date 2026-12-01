//! Checks ("tests") run over every log in a folder: a starting library plus checks people add.
//!
//! A check is either about the file itself (opens in NSP, has data, has a date, has its tune) or a
//! rule on a channel: "<channel> above/below <value> [while <channel> above/below <value>] for at
//! least <seconds>". Thresholds are in metric units (°C, kPa gauge, λ, V, RPM, %, °).

use crate::hlg::{self, Log};
use crate::repair::Diagnosis;
use crate::units::{Converter, UnitSystem};
use crate::workspace::LogFile;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, serde::Serialize, serde::Deserialize)]
pub enum Severity {
    Info,
    Warning,
    Error,
}

impl Severity {
    pub fn label(&self) -> &'static str {
        match self {
            Severity::Info => "Info",
            Severity::Warning => "Warning",
            Severity::Error => "Problem",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum Cmp {
    Above,
    Below,
}

impl Cmp {
    pub fn test(&self, v: f64, t: f64) -> bool {
        match self {
            Cmp::Above => v > t,
            Cmp::Below => v < t,
        }
    }
    pub fn word(&self) -> &'static str {
        match self {
            Cmp::Above => "above",
            Cmp::Below => "below",
        }
    }
}

#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Cond {
    /// Channel id ("229") or exact name ("Coolant Temperature").
    pub channel: String,
    pub cmp: Cmp,
    pub threshold: f64,
}

#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Rule {
    pub channel: String,
    pub cmp: Cmp,
    pub threshold: f64,
    /// Only count while this is also true.
    pub when: Option<Cond>,
    /// The condition must hold this long (seconds) to count.
    pub min_duration_s: f64,
}

#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub enum CheckKind {
    /// Haltech NSP can open the log (repairable when the slow-group clock offset is the cause).
    NspReadable,
    /// Every header has a real date (the ECU clock was set).
    HeaderDate,
    /// The log holds recorded data.
    HasData,
    /// The tune was saved with the log.
    TuneBundled,
    Rule(Rule),
    /// The tune's Knock Threshold Table compared with the logged knock signal (average + margin).
    KnockThreshold {
        /// dB above the average knock signal the table should sit.
        margin_db: f64,
        /// Fail when a cell is further than this from average + margin.
        tolerance_db: f64,
    },
}

#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct CheckDef {
    pub id: String,
    pub name: String,
    pub description: String,
    pub severity: Severity,
    pub enabled: bool,
    pub builtin: bool,
    pub kind: CheckKind,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    /// Repair the failing files in place (originals backed up).
    RepairFiles,
}

impl CheckDef {
    pub fn action(&self) -> Option<Action> {
        match self.kind {
            CheckKind::NspReadable | CheckKind::HeaderDate => Some(Action::RepairFiles),
            _ => None,
        }
    }
    pub fn rule_text(&self) -> Option<String> {
        if let CheckKind::KnockThreshold { margin_db, tolerance_db } = &self.kind {
            return Some(format!("Knock Threshold Table within ±{tolerance_db} dB of average knock signal + {margin_db} dB"));
        }
        let CheckKind::Rule(r) = &self.kind else { return None };
        let mut s = format!("{} {} {}", r.channel, r.cmp.word(), r.threshold);
        if let Some(w) = &r.when {
            s += &format!(" while {} {} {}", w.channel, w.cmp.word(), w.threshold);
        }
        if r.min_duration_s > 0.0 {
            s += &format!(" for at least {} s", r.min_duration_s);
        }
        Some(s)
    }
}

fn rule(id: &str, name: &str, desc: &str, sev: Severity, ch: &str, cmp: Cmp, th: f64, when: Option<(&str, Cmp, f64)>, dur: f64) -> CheckDef {
    CheckDef {
        id: id.into(),
        name: name.into(),
        description: desc.into(),
        severity: sev,
        enabled: true,
        builtin: true,
        kind: CheckKind::Rule(Rule {
            channel: ch.into(),
            cmp,
            threshold: th,
            when: when.map(|(c, k, t)| Cond { channel: c.into(), cmp: k, threshold: t }),
            min_duration_s: dur,
        }),
    }
}

/// The starting library. Rule thresholds are sensible starting points for a naturally aspirated
/// street engine; edit them on the Dashboard's "Manage checks".
pub fn builtin_checks() -> Vec<CheckDef> {
    use Cmp::*;
    use Severity::*;
    let file = |id: &str, name: &str, desc: &str, sev: Severity, kind: CheckKind| CheckDef {
        id: id.into(),
        name: name.into(),
        description: desc.into(),
        severity: sev,
        enabled: true,
        builtin: true,
        kind,
    };
    vec![
        file("nsp-readable", "Opens in Haltech NSP",
             "Haltech NSP refuses some ECU-stored logs with \"Packet read error\" and exports an empty CSV. The ECU stamps its slower logging groups with a fixed clock offset of 1,267,015,352 ms (about 14.7 days), so time seems to jump backwards and NSP stops reading. Repair removes that offset; the data itself is untouched. Originals are copied to a \"DynoLens backup\" folder first.",
             Error, CheckKind::NspReadable),
        file("header-date", "Log date recorded",
             "The ECU's clock wasn't set when the log was recorded, so the log says 0000-00-00. Repair fills in the date and time from the file name (which NSP sets when it downloads the log).",
             Info, CheckKind::HeaderDate),
        file("has-data", "Log contains data",
             "The file holds no recorded samples (the ECU's log memory was empty when it was downloaded). These files can't be repaired; they can be deleted if not needed.",
             Warning, CheckKind::HasData),
        file("tune-bundled", "Tune saved with the log",
             "Logs normally carry a copy of the tune that was in the ECU. Without it the ECU settings for that log can't be shown.",
             Info, CheckKind::TuneBundled),
        rule("lean-wot", "Lean at full throttle",
             "Wideband lambda richer than 0.95 is expected at wide-open throttle on a naturally aspirated engine; leaner than that for more than a moment risks engine damage.",
             Error, "9882", Above, 0.95, Some(("225", Above, 85.0)), 0.3),
        rule("knock-retard", "Knock control pulled timing",
             "The ECU's knock control removed ignition timing, meaning it detected knock.",
             Warning, "4197", Below, -0.5, None, 0.0),
        rule("coolant-hot", "Coolant too hot",
             "Coolant temperature above 105 °C for 2 seconds or more.",
             Error, "229", Above, 105.0, None, 2.0),
        rule("iat-hot", "Intake air very hot",
             "Intake air above 60 °C for 5 seconds or more costs power and raises knock risk.",
             Warning, "228", Above, 60.0, None, 5.0),
        rule("oil-pressure-low", "Low oil pressure under load",
             "Oil pressure below 150 kPa while above 3000 RPM for half a second or more.",
             Error, "236", Below, 150.0, Some(("384", Above, 3000.0)), 0.5),
        rule("fuel-pressure-low", "Fuel pressure drop at full throttle",
             "Fuel pressure below 250 kPa at wide-open throttle for 0.3 s or more (pump or regulator not keeping up).",
             Error, "234", Below, 250.0, Some(("225", Above, 85.0)), 0.3),
        rule("over-rev", "Over-rev",
             "Engine speed above 8400 RPM.",
             Warning, "384", Above, 8400.0, None, 0.1),
        file("knock-threshold", "Knock threshold matches engine noise",
             "Haltech's advice for the Knock Threshold Table is to set it about 3–5 dB above the knock signal the engine makes when it isn't knocking, at every RPM and load. This averages the logged knock signal on the tune's own table grid (leaving out samples the ECU already called knock) and fails where the tune's threshold is more than the tolerance away from average + margin: too low gives false knock, too high misses real knock. The check's page builds the suggested table from all checked logs, ready to paste into NSP.",
             Info, CheckKind::KnockThreshold { margin_db: 5.0, tolerance_db: 3.0 }),
        rule("battery-low", "Low battery voltage while running",
             "Battery below 12.0 V for 10 seconds or more with the engine above 1500 RPM (charging problem).",
             Warning, "387", Below, 12.0, Some(("384", Above, 1500.0)), 10.0),
    ]
}

/// Saved checks with any new built-in checks added (by id).
pub fn merged(saved: &[CheckDef]) -> Vec<CheckDef> {
    let mut out: Vec<CheckDef> = saved.to_vec();
    for b in builtin_checks() {
        if !out.iter().any(|c| c.id == b.id) {
            out.push(b);
        }
    }
    out
}

#[derive(Clone, Debug, serde::Serialize)]
pub enum Outcome {
    Pass,
    Fail {
        message: String,
        /// Seconds from log start of the first occurrence, when it has a time.
        at_s: Option<f64>,
        /// The action can fix this file.
        fixable: bool,
    },
    /// The check doesn't apply to this file (channel not logged, nothing recorded...).
    NotApplicable(String),
    Error(String),
}

impl Outcome {
    pub fn failed(&self) -> bool {
        matches!(self, Outcome::Fail { .. })
    }
}

fn find_channel(log: &Log, q: &str) -> Option<usize> {
    let q = q.trim();
    if let Ok(id) = q.parse::<u16>() {
        if let Some(i) = log.channel_by_id(id) {
            return Some(i);
        }
    }
    log.channel_by_name(q)
}

fn fmt_t(t: f64) -> String {
    let m = (t / 60.0).floor();
    format!("{}:{:04.1}", m as i64, t - m * 60.0)
}

pub fn eval_rule(log: &Log, r: &Rule) -> Outcome {
    let Some(ch) = find_channel(log, &r.channel) else {
        return Outcome::NotApplicable(format!("Channel \"{}\" isn't in this log.", r.channel));
    };
    let when = match &r.when {
        Some(w) => match find_channel(log, &w.channel) {
            Some(i) => Some((i, w)),
            None => return Outcome::NotApplicable(format!("Channel \"{}\" isn't in this log.", w.channel)),
        },
        None => None,
    };
    let conv = Converter::for_type(log.channels[ch].unit_type, UnitSystem::Metric);
    let wconv = when.map(|(i, _)| Converter::for_type(log.channels[i].unit_type, UnitSystem::Metric));
    let times = log.times(ch);
    let raw = log.raw(ch);
    let mut events = 0usize;
    let mut first_at: Option<f64> = None;
    let mut worst: Option<f64> = None;
    let mut run: Option<(f64, f64, f64)> = None; // start, last, worst value in run
    let mut close = |run: &mut Option<(f64, f64, f64)>| {
        if let Some((s, e, w)) = run.take() {
            if e - s >= r.min_duration_s {
                events += 1;
                first_at.get_or_insert(s);
                worst = Some(match worst {
                    None => w,
                    Some(x) => match r.cmp {
                        Cmp::Above => x.max(w),
                        Cmp::Below => x.min(w),
                    },
                });
            }
        }
    };
    for (k, &t) in times.iter().enumerate() {
        let v = conv.convert_raw(raw[k]);
        let mut ok = v.is_finite() && r.cmp.test(v, r.threshold);
        if ok {
            if let (Some((wi, wc)), Some(wcv)) = (when, wconv) {
                let wv = log.raw_at(wi, t).map(|x| wcv.convert_raw(x)).unwrap_or(f64::NAN);
                ok = wv.is_finite() && wc.cmp.test(wv, wc.threshold);
            }
        }
        if ok {
            run = Some(match run {
                None => (t, t, v),
                Some((s, _, w)) => (
                    s,
                    t,
                    match r.cmp {
                        Cmp::Above => w.max(v),
                        Cmp::Below => w.min(v),
                    },
                ),
            });
        } else {
            close(&mut run);
        }
    }
    close(&mut run);
    if events == 0 {
        return Outcome::Pass;
    }
    let unit = conv.unit;
    let worst = worst.map(|w| conv.format(w)).unwrap_or_default();
    Outcome::Fail {
        message: format!(
            "{} time{}, worst {} {}{}",
            events,
            if events == 1 { "" } else { "s" },
            worst,
            unit,
            first_at.map(|t| format!(", first at {}", fmt_t(t))).unwrap_or_default()
        ),
        at_s: first_at,
        fixable: false,
    }
}

fn eval_file_check(kind: &CheckKind, d: &Diagnosis, has_tune: bool, name_has_date: bool) -> Outcome {
    match kind {
        CheckKind::NspReadable => {
            if d.empty() {
                Outcome::NotApplicable("No recorded data.".into())
            } else if d.nsp_readable() {
                Outcome::Pass
            } else {
                Outcome::Fail { message: d.summary(), at_s: None, fixable: d.repair_fixes_nsp() }
            }
        }
        CheckKind::HeaderDate => {
            if d.headers == 0 {
                Outcome::NotApplicable("No header.".into())
            } else if d.headers_without_date == 0 {
                Outcome::Pass
            } else {
                Outcome::Fail {
                    message: format!(
                        "{} of {} headers have no date{}",
                        d.headers_without_date,
                        d.headers,
                        if name_has_date { "" } else { " (the file name has no date to fill in)" }
                    ),
                    at_s: None,
                    fixable: name_has_date && !d.empty(),
                }
            }
        }
        CheckKind::HasData => {
            if d.empty() {
                Outcome::Fail { message: "No recorded samples.".into(), at_s: None, fixable: false }
            } else {
                Outcome::Pass
            }
        }
        CheckKind::TuneBundled => {
            if has_tune {
                Outcome::Pass
            } else {
                Outcome::Fail { message: "No tune inside the file.".into(), at_s: None, fixable: false }
            }
        }
        CheckKind::Rule(_) | CheckKind::KnockThreshold { .. } => Outcome::NotApplicable(String::new()),
    }
}

fn eval_knock(g: &crate::knock::KnockGrid, margin_db: f64, tolerance_db: f64) -> Outcome {
    let mut off = 0usize;
    let mut worst: Option<(f64, usize, usize)> = None;
    for r in 0..g.rows.len() {
        for c in 0..g.cols.len() {
            let Some(avg) = g.average(r, c) else { continue };
            let d = g.tune[r][c] - (avg + margin_db);
            if d.abs() > tolerance_db {
                off += 1;
                if worst.map(|(w, _, _)| d.abs() > w.abs()).unwrap_or(true) {
                    worst = Some((d, r, c));
                }
            }
        }
    }
    let cells = g.cells_with_data();
    if cells == 0 {
        return Outcome::NotApplicable("Not enough knock signal in any table cell.".into());
    }
    match worst {
        None => Outcome::Pass,
        Some((d, r, c)) => Outcome::Fail {
            message: format!(
                "{off} of {cells} cells with data are off; worst {:.1} dB too {} at {} {} / {} {}",
                d.abs(),
                if d > 0.0 { "high" } else { "low" },
                g.rows[r],
                g.row_unit,
                g.cols[c],
                g.col_unit
            ),
            at_s: None,
            fixable: false,
        },
    }
}

#[derive(Clone, Debug, serde::Serialize)]
pub struct FileResult {
    pub file: LogFile,
    /// (check id, outcome), in the order of the checks given.
    pub outcomes: Vec<(String, Outcome)>,
    /// Knock signal on the tune's knock threshold grid (when that check ran and had data).
    #[serde(skip)]
    pub knock: Option<crate::knock::KnockGrid>,
    /// Full-throttle pulls in one gear found in the log (when pull options were given).
    pub pulls: Option<usize>,
    /// Highest engine speed (RPM) and highest manifold pressure (raw value, unit type), when the
    /// log was read for pulls.
    pub max_rpm: Option<f64>,
    pub max_map: Option<(i32, u16)>,
}

/// Open one file once and run every enabled check on it.
pub fn check_file(file: &LogFile, checks: &[CheckDef]) -> FileResult {
    check_file_with(file, checks, None)
}

/// Like check_file, also counting the log's pulls with these options.
pub fn check_file_with(file: &LogFile, checks: &[CheckDef], pull_options: Option<&crate::pulls::PullOptions>) -> FileResult {
    let enabled: Vec<&CheckDef> = checks.iter().filter(|c| c.enabled).collect();
    let fail_all = |msg: String| FileResult {
        file: file.clone(),
        outcomes: enabled.iter().map(|c| (c.id.clone(), Outcome::Error(msg.clone()))).collect(),
        knock: None,
        pulls: None,
        max_rpm: None,
        max_map: None,
    };
    let u = match hlg::unpack(&file.path) {
        Ok(u) => u,
        Err(e) => return fail_all(format!("Can't open the file: {e}")),
    };
    let has_tune = u.map.is_some();
    let wants_knock = enabled.iter().any(|c| matches!(c.kind, CheckKind::KnockThreshold { .. }));
    let needs_log = wants_knock || pull_options.is_some() || enabled.iter().any(|c| matches!(c.kind, CheckKind::Rule(_)));
    let diagnosis = crate::repair::diagnose(&u.hlg);
    let knock_table = match (&u.map, wants_knock) {
        (Some((_, bytes)), true) => Some(crate::knock::tune_table(bytes)),
        (None, true) => Some(Err("No tune inside the file.".to_string())),
        _ => None,
    };
    let log = if needs_log && !diagnosis.empty() { hlg::open_unpacked(&file.path, u).ok() } else { None };
    let knock: Option<Result<crate::knock::KnockGrid, String>> = match (&knock_table, &log) {
        (Some(Ok(t)), Some(l)) => Some(crate::knock::gather(l, t)),
        (Some(Err(e)), _) => Some(Err(e.clone())),
        _ => None,
    };
    let outcomes = enabled
        .iter()
        .map(|c| {
            let o = match &c.kind {
                CheckKind::Rule(r) => match &log {
                    Some(l) => eval_rule(l, r),
                    None if diagnosis.empty() => Outcome::NotApplicable("No recorded data.".into()),
                    None => Outcome::Error("The log couldn't be read.".into()),
                },
                CheckKind::KnockThreshold { margin_db, tolerance_db } => match (&knock, &log) {
                    (Some(Ok(g)), _) => eval_knock(g, *margin_db, *tolerance_db),
                    (Some(Err(e)), _) => Outcome::NotApplicable(e.clone()),
                    (None, None) if diagnosis.empty() => Outcome::NotApplicable("No recorded data.".into()),
                    _ => Outcome::Error("The log couldn't be read.".into()),
                },
                k => eval_file_check(k, &diagnosis, has_tune, file.date.is_some()),
            };
            (c.id.clone(), o)
        })
        .collect();
    let pulls = match (pull_options, &log) {
        (Some(o), Some(l)) => crate::pulls::find_pulls(l, &crate::pulls::ChannelPick::auto(l), o).ok().map(|p| p.len()),
        (Some(_), None) if diagnosis.empty() => Some(0),
        _ => None,
    };
    let (mut max_rpm, mut max_map) = (None, None);
    if let (Some(_), Some(l)) = (pull_options, &log) {
        let rpm = l.channel_by_name("RPM").or_else(|| l.channel_by_id(384));
        if let Some(i) = rpm {
            let c = Converter::for_type(l.channels[i].unit_type, UnitSystem::Metric);
            max_rpm = l.raw(i).iter().copied().max().map(|r| c.convert_raw(r));
        }
        if let Some(i) = l.channel_by_name("Manifold Pressure") {
            // Only with the engine running above 1000 RPM: cranking and key-on spikes aren't boost.
            let running = |t: f64| match rpm {
                Some(r) => l.raw_at(r, t).map(|v| Converter::for_type(l.channels[r].unit_type, UnitSystem::Metric).convert_raw(v) >= 1000.0).unwrap_or(false),
                None => true,
            };
            max_map = l.times(i).iter().zip(l.raw(i)).filter(|(&t, _)| running(t)).map(|(_, &v)| v).max().map(|r| (r, l.channels[i].unit_type));
        }
    }
    FileResult { file: file.clone(), outcomes, knock: knock.and_then(|k| k.ok()), pulls, max_rpm, max_map }
}

/// Per-check totals over a set of results.
#[derive(Clone, Debug, Default, serde::Serialize)]
pub struct Tally {
    pub failed: usize,
    pub fixable: usize,
    pub passed: usize,
    pub not_applicable: usize,
    pub errors: usize,
}

pub fn tally(results: &[FileResult], check_id: &str) -> Tally {
    let mut t = Tally::default();
    for r in results {
        if let Some((_, o)) = r.outcomes.iter().find(|(id, _)| id == check_id) {
            match o {
                Outcome::Pass => t.passed += 1,
                Outcome::Fail { fixable, .. } => {
                    t.failed += 1;
                    if *fixable {
                        t.fixable += 1;
                    }
                }
                Outcome::NotApplicable(_) => t.not_applicable += 1,
                Outcome::Error(_) => t.errors += 1,
            }
        }
    }
    t
}
