use crate::dyno::{self, DynoResult, DynoType, Vehicle};
use crate::hlg::{self, Log};
use crate::pulls::{self, ChannelPick, Pull, PullOptions};
use crate::tune::{self, Definition, MapMeta, TuneEntry};
use crate::units::{unit_type_name, Converter, UnitSystem};
use egui::{Color32, RichText};
use egui_plot::{Corner, Legend, Line, LineStyle, Plot, PlotBounds, PlotPoints, VLine};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{channel, Receiver};
use std::sync::Arc;

const ACCENT: Color32 = Color32::from_rgb(232, 98, 52);
const RUN_B: Color32 = Color32::from_rgb(70, 170, 255);
const TORQUE_A: Color32 = Color32::from_rgb(255, 196, 70);
const TORQUE_B: Color32 = Color32::from_rgb(120, 220, 160);
const PALETTE: [Color32; 8] = [
    Color32::from_rgb(232, 98, 52),
    Color32::from_rgb(70, 170, 255),
    Color32::from_rgb(120, 220, 160),
    Color32::from_rgb(255, 196, 70),
    Color32::from_rgb(200, 130, 255),
    Color32::from_rgb(255, 120, 160),
    Color32::from_rgb(150, 220, 230),
    Color32::from_rgb(220, 220, 220),
];

#[derive(Clone, Copy, PartialEq, Eq)]
enum Tab {
    Dashboard,
    Graphs,
    Pulls,
    Dyno,
    Tune,
    Info,
}

#[derive(serde::Serialize, serde::Deserialize)]
#[serde(default)]
struct Saved {
    units: UnitSystem,
    pull_options: PullOptions,
    car: Vehicle,
    recent: Vec<String>,
    definitions_dir: String,
    favourite_channels: Vec<u16>,
    dash: crate::dashboard::DashSaved,
    nsp_path: String,
}

impl Default for Saved {
    fn default() -> Self {
        Saved {
            units: UnitSystem::Imperial,
            pull_options: PullOptions::default(),
            car: Vehicle::default(),
            recent: Vec::new(),
            definitions_dir: tune::DEFAULT_DEFINITIONS_DIR.to_string(),
            favourite_channels: vec![384, 225, 405, 397, 224, 9882, 518],
            dash: crate::dashboard::DashSaved::default(),
            nsp_path: String::new(),
        }
    }
}

enum LoadMsg {
    Log(Result<Log, String>),
    Tune(Result<TuneLoaded, String>),
}

struct TuneLoaded {
    meta: MapMeta,
    gearing: Option<tune::EcuGearing>,
    entries: Vec<TuneEntry>,
    definition_file: Option<String>,
    note: Option<String>,
}

#[derive(Default)]
struct TuneView {
    loading: bool,
    error: Option<String>,
    data: Option<TuneLoaded>,
    filter: String,
    module: Option<String>,
    show_internal: bool,
    selected: Option<usize>,
    page: usize,
}

pub struct App {
    saved: Saved,
    tab: Tab,
    rx: Option<Receiver<LoadMsg>>,
    status: String,
    loading_name: Option<String>,
    log: Option<Arc<Log>>,
    pick: ChannelPick,
    channel_filter: String,
    selected_channels: Vec<usize>,
    pending_x: Option<(f64, f64)>,
    view_x: Option<(f64, f64)>,
    hover_t: Option<f64>,
    highlight: Option<(f64, f64)>,
    pulls: Vec<Pull>,
    pull_error: Option<String>,
    sort_longest: bool,
    run_a: Option<usize>,
    run_b: Option<usize>,
    dyno_a: Option<Result<DynoResult, String>>,
    dyno_b: Option<Result<DynoResult, String>>,
    dyno_dirty: bool,
    ratio_note: Option<String>,
    known_peak: f64,
    dashboard: crate::dashboard::Dashboard,
    jump_after_load: Option<f64>,
    repair_note: Option<String>,
    /// Haltech NSP, when installed (the "Open in NSP" buttons only show then).
    nsp_exe: Option<PathBuf>,
    /// The open log's backup, if DynoLens has ever backed it up.
    backup_status: Option<crate::backup::Status>,
    confirm_log_revert: bool,
    nsp_rx: Option<Receiver<Result<String, String>>>,
    tune: TuneView,
    export_rx: Option<Receiver<Result<(crate::csv_export::ExportSummary, PathBuf), String>>>,
    screenshot: Option<PathBuf>,
    frame: u64,
    shot_requested: bool,
}

fn setup_style(ctx: &egui::Context) {
    let mut v = egui::Visuals::dark();
    v.panel_fill = Color32::from_rgb(28, 30, 35);
    v.window_fill = Color32::from_rgb(32, 34, 40);
    v.extreme_bg_color = Color32::from_rgb(20, 21, 25);
    v.faint_bg_color = Color32::from_rgb(36, 38, 45);
    v.selection.bg_fill = Color32::from_rgb(150, 60, 30);
    v.selection.stroke.color = Color32::from_rgb(255, 200, 170);
    v.hyperlink_color = ACCENT;
    v.widgets.hovered.bg_stroke.color = ACCENT;
    ctx.set_theme(egui::ThemePreference::Dark);
    ctx.set_visuals_of(egui::Theme::Dark, v.clone());
    ctx.set_visuals_of(egui::Theme::Light, v);
    for theme in [egui::Theme::Dark, egui::Theme::Light] {
        ctx.style_mut_of(theme, |style| {
            style.spacing.item_spacing = egui::vec2(8.0, 6.0);
            style.spacing.button_padding = egui::vec2(10.0, 4.0);
        });
    }
}

fn fmt_time(t: f64) -> String {
    let m = (t / 60.0).floor();
    format!("{}:{:05.2}", m as i64, t - m * 60.0)
}

fn load_tune(bytes: &[u8], defs_dir: &Path) -> Result<TuneLoaded, String> {
    let map = tune::open_map(bytes)?;
    let mut note = None;
    let def_path = tune::find_definition(defs_dir, &map.meta);
    let def: Option<Definition> = match &def_path {
        Some(p) => match tune::load_definition(p) {
            Ok(d) => Some(d),
            Err(e) => {
                note = Some(format!("The definition file could not be read ({e}); settings are shown by number."));
                None
            }
        },
        None => {
            note = Some(format!(
                "No ECU definition for firmware {} was found in {}. Settings are shown by number. \
                 Haltech NSP downloads these files when it connects to an ECU of that version.",
                tune::short_version(&map.meta.version),
                defs_dir.display()
            ));
            None
        }
    };
    let entries = tune::build_entries(&map, def.as_ref());
    let gearing = tune::ecu_gearing(&map, def.as_ref());
    Ok(TuneLoaded {
        meta: map.meta,
        gearing,
        entries,
        definition_file: def.as_ref().map(|d| d.file.clone()),
        note,
    })
}

/// Visible-range min/max decimation so long logs stay fast to draw.
fn decimate(times: &[f64], vals: &[f64], range: Option<(f64, f64)>, buckets: usize) -> Vec<[f64; 2]> {
    let n = times.len().min(vals.len());
    if n == 0 {
        return Vec::new();
    }
    let (mut lo, mut hi) = (0, n);
    if let Some((a, b)) = range {
        let span = (b - a).max(1e-6);
        let a = a - span * 0.5;
        let b = b + span * 0.5;
        lo = times[..n].partition_point(|&t| t < a).saturating_sub(1);
        hi = (times[..n].partition_point(|&t| t <= b) + 1).min(n);
    }
    let count = hi.saturating_sub(lo);
    if count <= buckets * 2 {
        return (lo..hi).map(|i| [times[i], vals[i]]).collect();
    }
    let per = count as f64 / buckets as f64;
    let mut out = Vec::with_capacity(buckets * 2 + 2);
    for b in 0..buckets {
        let s = lo + (b as f64 * per) as usize;
        let e = (lo + ((b + 1) as f64 * per) as usize).min(hi);
        if s >= e {
            continue;
        }
        let (mut mi, mut ma) = (s, s);
        for i in s..e {
            if vals[i] < vals[mi] || vals[mi].is_nan() {
                mi = i;
            }
            if vals[i] > vals[ma] || vals[ma].is_nan() {
                ma = i;
            }
        }
        let (f, g) = if mi <= ma { (mi, ma) } else { (ma, mi) };
        out.push([times[f], vals[f]]);
        if g != f {
            out.push([times[g], vals[g]]);
        }
    }
    out
}

/// Re-express a value measured in metric units in the chosen unit system.
fn remeasure(metric_value: f64, metric: &Converter, target: &Converter) -> f64 {
    if !metric_value.is_finite() {
        return f64::NAN;
    }
    let (v0, v1) = (metric.convert(0.0), metric.convert(1.0));
    if v1 == v0 {
        return metric_value;
    }
    target.convert((metric_value - v0) / (v1 - v0))
}

impl App {
    pub fn new(cc: &eframe::CreationContext<'_>, screenshot: Option<PathBuf>, open: Option<PathBuf>) -> App {
        setup_style(&cc.egui_ctx);
        let saved: Saved = if screenshot.is_some() {
            Saved::default()
        } else {
            cc.storage.and_then(|s| eframe::get_value(s, "saved")).unwrap_or_default()
        };
        let mut app = App {
            saved,
            tab: Tab::Graphs,
            rx: None,
            status: String::new(),
            loading_name: None,
            log: None,
            pick: ChannelPick::default(),
            channel_filter: String::new(),
            selected_channels: Vec::new(),
            pending_x: None,
            view_x: None,
            hover_t: None,
            highlight: None,
            pulls: Vec::new(),
            pull_error: None,
            sort_longest: false,
            run_a: None,
            run_b: None,
            dyno_a: None,
            dyno_b: None,
            dyno_dirty: false,
            ratio_note: None,
            known_peak: 0.0,
            dashboard: crate::dashboard::Dashboard::default(),
            jump_after_load: None,
            repair_note: None,
            nsp_exe: None,
            backup_status: None,
            confirm_log_revert: false,
            nsp_rx: None,
            tune: TuneView::default(),
            export_rx: None,
            screenshot,
            frame: 0,
            shot_requested: false,
        };
        let mut start_folder = std::env::var("DYNOLENS_START_FOLDER").ok().map(PathBuf::from);
        // A folder given where a log would go opens on the Dashboard.
        let open = match open {
            Some(p) if p.is_dir() => {
                start_folder = Some(p);
                None
            }
            o => o,
        };
        app.dashboard = crate::dashboard::Dashboard::new(start_folder.clone(), &mut app.saved.dash);
        app.nsp_exe = crate::nsp::find_nsp(&app.saved.nsp_path);
        app.dashboard.show_nsp = app.nsp_exe.is_some();
        if start_folder.is_some() {
            app.tab = Tab::Dashboard;
        }
        if open.is_some() {
            app.tab = Tab::Graphs;
        }
        if let Ok(t) = std::env::var("DYNOLENS_START_TAB") {
            app.tab = match t.to_lowercase().as_str() {
                "dashboard" | "checks" => Tab::Dashboard,
                "pulls" => Tab::Pulls,
                "dyno" => Tab::Dyno,
                "tune" | "settings" => Tab::Tune,
                "info" => Tab::Info,
                _ => Tab::Graphs,
            };
        }
        if let Some(p) = open {
            app.start_load(p, &cc.egui_ctx);
        }
        app
    }

    /// Open a log the person picked: it shows on the Graphs tab.
    fn open_log(&mut self, path: PathBuf, ctx: &egui::Context) {
        self.tab = Tab::Graphs;
        self.start_load(path, ctx);
    }

    /// Open a folder of logs: it shows on the Dashboard, listed and checked.
    fn open_folder(&mut self, folder: PathBuf) {
        self.dashboard.open_folder(&mut self.saved.dash, &folder);
        self.tab = Tab::Dashboard;
    }

    fn open_folder_dialog(&mut self) {
        let mut dlg = rfd::FileDialog::new();
        if !self.saved.dash.folder.is_empty() {
            dlg = dlg.set_directory(&self.saved.dash.folder);
        } else if let Some(dir) = self.saved.recent.first().and_then(|p| Path::new(p).parent().map(|d| d.to_path_buf())) {
            dlg = dlg.set_directory(dir);
        }
        if let Some(d) = dlg.pick_folder() {
            self.open_folder(d);
        }
    }

    fn start_load(&mut self, path: PathBuf, ctx: &egui::Context) {
        let (tx, rx) = channel();
        self.rx = Some(rx);
        self.loading_name = Some(path.file_name().map(|s| s.to_string_lossy().to_string()).unwrap_or_default());
        self.status = "Decrypting and reading the log…".into();
        let defs_dir = PathBuf::from(&self.saved.definitions_dir);
        let ctx = ctx.clone();
        let p = path.clone();
        std::thread::spawn(move || {
            let res = hlg::open(&p);
            let map = res.as_ref().ok().and_then(|l| l.bundled_map.clone());
            let _ = tx.send(LoadMsg::Log(res));
            ctx.request_repaint();
            if let Some((_, bytes)) = map {
                let t = load_tune(&bytes, &defs_dir);
                let _ = tx.send(LoadMsg::Tune(t));
            } else {
                let _ = tx.send(LoadMsg::Tune(Err("This log has no tune bundled with it.".into())));
            }
            ctx.request_repaint();
        });
        let s = path.to_string_lossy().to_string();
        self.saved.recent.retain(|r| r != &s);
        self.saved.recent.insert(0, s);
        self.saved.recent.truncate(8);
    }

    fn reload_tune(&mut self, ctx: &egui::Context) {
        let Some(log) = self.log.clone() else { return };
        let Some((_, bytes)) = log.bundled_map.clone() else { return };
        let (tx, rx) = channel();
        self.rx = Some(rx);
        self.tune = TuneView { loading: true, ..Default::default() };
        let defs_dir = PathBuf::from(&self.saved.definitions_dir);
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            let _ = tx.send(LoadMsg::Tune(load_tune(&bytes, &defs_dir)));
            ctx.request_repaint();
        });
    }

    fn poll_loader(&mut self) {
        let Some(rx) = &self.rx else { return };
        let mut done = false;
        let mut msgs = Vec::new();
        while let Ok(m) = rx.try_recv() {
            msgs.push(m);
        }
        for msg in msgs {
            match msg {
                LoadMsg::Log(Ok(log)) => {
                    self.pick = ChannelPick::auto(&log);
                    self.selected_channels = self.saved.favourite_channels.iter().filter_map(|&id| log.channel_by_id(id)).collect();
                    if self.selected_channels.is_empty() {
                        self.selected_channels = (0..log.channels.len().min(4)).collect();
                    }
                    self.status = format!("{} channels · {:.1} minutes · {} samples", log.channels.len(), log.duration() / 60.0, log.sample_count());
                    if log.channels.is_empty() {
                        self.tab = Tab::Tune;
                    }
                    self.backup_status = crate::backup::status(Path::new(&log.path));
                    self.confirm_log_revert = false;
                    self.log = Some(Arc::new(log));
                    self.pending_x = None;
                    self.view_x = None;
                    self.highlight = None;
                    if let Some(t) = self.jump_after_load.take() {
                        self.pending_x = Some((t - 15.0, t + 30.0));
                        self.highlight = Some((t, t));
                    }
                    self.run_a = None;
                    self.run_b = None;
                    self.dyno_a = None;
                    self.dyno_b = None;
                    self.tune = TuneView { loading: true, ..Default::default() };
                    self.saved.car.ecu = None;
                    self.find_pulls();
                }
                LoadMsg::Log(Err(e)) => {
                    self.status = format!("Could not open the log: {e}");
                    self.loading_name = None;
                    done = true;
                }
                LoadMsg::Tune(r) => {
                    self.tune.loading = false;
                    match r {
                        Ok(t) => {
                            self.saved.car.ecu = t.gearing.clone();
                            self.dyno_dirty = true;
                            self.tune.data = Some(t);
                        }
                        Err(e) => self.tune.error = Some(e),
                    }
                    self.loading_name = None;
                    done = true;
                }
            }
        }
        if done {
            self.rx = None;
        }
    }

    fn find_pulls(&mut self) {
        let Some(log) = &self.log else { return };
        match pulls::find_pulls(log, &self.pick, &self.saved.pull_options) {
            Ok(p) => {
                self.pulls = p;
                self.pull_error = None;
            }
            Err(e) => {
                self.pulls.clear();
                self.pull_error = Some(e);
            }
        }
        if self.run_a.map(|i| i >= self.pulls.len()).unwrap_or(false) {
            self.run_a = None;
        }
        if self.run_b.map(|i| i >= self.pulls.len()).unwrap_or(false) {
            self.run_b = None;
        }
        if self.run_a.is_none() && !self.pulls.is_empty() {
            // Start the dyno on the longest pull.
            self.run_a = self
                .pulls
                .iter()
                .enumerate()
                .max_by(|a, b| a.1.duration().partial_cmp(&b.1.duration()).unwrap())
                .map(|(i, _)| i);
        }
        self.dyno_dirty = true;
    }

    fn open_dialog(&mut self, ctx: &egui::Context) {
        let mut dlg = rfd::FileDialog::new().add_filter("Haltech logs", &["hlgzip", "hlg"]).add_filter("All files", &["*"]);
        if let Some(dir) = self.saved.recent.first().and_then(|p| Path::new(p).parent().map(|d| d.to_path_buf())) {
            dlg = dlg.set_directory(dir);
        }
        if let Some(p) = dlg.pick_file() {
            self.open_log(p, ctx);
        }
    }

    /// Start Haltech NSP and hand it a log (it can't be told to open one directly, see nsp.rs).
    fn open_in_nsp(&mut self, path: &Path, ctx: &egui::Context) {
        let Some(exe) = self.nsp_exe.clone() else {
            self.status = "Haltech NSP isn't installed on this computer.".into();
            return;
        };
        let warn = crate::hlg::unpack(path)
            .map(|u| crate::repair::diagnose(&u.hlg))
            .ok()
            .filter(|d| !d.nsp_readable())
            .map(|d| if d.repair_fixes_nsp() { " Note: NSP will say \"Packet read error\" for this log until it is repaired (Log info tab or Dashboard)." } else { " Note: NSP may not be able to read this log." });
        ctx.copy_text(path.to_string_lossy().replace('/', "\\"));
        if let Some(w) = warn {
            self.status = format!("Opening in Haltech NSP…{w}");
        } else {
            self.status = "Opening in Haltech NSP… (DynoLens is clicking NSP's Logging > Choose Log for Playback for you)".into();
        }
        let (tx, rx) = channel();
        self.nsp_rx = Some(rx);
        let log = path.to_path_buf();
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            let _ = tx.send(crate::nsp::open_in_nsp(&log, &exe));
            ctx.request_repaint();
        });
    }

    fn poll_nsp(&mut self) {
        let Some(rx) = &self.nsp_rx else { return };
        if let Ok(r) = rx.try_recv() {
            self.status = match r {
                Ok(m) => m,
                Err(e) => e,
            };
            self.nsp_rx = None;
        }
    }

    fn export_csv(&mut self, ctx: &egui::Context) {
        let Some(log) = self.log.clone() else { return };
        let src = PathBuf::from(&log.path);
        let stem = src.file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_else(|| "log".into());
        let mut dlg = rfd::FileDialog::new().add_filter("CSV", &["csv"]).set_file_name(format!("{stem}.csv"));
        if let Some(dir) = src.parent() {
            dlg = dlg.set_directory(dir);
        }
        let Some(out) = dlg.save_file() else { return };
        let (tx, rx) = channel();
        self.export_rx = Some(rx);
        self.status = format!("Exporting {}…", out.file_name().map(|s| s.to_string_lossy().to_string()).unwrap_or_default());
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            let r = crate::csv_export::export(&src, &out).map(|s| (s, out));
            let _ = tx.send(r);
            ctx.request_repaint();
        });
    }

    fn poll_export(&mut self) {
        let Some(rx) = &self.export_rx else { return };
        if let Ok(r) = rx.try_recv() {
            self.status = match r {
                Ok((s, p)) => format!(
                    "Saved {} ({} rows, {} channels){}",
                    p.display(),
                    s.rows,
                    s.channels,
                    s.note.map(|n| format!(" — {n}")).unwrap_or_default()
                ),
                Err(e) => format!("CSV export failed: {e}"),
            };
            self.export_rx = None;
        }
    }

    fn sys(&self) -> UnitSystem {
        self.saved.units
    }

    fn handle_screenshot(&mut self, ctx: &egui::Context) {
        let Some(path) = self.screenshot.clone() else { return };
        ctx.request_repaint();
        let ready = (self.rx.is_none() && !self.dashboard.busy()) || self.frame >= 3000;
        if self.frame >= 120 && ready && !self.shot_requested {
            self.shot_requested = true;
            ctx.send_viewport_cmd(egui::ViewportCommand::Screenshot);
        }
        let shot = ctx.input(|i| {
            i.raw.events.iter().find_map(|e| match e {
                egui::Event::Screenshot { image, .. } => Some(image.clone()),
                _ => None,
            })
        });
        if let Some(img) = shot {
            if let Some(dir) = path.parent() {
                let _ = std::fs::create_dir_all(dir);
            }
            let [w, h] = img.size;
            let mut buf = Vec::with_capacity(w * h * 4);
            for p in img.pixels.iter() {
                buf.extend_from_slice(&[p.r(), p.g(), p.b(), 255]);
            }
            if let Some(rgba) = image::RgbaImage::from_raw(w as u32, h as u32, buf) {
                let _ = rgba.save(&path);
            }
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        }
    }
}

impl eframe::App for App {
    fn save(&mut self, storage: &mut dyn eframe::Storage) {
        if self.screenshot.is_none() {
            eframe::set_value(storage, "saved", &self.saved);
        }
    }

    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.frame += 1;
        self.poll_loader();
        self.poll_export();
        self.poll_nsp();
        if self.rx.is_some() || self.export_rx.is_some() || self.nsp_rx.is_some() {
            ctx.request_repaint_after(std::time::Duration::from_millis(100));
        }
        let dropped: Vec<PathBuf> = ctx.input(|i| i.raw.dropped_files.iter().filter_map(|f| f.path.clone()).collect());
        if let Some(p) = dropped.into_iter().next() {
            if p.is_dir() {
                self.open_folder(p);
            } else {
                self.open_log(p, ctx);
            }
        }
        self.top_bar(ctx);
        self.status_bar(ctx);
        if self.tab == Tab::Dashboard {
            self.dashboard.pull_options = self.saved.pull_options.clone();
            self.dashboard.units = self.saved.units;
            match self.dashboard.ui(ctx, &mut self.saved.dash) {
                Some(crate::dashboard::Request::Open(p, at)) => {
                    self.jump_after_load = at;
                    self.open_log(p, ctx);
                }
                Some(crate::dashboard::Request::OpenPulls(p)) => {
                    self.jump_after_load = None;
                    self.start_load(p, ctx);
                    self.tab = Tab::Pulls;
                }
                Some(crate::dashboard::Request::OpenInNsp(p)) => self.open_in_nsp(&p, ctx),
                None => {}
            }
        } else if self.log.is_none() {
            self.welcome(ctx);
        } else {
            match self.tab {
                Tab::Dashboard => {}
                Tab::Graphs => self.graphs(ctx),
                Tab::Pulls => self.pulls_tab(ctx),
                Tab::Dyno => self.dyno_tab(ctx),
                Tab::Tune => self.tune_tab(ctx),
                Tab::Info => self.info_tab(ctx),
            }
        }
        self.handle_screenshot(ctx);
    }
}

impl App {
    fn top_bar(&mut self, ctx: &egui::Context) {
        egui::TopBottomPanel::top("top").exact_height(44.0).show(ctx, |ui| {
            ui.horizontal_centered(|ui| {
                ui.label(RichText::new("DynoLens").strong().size(18.0).color(ACCENT));
                ui.separator();
                if ui.button("📂 Open log…").on_hover_text("Open one log file (shows its graphs)").clicked() {
                    self.open_dialog(ctx);
                }
                if ui.button("📁 Open folder…").on_hover_text("Open a folder of logs (shows the Dashboard)").clicked() {
                    self.open_folder_dialog();
                }
                let mut want_export = false;
                let mut want_nsp = false;
                {
                    let sel = self.tab == Tab::Dashboard;
                    let txt = if sel { RichText::new("🧪 Dashboard").strong().color(Color32::WHITE) } else { RichText::new("🧪 Dashboard") };
                    if ui.selectable_label(sel, txt).on_hover_text("Run checks over a whole folder of logs").clicked() {
                        self.tab = if sel && self.log.is_some() { Tab::Graphs } else { Tab::Dashboard };
                        if sel && self.log.is_none() {
                            self.tab = Tab::Graphs;
                        }
                    }
                }
                if let Some(log) = &self.log {
                    ui.label(RichText::new(&log.file_name).strong());
                    if !log.channels.is_empty() {
                        let busy = self.export_rx.is_some();
                        if self.nsp_exe.is_some() && ui.button("🗗 Open in NSP").on_hover_text("Start Haltech NSP and hand it this log").clicked() {
                            want_nsp = true;
                        }
                        if ui
                            .add_enabled(!busy, egui::Button::new(if busy { "Exporting…" } else { "⬇ Export CSV…" }))
                            .on_hover_text("Save the whole log as a CSV laid out the way Haltech NSP writes them")
                            .clicked()
                        {
                            want_export = true;
                        }
                    }
                    ui.separator();
                    for (tab, label) in [
                        (Tab::Graphs, "📈 Graphs"),
                        (Tab::Pulls, "🏁 Pulls"),
                        (Tab::Dyno, "⚙ Dyno"),
                        (Tab::Tune, "🗂 ECU settings"),
                        (Tab::Info, "ℹ Log info"),
                    ] {
                        let sel = self.tab == tab;
                        let txt = if sel { RichText::new(label).strong().color(Color32::WHITE) } else { RichText::new(label) };
                        if ui.selectable_label(sel, txt).clicked() {
                            self.tab = tab;
                        }
                    }
                }
                if want_export {
                    self.export_csv(ctx);
                }
                if want_nsp {
                    if let Some(p) = self.log.as_ref().map(|l| PathBuf::from(&l.path)) {
                        self.open_in_nsp(&p, ctx);
                    }
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let before = self.saved.units;
                    ui.selectable_value(&mut self.saved.units, UnitSystem::Imperial, "Imperial");
                    ui.selectable_value(&mut self.saved.units, UnitSystem::Metric, "Metric");
                    ui.label("Units:");
                    if before != self.saved.units {
                        self.dyno_dirty = true;
                    }
                });
            });
        });
    }

    fn status_bar(&mut self, ctx: &egui::Context) {
        egui::TopBottomPanel::bottom("status").exact_height(24.0).show(ctx, |ui| {
            ui.horizontal_centered(|ui| {
                if let Some(n) = &self.loading_name {
                    ui.spinner();
                    ui.label(format!("Opening {n}…"));
                }
                ui.label(RichText::new(&self.status).weak());
                if let Some(log) = &self.log {
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if !log.start.is_empty() {
                            ui.label(RichText::new(format!("Logged {}", log.start)).weak());
                        }
                        if let Some(t) = self.hover_t {
                            ui.label(RichText::new(format!("Cursor {}", fmt_time(t))).weak());
                        }
                    });
                }
            });
        });
    }

    fn welcome(&mut self, ctx: &egui::Context) {
        egui::CentralPanel::default().show(ctx, |ui| {
            ui.add_space(40.0);
            ui.vertical_centered(|ui| {
                ui.label(RichText::new("Open a Haltech data log").size(28.0).strong());
                ui.add_space(6.0);
                ui.label(RichText::new("Encrypted .hlgzip logs (PC logs, auto logs and logs downloaded from the ECU) or plain .hlg files.").weak());
                ui.add_space(18.0);
                let (rect, resp) = ui.allocate_exact_size(egui::vec2(520.0, 150.0), egui::Sense::click());
                let hovered = resp.hovered() || ctx.input(|i| !i.raw.hovered_files.is_empty());
                let stroke = egui::Stroke::new(2.0, if hovered { ACCENT } else { Color32::from_gray(90) });
                ui.painter().rect(rect, 12.0, Color32::from_rgb(34, 36, 43), stroke);
                ui.painter().text(rect.center() - egui::vec2(0.0, 14.0), egui::Align2::CENTER_CENTER, "⬇  Drop a log or a folder here", egui::FontId::proportional(22.0), Color32::from_gray(220));
                ui.painter().text(rect.center() + egui::vec2(0.0, 20.0), egui::Align2::CENTER_CENTER, "or click to choose a file", egui::FontId::proportional(15.0), Color32::from_gray(150));
                if resp.clicked() {
                    self.open_dialog(ctx);
                }
                ui.add_space(10.0);
                if ui
                    .button(RichText::new("📁  Open a folder of logs…").size(16.0))
                    .on_hover_text("Opens the Dashboard for that folder: every log listed and checked, with pulls, max RPM and boost")
                    .clicked()
                {
                    self.open_folder_dialog();
                }
                ui.add_space(14.0);
                ui.allocate_ui(egui::vec2(900.0, 120.0), |ui| {
                    ui.columns(4, |cols| {
                        let cards = [
                            ("📈 Graphs", "Every logged channel in real units, stacked and linked in time."),
                            ("🏁 Pulls", "Finds full-throttle runs that stay in one gear."),
                            ("⚙ Virtual dyno", "Wheel power and torque from how fast the car gained speed."),
                            ("🗂 ECU settings", "Read-only list of the tune saved inside the log."),
                        ];
                        for (c, (title, text)) in cols.iter_mut().zip(cards) {
                            egui::Frame::group(c.style()).fill(Color32::from_rgb(34, 36, 43)).show(c, |c| {
                                c.set_min_height(70.0);
                                c.with_layout(egui::Layout::top_down(egui::Align::Min), |c| {
                                    c.label(RichText::new(title).strong().color(ACCENT));
                                    c.add(egui::Label::new(RichText::new(text).weak()).wrap());
                                });
                            });
                        }
                    });
                });
                if !self.saved.recent.is_empty() {
                    ui.add_space(24.0);
                    ui.label(RichText::new("Recent logs").strong());
                    let recent = self.saved.recent.clone();
                    for r in recent {
                        let name = Path::new(&r).file_name().map(|s| s.to_string_lossy().to_string()).unwrap_or(r.clone());
                        if ui.link(name).on_hover_text(&r).clicked() {
                            self.open_log(PathBuf::from(r), ctx);
                        }
                    }
                }
            });
        });
    }

    // ---------------------------------------------------------------- Graphs
    fn graphs(&mut self, ctx: &egui::Context) {
        let log = self.log.clone().unwrap();
        let sys = self.sys();
        egui::SidePanel::left("channels").default_width(300.0).resizable(true).show(ctx, |ui| {
            ui.add_space(4.0);
            ui.horizontal(|ui| {
                ui.label(RichText::new("Channels").strong());
                ui.label(RichText::new(format!("{} logged", log.channels.len())).weak());
            });
            ui.add(egui::TextEdit::singleline(&mut self.channel_filter).hint_text("🔍 Search channels").desired_width(f32::INFINITY));
            ui.horizontal(|ui| {
                if ui.small_button("Clear graphs").clicked() {
                    self.selected_channels.clear();
                }
                if ui.small_button("Save as default set").on_hover_text("Open these channels first next time").clicked() {
                    self.saved.favourite_channels = self.selected_channels.iter().map(|&c| log.channels[c].id).collect();
                }
            });
            ui.separator();
            let f = self.channel_filter.to_lowercase();
            let list: Vec<usize> = (0..log.channels.len())
                .filter(|&i| f.is_empty() || log.channels[i].name.to_lowercase().contains(&f) || log.channels[i].short_name.to_lowercase().contains(&f))
                .collect();
            egui::ScrollArea::vertical().auto_shrink(false).show_rows(ui, 22.0, list.len(), |ui, range| {
                for &i in &list[range] {
                    let c = &log.channels[i];
                    let on = self.selected_channels.contains(&i);
                    let value = self.hover_t.and_then(|t| log.raw_at(i, t)).map(|r| {
                        let conv = Converter::for_type(c.unit_type, sys);
                        format!("{} {}", conv.format(conv.convert_raw(r)), conv.unit)
                    });
                    let mut toggle = false;
                    ui.horizontal(|ui| {
                        let mut on2 = on;
                        if ui.checkbox(&mut on2, "").changed() {
                            toggle = true;
                        }
                        let resp = ui.add(egui::Label::new(&c.name).truncate().sense(egui::Sense::click()));
                        if resp.clicked() {
                            toggle = true;
                        }
                        resp.on_hover_text(format!("{}\nID {} · {}", c.description, c.id, unit_type_name(c.unit_type)));
                        if let Some(v) = value {
                            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                ui.label(RichText::new(v).weak().monospace());
                            });
                        }
                    });
                    if toggle {
                        if on {
                            self.selected_channels.retain(|&x| x != i);
                        } else {
                            self.selected_channels.push(i);
                        }
                    }
                }
            });
        });

        egui::CentralPanel::default().show(ctx, |ui| {
            ui.horizontal(|ui| {
                if ui.button("⟲ Whole log").clicked() {
                    self.pending_x = Some((0.0, log.duration().max(1.0)));
                    self.highlight = None;
                }
                if let Some((a, b)) = self.highlight {
                    ui.label(RichText::new(format!("Pull marked {} – {}", fmt_time(a), fmt_time(b))).color(ACCENT));
                }
                ui.label(RichText::new("Scroll to zoom · drag to pan · hover for values").weak());
            });
            if self.selected_channels.is_empty() {
                ui.centered_and_justified(|ui| ui.label("Tick channels on the left to graph them."));
                return;
            }
            let n = self.selected_channels.len();
            let avail = ui.available_height();
            let h = ((avail - 8.0 * n as f32) / n as f32).max(110.0);
            let mut new_view: Option<(f64, f64)> = None;
            let mut hover: Option<f64> = None;
            let pending = self.pending_x.take();
            let view = self.view_x;
            let highlight = self.highlight;
            let mut remove: Option<usize> = None;
            let selected = self.selected_channels.clone();
            egui::ScrollArea::vertical().auto_shrink(false).show(ui, |ui| {
                for (k, &ci) in selected.iter().enumerate() {
                    let c = &log.channels[ci];
                    let conv = Converter::for_type(c.unit_type, sys);
                    let times = log.times(ci);
                    let vals: Vec<f64> = log.raw(ci).iter().map(|&r| conv.convert_raw(r)).collect();
                    let pts = decimate(times, &vals, view, 1500);
                    let color = PALETTE[k % PALETTE.len()];
                    let readout = self
                        .hover_t
                        .and_then(|t| log.raw_at(ci, t))
                        .map(|r| format!("{} {}", conv.format(conv.convert_raw(r)), conv.unit))
                        .unwrap_or_default();
                    ui.horizontal(|ui| {
                        ui.label(RichText::new(&c.name).strong().color(color));
                        ui.label(RichText::new(readout).monospace());
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if ui.small_button("✖").on_hover_text("Remove this graph").clicked() {
                                remove = Some(ci);
                            }
                            ui.label(RichText::new(conv.unit).weak());
                        });
                    });
                    let dur = log.duration().max(1.0);
                    let resp = Plot::new(("chplot", c.id))
                        .height(h - 24.0)
                        .link_axis("logx", true, false)
                        .link_cursor("logx", true, false)
                        .allow_zoom(egui::Vec2b::new(true, false))
                        .allow_drag(egui::Vec2b::new(true, false))
                        .allow_scroll(egui::Vec2b::new(true, false))
                        .show_x(false)
                        .x_axis_formatter(|m, _| fmt_time(m.value))
                        .show(ui, |pui| {
                            if k == 0 {
                                if let Some((a, b)) = pending {
                                    let pb = pui.plot_bounds();
                                    pui.set_plot_bounds(PlotBounds::from_min_max([a, pb.min()[1]], [b, pb.max()[1]]));
                                } else if view.is_none() {
                                    let pb = pui.plot_bounds();
                                    pui.set_plot_bounds(PlotBounds::from_min_max([0.0, pb.min()[1]], [dur, pb.max()[1]]));
                                }
                            }
                            pui.set_auto_bounds(egui::Vec2b::new(false, true));
                            if let Some((a, b)) = highlight {
                                pui.vline(VLine::new(a).color(ACCENT.gamma_multiply(0.8)).style(LineStyle::dashed_loose()));
                                pui.vline(VLine::new(b).color(ACCENT.gamma_multiply(0.8)).style(LineStyle::dashed_loose()));
                            }
                            pui.line(Line::new(PlotPoints::from(pts)).color(color).width(1.4));
                            (pui.plot_bounds(), pui.pointer_coordinate())
                        });
                    let (bounds, ptr) = resp.inner;
                    if k == 0 {
                        new_view = Some((bounds.min()[0], bounds.max()[0]));
                    }
                    if let Some(p) = ptr {
                        hover = Some(p.x);
                    }
                    ui.add_space(4.0);
                }
            });
            if let Some(r) = remove {
                self.selected_channels.retain(|&x| x != r);
            }
            if new_view.is_some() {
                self.view_x = new_view;
            }
            if hover.is_some() {
                self.hover_t = hover;
            }
        });
    }

    // ---------------------------------------------------------------- Pulls
    fn channel_combo(ui: &mut egui::Ui, id: &str, log: &Log, sel: &mut Option<usize>) -> bool {
        let mut changed = false;
        let text = sel.map(|i| log.channels[i].name.clone()).unwrap_or_else(|| "(none)".into());
        egui::ComboBox::from_id_salt(id).width(220.0).selected_text(text).height(400.0).show_ui(ui, |ui| {
            if ui.selectable_label(sel.is_none(), "(none)").clicked() {
                *sel = None;
                changed = true;
            }
            for (i, c) in log.channels.iter().enumerate() {
                if ui.selectable_label(*sel == Some(i), &c.name).clicked() {
                    *sel = Some(i);
                    changed = true;
                }
            }
        });
        changed
    }

    fn pulls_tab(&mut self, ctx: &egui::Context) {
        let log = self.log.clone().unwrap();
        let sys = self.sys();
        egui::SidePanel::left("pullopts").default_width(340.0).show(ctx, |ui| {
            egui::ScrollArea::vertical().show(ui, |ui| {
                ui.add_space(6.0);
                ui.label(RichText::new("What counts as a pull").strong().size(16.0));
                let mut changed = false;
                {
                    let o = &mut self.saved.pull_options;
                    egui::Grid::new("pullgrid").num_columns(2).spacing([10.0, 8.0]).show(ui, |ui| {
                        ui.label("Throttle at least");
                        changed |= ui.add(egui::Slider::new(&mut o.min_throttle, 50.0..=100.0).suffix(" %")).changed();
                        ui.end_row();
                        ui.label("Lasting at least");
                        changed |= ui.add(egui::Slider::new(&mut o.min_duration, 0.5..=10.0).suffix(" s")).changed();
                        ui.end_row();
                        ui.label("RPM climb at least");
                        changed |= ui.add(egui::Slider::new(&mut o.min_rpm_rise, 200.0..=5000.0).step_by(50.0)).changed();
                        ui.end_row();
                        ui.label("Ignore throttle dips under");
                        changed |= ui.add(egui::Slider::new(&mut o.dip_tolerance, 0.0..=0.5).suffix(" s")).changed();
                        ui.end_row();
                    });
                }
                ui.label(RichText::new("A pull ends when the gear changes or the throttle drops.").weak());
                ui.separator();
                ui.label(RichText::new("Channels used").strong());
                egui::Grid::new("pullch").num_columns(2).spacing([10.0, 6.0]).show(ui, |ui| {
                    ui.label("RPM");
                    changed |= Self::channel_combo(ui, "c_rpm", &log, &mut self.pick.rpm);
                    ui.end_row();
                    ui.label("Throttle");
                    changed |= Self::channel_combo(ui, "c_tps", &log, &mut self.pick.throttle);
                    ui.end_row();
                    ui.label("Gear");
                    changed |= Self::channel_combo(ui, "c_gear", &log, &mut self.pick.gear);
                    ui.end_row();
                    ui.label("Speed");
                    changed |= Self::channel_combo(ui, "c_spd", &log, &mut self.pick.speed);
                    ui.end_row();
                    ui.label("Manifold pressure");
                    changed |= Self::channel_combo(ui, "c_map", &log, &mut self.pick.map);
                    ui.end_row();
                    ui.label("Lambda");
                    changed |= Self::channel_combo(ui, "c_lam", &log, &mut self.pick.lambda);
                    ui.end_row();
                    ui.label("Ignition");
                    changed |= Self::channel_combo(ui, "c_ign", &log, &mut self.pick.ignition);
                    ui.end_row();
                });
                ui.separator();
                if ui.button("↺ Reset pull settings").clicked() {
                    self.saved.pull_options = PullOptions::default();
                    changed = true;
                }
                if changed {
                    self.find_pulls();
                }
            });
        });

        egui::CentralPanel::default().show(ctx, |ui| {
            ui.horizontal(|ui| {
                ui.label(RichText::new(format!("{} pulls found", self.pulls.len())).strong().size(18.0));
                ui.checkbox(&mut self.sort_longest, "Longest first");
            });
            if let Some(e) = &self.pull_error {
                ui.colored_label(Color32::from_rgb(255, 150, 120), e);
            }
            if self.pulls.is_empty() {
                if self.pull_error.is_none() {
                    ui.label("No full-throttle pulls in one gear match the settings on the left. Try a lower throttle or a shorter time.");
                }
                return;
            }
            let mut order: Vec<usize> = (0..self.pulls.len()).collect();
            if self.sort_longest {
                order.sort_by(|&a, &b| self.pulls[b].duration().partial_cmp(&self.pulls[a].duration()).unwrap());
            }
            let speed_convs = self.pick.speed.map(|s| {
                let u = log.channels[s].unit_type;
                (Converter::for_type(u, UnitSystem::Metric), Converter::for_type(u, sys))
            });
            let map_convs = self.pick.map.map(|s| {
                let u = log.channels[s].unit_type;
                (Converter::for_type(u, UnitSystem::Metric), Converter::for_type(u, sys))
            });
            let mut action: Option<(usize, u8)> = None;
            let run_a = self.run_a;
            let run_b = self.run_b;
            use egui_extras::{Column, TableBuilder};
            TableBuilder::new(ui)
                .striped(true)
                .resizable(true)
                .cell_layout(egui::Layout::left_to_right(egui::Align::Center))
                .column(Column::exact(36.0))
                .column(Column::exact(50.0))
                .column(Column::exact(80.0))
                .column(Column::exact(80.0))
                .column(Column::exact(120.0))
                .column(Column::exact(130.0))
                .column(Column::exact(110.0))
                .column(Column::remainder())
                .header(26.0, |mut h| {
                    for t in ["#", "Gear", "Starts", "Length", "RPM", "Speed", "Peak MAP", ""] {
                        h.col(|ui| {
                            ui.strong(t);
                        });
                    }
                })
                .body(|body| {
                    body.rows(30.0, order.len(), |mut row| {
                        let i = order[row.index()];
                        let p = &self.pulls[i];
                        row.col(|ui| {
                            ui.label(p.number.to_string());
                        });
                        row.col(|ui| {
                            ui.label(RichText::new(p.gear.map(|g| g.to_string()).unwrap_or("?".into())).strong());
                        });
                        row.col(|ui| {
                            ui.label(fmt_time(p.t_start));
                        });
                        row.col(|ui| {
                            ui.label(RichText::new(format!("{:.2} s", p.duration())).strong().color(ACCENT));
                        });
                        row.col(|ui| {
                            ui.label(format!("{:.0} – {:.0}", p.rpm_start, p.rpm_end));
                        });
                        row.col(|ui| match speed_convs {
                            Some((m, t)) => {
                                ui.label(format!("{} – {} {}", t.format(remeasure(p.speed_start, &m, &t)), t.format(remeasure(p.speed_end, &m, &t)), t.unit));
                            }
                            None => {
                                ui.label("—");
                            }
                        });
                        row.col(|ui| match map_convs {
                            Some((m, t)) => {
                                ui.label(format!("{} {}", t.format(remeasure(p.peak_map, &m, &t)), t.unit));
                            }
                            None => {
                                ui.label("—");
                            }
                        });
                        row.col(|ui| {
                            if ui.button("📈 Graph").clicked() {
                                action = Some((i, 0));
                            }
                            if ui.selectable_label(run_a == Some(i), RichText::new("Dyno A").color(ACCENT)).clicked() {
                                action = Some((i, 1));
                            }
                            if ui.selectable_label(run_b == Some(i), RichText::new("Dyno B").color(RUN_B)).clicked() {
                                action = Some((i, 2));
                            }
                        });
                    });
                });
            if let Some((i, what)) = action {
                let p = self.pulls[i].clone();
                match what {
                    0 => {
                        let pad = (p.duration() * 0.25).max(1.0);
                        self.pending_x = Some((p.t_start - pad, p.t_end + pad));
                        self.highlight = Some((p.t_start, p.t_end));
                        self.tab = Tab::Graphs;
                    }
                    1 => {
                        self.run_a = Some(i);
                        self.dyno_dirty = true;
                        self.tab = Tab::Dyno;
                    }
                    _ => {
                        self.run_b = if self.run_b == Some(i) { None } else { Some(i) };
                        self.dyno_dirty = true;
                        self.tab = Tab::Dyno;
                    }
                }
            }
        });
    }

    // ---------------------------------------------------------------- Dyno
    fn dyno_tab(&mut self, ctx: &egui::Context) {
        let log = self.log.clone().unwrap();
        let metric = self.sys() == UnitSystem::Metric;
        egui::SidePanel::left("car").default_width(330.0).show(ctx, |ui| {
            egui::ScrollArea::vertical().show(ui, |ui| {
                ui.add_space(6.0);
                ui.label(RichText::new("Vehicle").strong().size(16.0));
                let mut ch = false;
                {
                    let car = &mut self.saved.car;
                    egui::Grid::new("cargrid").num_columns(2).spacing([10.0, 6.0]).show(ui, |ui| {
                        ui.label("Name");
                        ch |= ui.text_edit_singleline(&mut car.name).changed();
                        ui.end_row();
                        ui.label("Car weight");
                        ch |= ui.add(egui::DragValue::new(&mut car.weight_lbs).speed(5.0).range(500.0..=10000.0).suffix(" lb")).changed();
                        ui.end_row();
                        ui.label("Driver + passengers");
                        ch |= ui.add(egui::DragValue::new(&mut car.occupant_lbs).speed(5.0).range(0.0..=1500.0).suffix(" lb")).changed();
                        ui.end_row();
                        ui.label("Gearing from");
                        egui::ComboBox::from_id_salt("gearing").selected_text(car.gearing.label()).show_ui(ui, |ui| {
                            for g in [dyno::GearingSource::EcuTune, dyno::GearingSource::LoggedSpeed, dyno::GearingSource::Manual] {
                                ch |= ui.selectable_value(&mut car.gearing, g, g.label()).changed();
                            }
                        })
                        .response
                        .on_hover_text("ECU gear ratios: the ratios set up for gear detection in the log's tune. Logged road speed: measured for each pull from vehicle speed and RPM. Ratios below: the gearbox ratios and final drive typed here. If the first choice isn't available the next one is used.");
                        ui.end_row();
                        if let Some(e) = &car.ecu {
                            ui.label("ECU (from tune)");
                            ui.label(
                                RichText::new(format!(
                                    "{} {}",
                                    e.gears.iter().map(|g| format!("{g:.1}")).collect::<Vec<_>>().join(" / "),
                                    e.unit()
                                ))
                                .weak(),
                            );
                            ui.end_row();
                        }
                        ui.label("Tyre diameter");
                        ch |= ui.add(egui::DragValue::new(&mut car.tire_diameter_in).speed(0.05).range(10.0..=45.0).suffix(" in")).changed();
                        ui.end_row();
                        ui.label("Final drive");
                        ch |= ui.add(egui::DragValue::new(&mut car.final_drive).speed(0.005).range(1.0..=10.0)).changed();
                        ui.end_row();
                        for g in 0..car.gears.len() {
                            ui.label(format!("Gear {}", g + 1));
                            ch |= ui.add(egui::DragValue::new(&mut car.gears[g]).speed(0.002).range(0.3..=6.0)).changed();
                            ui.end_row();
                        }
                        ui.label("");
                        ui.horizontal(|ui| {
                            if ui.small_button("+ gear").clicked() && car.gears.len() < 10 {
                                let last = car.gears.last().copied().unwrap_or(1.0);
                                car.gears.push(last * 0.85);
                                ch = true;
                            }
                            if ui.small_button("− gear").clicked() && car.gears.len() > 1 {
                                car.gears.pop();
                                ch = true;
                            }
                            if let Some(r) = car.ecu_as_gearbox_ratios() {
                                if ui
                                    .small_button("Copy ECU ratios")
                                    .on_hover_text("Fill the gear boxes from the tune's gear detection (km/h per 1000 RPM is turned into gearbox ratios using the final drive and tyre size above).")
                                    .clicked()
                                {
                                    car.gears = r;
                                    ch = true;
                                }
                            }
                        });
                        ui.end_row();
                        ui.label("Drag coefficient");
                        ch |= ui.add(egui::DragValue::new(&mut car.drag_cd).speed(0.005).range(0.1..=1.0)).changed();
                        ui.end_row();
                        ui.label("Frontal area");
                        ch |= ui.add(egui::DragValue::new(&mut car.frontal_area_sqft).speed(0.1).range(5.0..=60.0).suffix(" sq ft")).changed();
                        ui.end_row();
                        ui.label("Dyno style");
                        egui::ComboBox::from_id_salt("dynotype").selected_text(car.dyno_type.label()).show_ui(ui, |ui| {
                            for t in [DynoType::Dynojet, DynoType::Mustang, DynoType::VirtualDyno, DynoType::Custom] {
                                ch |= ui.selectable_value(&mut car.dyno_type, t, t.label()).changed();
                            }
                        });
                        ui.end_row();
                        if car.dyno_type == DynoType::Custom {
                            ui.label("Factor");
                            ch |= ui.add(egui::DragValue::new(&mut car.custom_factor).speed(0.005).range(0.05..=5.0)).changed();
                            ui.end_row();
                        }
                        ui.label("Smoothing");
                        ch |= ui.add(egui::Slider::new(&mut car.smoothing, 0..=10)).changed();
                        ui.end_row();
                    });
                }
                if ch {
                    self.dyno_dirty = true;
                }
                ui.add_space(6.0);
                if let (Some(a), Some(_)) = (self.run_a, self.pick.speed) {
                    if ui
                        .button("Fit this gear's ratio to logged speed")
                        .on_hover_text("Uses the logged vehicle speed and RPM during run A to set the ratio of the gear it was in. Needs the right tyre size and final drive.")
                        .clicked()
                    {
                        let p = self.pulls[a].clone();
                        let circ = self.saved.car.tire_circ_m();
                        match dyno::estimate_total_ratio(&log, &self.pick, &p, circ) {
                            Some(total) => {
                                let g = p.gear.unwrap_or(3).max(1) as usize;
                                if g <= self.saved.car.gears.len() {
                                    let r = total / self.saved.car.final_drive;
                                    self.saved.car.gears[g - 1] = (r * 1000.0).round() / 1000.0;
                                    self.ratio_note = Some(format!("Gear {g} set to {r:.3} (overall {total:.3})."));
                                    self.dyno_dirty = true;
                                }
                            }
                            None => self.ratio_note = Some("Not enough moving samples with speed in this pull.".into()),
                        }
                    }
                }
                if let Some(n) = &self.ratio_note {
                    ui.label(RichText::new(n).weak());
                }
                // Line the virtual dyno up with a real dyno sheet (a chassis dyno's roller, not the
                // car's weight, sets how fast the car speeds up, so the scale needs one known number).
                if let Some(Ok(r)) = &self.dyno_a {
                    let metric = self.saved.units == UnitSystem::Metric;
                    let unit = if metric { "kW" } else { "hp" };
                    ui.add_space(4.0);
                    ui.label(RichText::new("Match a real dyno sheet").strong());
                    ui.horizontal(|ui| {
                        ui.label("Peak power on the sheet");
                        ui.add(egui::DragValue::new(&mut self.known_peak).speed(0.5).range(0.0..=3000.0).suffix(format!(" {unit}")));
                        let current = if metric { r.peak_hp * 0.745699872 } else { r.peak_hp };
                        if ui
                            .add_enabled(self.known_peak > 0.0 && current > 0.0, egui::Button::new("Match run A"))
                            .on_hover_text("Scales every run so run A's peak equals the dyno sheet's peak (sets Dyno style to Custom).")
                            .clicked()
                        {
                            let car = &mut self.saved.car;
                            let f = car.dyno_type.factor(car.custom_factor) * self.known_peak / current;
                            car.dyno_type = DynoType::Custom;
                            car.custom_factor = (f * 10000.0).round() / 10000.0;
                            self.ratio_note = Some(format!("Dyno factor set to {:.4} to match {:.1} {unit}.", car.custom_factor, self.known_peak));
                            self.dyno_dirty = true;
                        }
                    });
                }
                ui.separator();
                ui.label(RichText::new("Runs").strong().size(16.0));
                let pulls = &self.pulls;
                let label = |i: Option<usize>| {
                    i.and_then(|i| pulls.get(i))
                        .map(|p| format!("Pull {} · gear {} · {:.1} s at {}", p.number, p.gear.map(|g| g.to_string()).unwrap_or("?".into()), p.duration(), fmt_time(p.t_start)))
                        .unwrap_or_else(|| "(none)".into())
                };
                let mut ra = self.run_a;
                let mut rb = self.run_b;
                ui.horizontal(|ui| {
                    ui.label(RichText::new("A").strong().color(ACCENT));
                    egui::ComboBox::from_id_salt("runa").width(250.0).selected_text(label(ra)).show_ui(ui, |ui| {
                        for i in 0..pulls.len() {
                            ui.selectable_value(&mut ra, Some(i), label(Some(i)));
                        }
                    });
                });
                ui.horizontal(|ui| {
                    ui.label(RichText::new("B").strong().color(RUN_B));
                    egui::ComboBox::from_id_salt("runb").width(250.0).selected_text(label(rb)).show_ui(ui, |ui| {
                        ui.selectable_value(&mut rb, None, "(none)");
                        for i in 0..pulls.len() {
                            ui.selectable_value(&mut rb, Some(i), label(Some(i)));
                        }
                    });
                });
                if ra != self.run_a || rb != self.run_b {
                    self.run_a = ra;
                    self.run_b = rb;
                    self.dyno_dirty = true;
                }
                ui.add_space(8.0);
                ui.label(RichText::new("Power comes from how fast the car gains speed: car mass × acceleration plus air drag, times road speed. Road speed comes from RPM, gearing and tyre size, so set those for your car.").weak().small());
            });
        });

        if self.dyno_dirty {
            self.dyno_dirty = false;
            self.dyno_a = self.run_a.and_then(|i| self.pulls.get(i)).map(|p| dyno::calculate(&log, &self.pick, p, &self.saved.car));
            self.dyno_b = self.run_b.and_then(|i| self.pulls.get(i)).map(|p| dyno::calculate(&log, &self.pick, p, &self.saved.car));
        }

        egui::CentralPanel::default().show(ctx, |ui| {
            if self.pulls.is_empty() {
                ui.centered_and_justified(|ui| ui.label("No pulls were found in this log. Adjust the pull settings on the Pulls tab."));
                return;
            }
            let (pw_unit, tq_unit) = if metric { ("kW", "N·m") } else { ("whp", "lb·ft") };
            let pw = |hp: f64| if metric { hp * 0.745699872 } else { hp };
            let tq = |lbft: f64| if metric { lbft * 1.355818 } else { lbft };
            let a = self.dyno_a.as_ref().and_then(|r| r.as_ref().ok());
            let b = self.dyno_b.as_ref().and_then(|r| r.as_ref().ok());
            ui.horizontal(|ui| {
                for (res, color, name) in [(self.dyno_a.as_ref(), ACCENT, "Run A"), (self.dyno_b.as_ref(), RUN_B, "Run B")] {
                    match res {
                        Some(Ok(r)) => {
                            egui::Frame::group(ui.style()).fill(Color32::from_rgb(34, 36, 43)).show(ui, |ui| {
                                ui.vertical(|ui| {
                                    ui.label(RichText::new(name).strong().color(color));
                                    ui.label(RichText::new(format!("{:.1} {pw_unit}", pw(r.peak_hp))).size(26.0).strong());
                                    ui.label(format!("at {:.0} RPM", r.peak_hp_rpm));
                                    ui.label(RichText::new(format!("{:.1} {tq_unit}", tq(r.peak_tq))).size(20.0));
                                    ui.label(format!("at {:.0} RPM", r.peak_tq_rpm));
                                    let mut extra = format!("gear {} · {:.2} s · overall ratio {:.2} from {}", r.gear.map(|g| g.to_string()).unwrap_or("?".into()), r.duration, r.total_ratio, r.ratio_source);
                                    if r.avg_lambda.is_finite() {
                                        extra += &format!(" · avg λ {:.3}", r.avg_lambda);
                                    }
                                    ui.label(RichText::new(extra).weak());
                                });
                            });
                        }
                        Some(Err(e)) => {
                            ui.colored_label(Color32::from_rgb(255, 150, 120), format!("{name}: {e}"));
                        }
                        None => {}
                    }
                }
                if let (Some(a), Some(b)) = (a, b) {
                    egui::Frame::group(ui.style()).fill(Color32::from_rgb(34, 36, 43)).show(ui, |ui| {
                        ui.vertical(|ui| {
                            ui.label(RichText::new("B − A").strong());
                            let dp = pw(b.peak_hp - a.peak_hp);
                            let dt = tq(b.peak_tq - a.peak_tq);
                            let col = |d: f64| if d >= 0.0 { Color32::from_rgb(120, 220, 160) } else { Color32::from_rgb(255, 130, 120) };
                            ui.label(RichText::new(format!("{dp:+.1} {pw_unit}")).size(22.0).color(col(dp)));
                            ui.label(RichText::new(format!("{dt:+.1} {tq_unit}")).size(18.0).color(col(dt)));
                        });
                    });
                }
            });
            ui.add_space(4.0);
            let avail = ui.available_height();
            let main_h = (avail * 0.64).max(220.0);
            Plot::new("dyno")
                .height(main_h)
                .legend(Legend::default().position(Corner::LeftTop))
                .x_axis_label("RPM")
                .y_axis_label(format!("Power ({pw_unit}) · Torque ({tq_unit})"))
                .link_cursor("dynox", true, false)
                .link_axis("dynox", true, false)
                .show(ui, |pui| {
                    for (r, pc, tc, n, style) in [(a, ACCENT, TORQUE_A, "A", LineStyle::Solid), (b, RUN_B, TORQUE_B, "B", LineStyle::dashed_dense())] {
                        if let Some(r) = r {
                            let p: Vec<[f64; 2]> = r.points.iter().map(|c| [c.rpm, pw(c.hp)]).collect();
                            let t: Vec<[f64; 2]> = r.points.iter().map(|c| [c.rpm, tq(c.torque_lbft)]).collect();
                            pui.line(Line::new(PlotPoints::from(p)).color(pc).width(2.5).style(style).name(format!("Power {n}")));
                            pui.line(Line::new(PlotPoints::from(t)).color(tc).width(2.0).style(style).name(format!("Torque {n}")));
                        }
                    }
                });
            ui.add_space(4.0);
            ui.label(RichText::new("Engine data during the pull").strong());
            Plot::new("dynotele")
                .height((ui.available_height() - 4.0).max(120.0))
                .legend(Legend::default().position(Corner::LeftTop))
                .x_axis_label("RPM")
                .link_cursor("dynox", true, false)
                .link_axis("dynox", true, false)
                .show(ui, |pui| {
                    for (r, n, style) in [(a, "A", LineStyle::Solid), (b, "B", LineStyle::dashed_dense())] {
                        let Some(r) = r else { continue };
                        let series = |f: &dyn Fn(&dyno::CurvePoint) -> f64| -> Vec<[f64; 2]> {
                            r.points.iter().filter(|c| f(c).is_finite()).map(|c| [c.rpm, f(c)]).collect()
                        };
                        let (boost, bu) = if metric { (series(&|c| c.boost_psi / 0.1450377), "kPa") } else { (series(&|c| c.boost_psi), "psi") };
                        pui.line(Line::new(PlotPoints::from(boost)).color(PALETTE[4]).style(style).name(format!("MAP (gauge, {bu}) {n}")));
                        pui.line(Line::new(PlotPoints::from(series(&|c| c.lambda * 10.0))).color(PALETTE[2]).style(style).name(format!("Lambda ×10 {n}")));
                        pui.line(Line::new(PlotPoints::from(series(&|c| c.ignition))).color(PALETTE[6]).style(style).name(format!("Ignition ° {n}")));
                    }
                });
        });
    }

    // ---------------------------------------------------------------- Tune
    fn tune_tab(&mut self, ctx: &egui::Context) {
        let sys = self.sys();
        if self.tune.loading {
            egui::CentralPanel::default().show(ctx, |ui| {
                ui.add_space(30.0);
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.label("Reading the tune and its ECU definition…");
                });
            });
            return;
        }
        if self.tune.data.is_none() {
            let err = self.tune.error.clone().unwrap_or_else(|| "No tune loaded.".into());
            egui::CentralPanel::default().show(ctx, |ui| {
                ui.add_space(30.0);
                ui.label(err);
            });
            return;
        }
        let mut reload = false;
        {
            let data = self.tune.data.as_ref().unwrap();
            egui::TopBottomPanel::top("tunehead").show(ctx, |ui| {
                ui.add_space(4.0);
                ui.horizontal(|ui| {
                    let title = if data.meta.profile_name.is_empty() { "Tune".to_string() } else { data.meta.profile_name.clone() };
                    ui.label(RichText::new(title).strong().size(18.0));
                    ui.label(RichText::new("read only").weak().italics());
                    ui.separator();
                    ui.label(format!("Firmware {}", tune::short_version(&data.meta.version)));
                    ui.separator();
                    ui.label(format!("ECU serial {}", data.meta.serial));
                    ui.separator();
                    match &data.definition_file {
                        Some(f) => ui.label(RichText::new(format!("Names from {f}")).weak()),
                        None => ui.label(RichText::new("No definition found").color(Color32::from_rgb(255, 170, 120))),
                    };
                });
                if !data.meta.profile_description.trim().is_empty() {
                    ui.label(RichText::new(data.meta.profile_description.trim().replace("\r\n", " · ")).weak());
                }
                if let Some(n) = &data.note {
                    ui.horizontal_wrapped(|ui| {
                        ui.colored_label(Color32::from_rgb(255, 190, 120), n);
                        if ui.button("Choose definitions folder…").clicked() {
                            if let Some(d) = rfd::FileDialog::new().pick_folder() {
                                self.saved.definitions_dir = d.to_string_lossy().to_string();
                                reload = true;
                            }
                        }
                    });
                }
                ui.add_space(4.0);
            });
        }
        if reload {
            self.reload_tune(ctx);
            return;
        }
        let data = self.tune.data.as_ref().unwrap();
        let mut modules: Vec<(String, usize)> = Vec::new();
        for e in data.entries.iter().filter(|e| self.tune.show_internal || !e.internal) {
            match modules.iter_mut().find(|(m, _)| *m == e.module) {
                Some(m) => m.1 += 1,
                None => modules.push((e.module.clone(), 1)),
            }
        }
        let mut module_pick: Option<Option<String>> = None;
        egui::SidePanel::left("modules").default_width(220.0).show(ctx, |ui| {
            ui.add_space(4.0);
            ui.label(RichText::new("Sections").strong());
            egui::ScrollArea::vertical().auto_shrink(false).show(ui, |ui| {
                let total: usize = modules.iter().map(|m| m.1).sum();
                if ui.selectable_label(self.tune.module.is_none(), format!("All settings ({total})")).clicked() {
                    module_pick = Some(None);
                }
                for (m, n) in &modules {
                    if ui.selectable_label(self.tune.module.as_deref() == Some(m.as_str()), format!("{m} ({n})")).clicked() {
                        module_pick = Some(Some(m.clone()));
                    }
                }
            });
        });
        if let Some(m) = module_pick {
            self.tune.module = m;
            self.tune.selected = None;
        }
        let selected = self.tune.selected.and_then(|i| self.tune.data.as_ref().unwrap().entries.get(i)).cloned();
        egui::SidePanel::right("detail").default_width(480.0).resizable(true).show(ctx, |ui| {
            egui::ScrollArea::both().auto_shrink(false).show(ui, |ui| match &selected {
                None => {
                    ui.add_space(8.0);
                    ui.label(RichText::new("Pick a setting to see its details and tables.").weak());
                }
                Some(e) => self.tune_detail(ui, e, sys),
            });
        });
        let data = self.tune.data.as_ref().unwrap();
        let mut clicked = None;
        let mut filter = self.tune.filter.clone();
        let mut show_internal = self.tune.show_internal;
        egui::CentralPanel::default().show(ctx, |ui| {
            ui.horizontal(|ui| {
                ui.add(egui::TextEdit::singleline(&mut filter).hint_text("🔍 Search settings").desired_width(320.0));
                ui.checkbox(&mut show_internal, "Show internal settings");
            });
            let f = filter.to_lowercase();
            let rows: Vec<usize> = data
                .entries
                .iter()
                .enumerate()
                .filter(|(_, e)| show_internal || !e.internal)
                .filter(|(_, e)| self.tune.module.as_ref().map(|m| &e.module == m).unwrap_or(true))
                .filter(|(_, e)| f.is_empty() || e.name.to_lowercase().contains(&f) || e.description.to_lowercase().contains(&f))
                .map(|(i, _)| i)
                .collect();
            ui.label(RichText::new(format!("{} settings", rows.len())).weak());
            use egui_extras::{Column, TableBuilder};
            let sel = self.tune.selected;
            TableBuilder::new(ui)
                .striped(true)
                .resizable(true)
                .sense(egui::Sense::click())
                .column(Column::initial(330.0).at_least(120.0))
                .column(Column::remainder().at_least(120.0))
                .header(24.0, |mut h| {
                    h.col(|ui| {
                        ui.strong("Setting");
                    });
                    h.col(|ui| {
                        ui.strong("Value");
                    });
                })
                .body(|body| {
                    body.rows(24.0, rows.len(), |mut row| {
                        let i = rows[row.index()];
                        let e = &data.entries[i];
                        row.set_selected(sel == Some(i));
                        row.col(|ui| {
                            ui.add(egui::Label::new(&e.name).truncate().selectable(false));
                        });
                        row.col(|ui| {
                            let v = e.display(sys);
                            let t = if e.is_table() { RichText::new(v).color(ACCENT) } else { RichText::new(v) };
                            ui.add(egui::Label::new(t).truncate().selectable(false));
                        });
                        if row.response().clicked() {
                            clicked = Some(i);
                        }
                    });
                });
        });
        self.tune.filter = filter;
        self.tune.show_internal = show_internal;
        if let Some(i) = clicked {
            self.tune.selected = Some(i);
            self.tune.page = 0;
        }
    }

    fn tune_detail(&mut self, ui: &mut egui::Ui, e: &TuneEntry, sys: UnitSystem) {
        ui.add_space(6.0);
        ui.label(RichText::new(&e.name).strong().size(17.0));
        ui.label(RichText::new(format!("{} · setting {}", e.module, e.id)).weak());
        if !e.description.is_empty() {
            ui.add_space(4.0);
            ui.label(&e.description);
        }
        ui.add_space(6.0);
        let conv = e.converter(sys);
        if let Some(u) = e.unit_code {
            ui.label(RichText::new(format!("Units: {} ({})", if conv.unit.is_empty() { "-" } else { conv.unit }, unit_type_name(u))).weak());
        }
        if !e.is_table() {
            ui.label(RichText::new(e.display(sys)).size(20.0).strong().color(ACCENT));
            if let Some(&v) = e.raw.first() {
                ui.label(RichText::new(format!("Stored value {v}")).weak());
            }
            if !e.list.is_empty() {
                ui.add_space(6.0);
                ui.label(RichText::new("Choices").strong());
                for (k, t) in &e.list {
                    let on = e.raw.first() == Some(k);
                    ui.label(if on { RichText::new(format!("● {t}")).color(ACCENT) } else { RichText::new(format!("○ {t}")).weak() });
                }
            }
            if e.raw.is_empty() {
                ui.label(RichText::new(format!("Raw bytes: {}", e.hex)).monospace());
            }
            return;
        }
        let dims = &e.dims;
        let (pages, rows, cols) = match dims.len() {
            3 => (dims[0].max(1), dims[1].max(1), dims[2].max(1)),
            2 => (1, dims[0].max(1), dims[1].max(1)),
            _ => (1, 1, e.raw.len().max(1)),
        };
        let col_axis = e.col_axis.as_ref();
        let row_axis = e.row_axis.as_ref();
        let used_cols = col_axis.map(|a| a.0.len()).filter(|&n| n > 0 && n <= cols).unwrap_or(cols);
        let used_rows = row_axis.map(|a| a.0.len()).filter(|&n| n > 0 && n <= rows).unwrap_or(rows);
        if pages > 1 {
            ui.horizontal(|ui| {
                ui.label("Layer");
                ui.add(egui::DragValue::new(&mut self.tune.page).range(0..=pages - 1));
                ui.label(RichText::new(format!("of {pages}")).weak());
            });
        }
        let page = self.tune.page.min(pages - 1);
        let axis_fmt = |a: Option<&(Vec<i64>, Option<u16>, String)>, i: usize| -> String {
            match a {
                Some((v, u, _)) if i < v.len() => {
                    let c = u.map(|u| Converter::for_type(u, sys)).unwrap_or_else(Converter::identity);
                    c.format(c.convert(v[i] as f64))
                }
                _ => format!("{}", i + 1),
            }
        };
        for (axis, word) in [(col_axis, "Across"), (row_axis, "Down")] {
            if let Some((_, u, name)) = axis {
                let c = u.map(|u| Converter::for_type(u, sys)).unwrap_or_else(Converter::identity);
                let unit = if c.unit.is_empty() { String::new() } else { format!(" ({})", c.unit) };
                ui.label(RichText::new(format!("{word}: {name}{unit}")).weak());
            }
        }
        ui.add_space(4.0);
        let vals: Vec<f64> = (0..used_rows)
            .flat_map(|r| (0..used_cols).map(move |c| (r, c)))
            .filter_map(|(r, c)| e.raw.get(page * rows * cols + r * cols + c).map(|&v| conv.convert(v as f64)))
            .collect();
        let lo = vals.iter().cloned().fold(f64::INFINITY, f64::min);
        let hi = vals.iter().cloned().fold(f64::NEG_INFINITY, f64::max);
        egui::Grid::new(("tbl", e.id)).spacing([2.0, 2.0]).show(ui, |ui| {
            if cols > 1 && rows > 1 {
                ui.label("");
            }
            if cols > 1 {
                for c in 0..used_cols {
                    ui.label(RichText::new(axis_fmt(col_axis, c)).monospace().strong().size(11.0));
                }
                ui.end_row();
            }
            for r in 0..used_rows {
                if rows > 1 {
                    ui.label(RichText::new(axis_fmt(row_axis, r)).monospace().strong().size(11.0));
                }
                for c in 0..used_cols {
                    let idx = page * rows * cols + r * cols + c;
                    let Some(&raw) = e.raw.get(idx) else { continue };
                    let v = conv.convert(raw as f64);
                    let f = if hi > lo { ((v - lo) / (hi - lo)) as f32 } else { 0.5 };
                    let bg = Color32::from_rgb((40.0 + 170.0 * f) as u8, (60.0 + 70.0 * (1.0 - (f - 0.5).abs() * 2.0)) as u8, (170.0 - 130.0 * f) as u8);
                    egui::Frame::none().fill(bg).inner_margin(egui::Margin::symmetric(3.0, 1.0)).show(ui, |ui| {
                        ui.label(RichText::new(conv.format(v)).monospace().size(11.0).color(Color32::WHITE));
                    });
                }
                ui.end_row();
            }
        });
        if used_rows < rows || used_cols < cols {
            ui.label(RichText::new(format!("Showing the {used_rows} × {used_cols} cells the axes use (the table holds {rows} × {cols}).")).weak());
        }
    }

    // ---------------------------------------------------------------- Info
    fn info_tab(&mut self, ctx: &egui::Context) {
        let log = self.log.clone().unwrap();
        let mut reload: Option<PathBuf> = None;
        let mut open_nsp = false;
        egui::CentralPanel::default().show(ctx, |ui| {
            egui::ScrollArea::vertical().show(ui, |ui| {
                ui.label(RichText::new("About this log").strong().size(18.0));
                egui::Grid::new("info").num_columns(2).spacing([16.0, 6.0]).show(ui, |ui| {
                    let rows = [
                        ("File", log.path.clone()),
                        ("Log inside", log.hlg_name.clone()),
                        ("Started", if log.start.is_empty() { "unknown".into() } else { log.start.clone() }),
                        ("ECU serial", log.serial.clone()),
                        ("Log number", log.log_number.map(|n| n.to_string()).unwrap_or("—".into())),
                        ("Length", format!("{} ({:.1} s)", fmt_time(log.duration()), log.duration())),
                        ("Channels", log.channels.len().to_string()),
                        ("Bundled tune", log.bundled_map.as_ref().map(|m| m.0.clone()).unwrap_or("none".into())),
                    ];
                    for (k, v) in rows {
                        ui.label(RichText::new(k).weak());
                        ui.label(v);
                        ui.end_row();
                    }
                });
                ui.add_space(10.0);
                ui.horizontal(|ui| {
                    ui.label(RichText::new("Haltech NSP compatibility").strong());
                    if self.nsp_exe.is_some() && ui.small_button("🗗 Open in NSP").clicked() {
                        open_nsp = true;
                    }
                });
                let d = &log.diagnosis;
                let fixable = d.repair_fixes_nsp() || (d.headers_without_date > 0 && !d.empty());
                if d.nsp_readable() && d.headers_without_date == 0 {
                    ui.label(RichText::new("✔ Haltech NSP can open this log.").color(Color32::from_rgb(110, 210, 140)));
                } else {
                    let col = if d.nsp_readable() { Color32::from_rgb(240, 180, 60) } else { Color32::from_rgb(235, 90, 80) };
                    let head = if d.nsp_readable() { "NSP can open this log, but:" } else { "Haltech NSP can't open this log (\"Packet read error\"):" };
                    ui.label(RichText::new(head).color(col));
                    ui.label(d.summary());
                    if fixable {
                        ui.horizontal(|ui| {
                            let src = PathBuf::from(&log.path);
                            if ui.button("💾 Save repaired copy…").on_hover_text("Writes a fixed copy; the original stays as it is").clicked() {
                                let stem = src.file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_default();
                                let ext = src.extension().map(|s| s.to_string_lossy().to_string()).unwrap_or_else(|| "hlgzip".into());
                                let mut dlg = rfd::FileDialog::new().set_file_name(format!("{stem}-fixed.{ext}"));
                                if let Some(dir) = src.parent() {
                                    dlg = dlg.set_directory(dir);
                                }
                                if let Some(dst) = dlg.save_file() {
                                    self.repair_note = Some(match crate::repair::repair_to(&src, &dst) {
                                        Ok(r) => format!("Saved {} ({} timestamps fixed, {} dates filled).", r.written, r.stats.timestamps_fixed, r.stats.header_dates_filled),
                                        Err(e) => format!("Repair failed: {e}"),
                                    });
                                }
                            }
                            if ui.button("🛠 Repair this file").on_hover_text("Fixes the file where it is; the original is copied to a \"DynoLens backup\" folder next to it first").clicked() {
                                let root = src.parent().map(|p| p.to_path_buf()).unwrap_or_default();
                                self.repair_note = Some(match crate::repair::repair_in_place(&src, &root) {
                                    Ok(r) => {
                                        reload = Some(src.clone());
                                        format!("Repaired ({} timestamps fixed, {} dates filled). Backup (checked before the change) at {}.", r.stats.timestamps_fixed, r.stats.header_dates_filled, r.backup.unwrap_or_default())
                                    }
                                    Err(e) => format!("Repair failed: {e}"),
                                });
                            }
                        });
                    }
                }
                if let Some(b) = self.backup_status.clone() {
                    ui.add_space(6.0);
                    egui::Frame::group(ui.style()).fill(Color32::from_rgb(34, 36, 43)).show(ui, |ui| {
                        if b.can_revert() {
                            ui.label(RichText::new(format!(
                                "↩ DynoLens changed this file ({}{}).",
                                if b.last_action.is_empty() { "changed".into() } else { b.last_action.clone() },
                                b.last_change.as_ref().map(|t| format!(" on {t}")).unwrap_or_default()
                            )).strong());
                            ui.label(RichText::new(format!("Original backed up {} at {}", b.backed_up, b.original_backup.display())).weak());
                            if !self.confirm_log_revert {
                                if ui.button("↩ Revert to backup").on_hover_text("Put the file back exactly as it was before DynoLens changed it (the current version is backed up first)").clicked() {
                                    self.confirm_log_revert = true;
                                }
                            } else {
                                ui.horizontal(|ui| {
                                    ui.label("Put the original back?");
                                    if ui.button(RichText::new("Revert").strong()).clicked() {
                                        self.confirm_log_revert = false;
                                        let src = PathBuf::from(&log.path);
                                        self.repair_note = Some(match crate::backup::revert(&src) {
                                            Ok(m) => {
                                                reload = Some(src.clone());
                                                m
                                            }
                                            Err(e) => format!("Not reverted: {e}"),
                                        });
                                    }
                                    if ui.button("Cancel").clicked() {
                                        self.confirm_log_revert = false;
                                    }
                                });
                            }
                        } else if b.matches_original {
                            ui.label(RichText::new(format!("This file matches its original backup ({}).", b.backed_up)).weak());
                        } else if !b.original_backup_exists {
                            ui.label(RichText::new(format!("A backup was recorded but is missing: {}", b.original_backup.display())).color(Color32::from_rgb(240, 180, 60)));
                        }
                    });
                }
                if let Some(n) = &self.repair_note {
                    ui.label(RichText::new(n).weak());
                }
                ui.add_space(10.0);
                ui.label(RichText::new("Logging groups").strong());
                for (g, grp) in log.groups.iter().enumerate() {
                    if grp.times.is_empty() {
                        continue;
                    }
                    let span = grp.times.last().unwrap() - grp.times[0];
                    let rate = if span > 0.0 { (grp.times.len() - 1) as f64 / span } else { 0.0 };
                    ui.label(format!("Group {g}: {} channels, {} samples, about {:.1} samples per second", grp.ids.len(), grp.times.len(), rate));
                }
                if !log.notes.is_empty() {
                    ui.add_space(10.0);
                    ui.label(RichText::new("Notes").strong());
                    for n in &log.notes {
                        ui.label(n);
                    }
                }
                ui.add_space(14.0);
                ui.label(RichText::new("Use with AI tools").strong());
                ui.label(RichText::new("AI assistants (Claude Code, Claude Desktop, Cursor…) can open logs, read channels, find pulls, run the dyno, read the tune and export CSVs through this app's built-in MCP server. Add this to the assistant's MCP settings:").weak());
                let snippet = crate::ai::mcp_config_snippet();
                ui.add(egui::TextEdit::multiline(&mut snippet.as_str()).code_editor().desired_rows(7).desired_width(f32::INFINITY));
                ui.horizontal(|ui| {
                    if ui.button("📋 Copy MCP settings").clicked() {
                        ui.ctx().copy_text(snippet.clone());
                    }
                    if ui.button("📋 Copy this log's path").clicked() {
                        ui.ctx().copy_text(log.path.clone());
                    }
                });
                ui.label(RichText::new("Scripts can use the same tools from a terminal: dynolens call log_info '{\"path\": \"…\"}'  (dynolens tools lists them).").weak().monospace());
                ui.add_space(10.0);
                ui.label(RichText::new("Records").weak());
                ui.label(RichText::new(log.record_counts.iter().map(|(t, n)| format!("type 0x{t:02X}: {n}")).collect::<Vec<_>>().join(" · ")).weak().monospace());
            });
        });
        if let Some(p) = reload {
            self.start_load(p, ctx);
            self.tab = Tab::Info;
        }
        if open_nsp {
            self.open_in_nsp(&PathBuf::from(&log.path), ctx);
        }
    }
}
