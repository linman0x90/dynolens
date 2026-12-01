//! Dashboard: run the checks over a folder of logs, see what failed, fix what can be fixed.

use crate::checks::{self, Action, CheckDef, CheckKind, Cmp, Cond, FileResult, Outcome, Rule, Severity};
use crate::repair;
use crate::workspace::{self, Filter, LogFile};
use chrono::NaiveDate;
use egui::{Color32, RichText};
use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::mpsc::{channel, Receiver};
use std::sync::{Arc, Mutex};

const ACCENT: Color32 = Color32::from_rgb(232, 98, 52);
const RED: Color32 = Color32::from_rgb(235, 90, 80);
const AMBER: Color32 = Color32::from_rgb(240, 180, 60);
const GREEN: Color32 = Color32::from_rgb(110, 210, 140);
const GREY: Color32 = Color32::from_gray(150);
/// The "Log files" view in the left panel (not a check id).
const FILES_VIEW: &str = "__files";

/// What the dashboard keeps between sessions.
#[derive(Clone, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct DashSaved {
    pub folder: String,
    pub recursive: bool,
    pub filter: Filter,
    pub checks: Vec<CheckDef>,
    /// How the suggested knock table is laid out for pasting into NSP.
    pub knock_layout: crate::knock::PasteLayout,
}

impl Default for DashSaved {
    fn default() -> Self {
        DashSaved { folder: String::new(), recursive: true, filter: Filter::All, checks: checks::builtin_checks(), knock_layout: Default::default() }
    }
}

pub enum Request {
    /// Open this log in the viewer, optionally at a time (seconds).
    Open(PathBuf, Option<f64>),
    /// Hand this log to Haltech NSP.
    OpenInNsp(PathBuf),
    /// Open this log on the Pulls tab.
    OpenPulls(PathBuf),
}

enum Msg {
    Result(FileResult),
    Done,
    Repaired(Result<repair::RepairReport, String>),
}

#[derive(Default)]
pub struct Dashboard {
    files_in_folder: usize,
    results: Vec<FileResult>,
    rx: Option<Receiver<Msg>>,
    total: usize,
    done: usize,
    selected: Option<String>,
    status: String,
    date_text: String,
    number: u32,
    manage_open: bool,
    editing: Option<usize>,
    confirm: Option<(String, Vec<PathBuf>)>,
    repairing: bool,
    repair_log: Vec<String>,
    repaired: Vec<PathBuf>,
    autorun: bool,
    /// Files in the folder DynoLens changed that can be put back from their backup.
    changed: Vec<crate::backup::Status>,
    confirm_revert: Option<Vec<PathBuf>>,
    /// Show the "Open in NSP" buttons (only when Haltech NSP is installed).
    pub show_nsp: bool,
    /// Every log in the chosen folder (rescanned when the folder or sub-folder choice changes).
    files: Vec<LogFile>,
    files_key: String,
    file_sort: u8,
    file_search: String,
    pending: Option<Request>,
    /// A check (by id) waiting for "Delete" to be confirmed.
    confirm_delete: Option<String>,
    /// Pull options from the Pulls tab, used to count each log's pulls.
    pub pull_options: crate::pulls::PullOptions,
    /// Units the app shows (for max boost).
    pub units: crate::units::UnitSystem,
    knock_note: String,
}

fn sev_color(s: Severity) -> Color32 {
    match s {
        Severity::Error => RED,
        Severity::Warning => AMBER,
        Severity::Info => Color32::from_rgb(120, 170, 255),
    }
}

impl Dashboard {
    /// Show this folder's logs and check them (opening a folder lands on the Dashboard).
    pub fn open_folder(&mut self, saved: &mut DashSaved, folder: &std::path::Path) {
        saved.folder = folder.to_string_lossy().to_string();
        self.results.clear();
        self.rescan(saved, true);
        self.refresh_changed(saved);
        self.selected = Some(FILES_VIEW.to_string());
        self.autorun = true;
    }

    pub fn new(start_folder: Option<PathBuf>, saved: &mut DashSaved) -> Dashboard {
        saved.checks = checks::merged(&saved.checks);
        let mut d = Dashboard::default();
        if let Filter::FromDate(dt) = &saved.filter {
            d.date_text = dt.to_string();
        }
        if let Filter::FromLogNumber(n) = &saved.filter {
            d.number = *n;
        }
        d.selected = std::env::var("DYNOLENS_START_CHECK").ok();
        if let Some(f) = start_folder {
            saved.folder = f.to_string_lossy().to_string();
            d.autorun = true;
        }
        d.refresh_changed(saved);
        if d.selected.is_none() {
            d.selected = Some(FILES_VIEW.to_string());
        }
        d
    }

    pub fn busy(&self) -> bool {
        self.rx.is_some()
    }

    /// List the folder's logs again if the folder or the sub-folder choice changed (or `force`).
    fn rescan(&mut self, saved: &DashSaved, force: bool) {
        let key = format!("{}|{}", saved.folder, saved.recursive);
        if !force && key == self.files_key {
            return;
        }
        self.files_key = key;
        self.files = if saved.folder.is_empty() { Vec::new() } else { workspace::scan(&PathBuf::from(&saved.folder), saved.recursive) };
        self.files_in_folder = self.files.len();
    }

    fn run(&mut self, saved: &DashSaved, ctx: &egui::Context) {
        let folder = PathBuf::from(&saved.folder);
        if !folder.is_dir() {
            self.status = "Choose a folder of logs first.".into();
            return;
        }
        self.rescan(saved, true);
        let all = self.files.clone();
        let files: Vec<LogFile> = all.into_iter().filter(|f| saved.filter.keeps(f)).collect();
        self.total = files.len();
        self.done = 0;
        self.results.clear();
        self.repair_log.clear();
        if files.is_empty() {
            self.status = format!("No logs match ({}).", saved.filter.describe());
            return;
        }
        self.status = format!("Checking {} logs…", files.len());
        self.spawn_checks(files, saved.checks.clone(), ctx);
    }

    fn spawn_checks(&mut self, files: Vec<LogFile>, checks: Vec<CheckDef>, ctx: &egui::Context) {
        let (tx, rx) = channel();
        self.rx = Some(rx);
        let queue = Arc::new(Mutex::new(files.into_iter().collect::<VecDeque<_>>()));
        let checks = Arc::new(checks);
        let popt = Arc::new(self.pull_options.clone());
        let workers = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(2).clamp(1, 4);
        let left = Arc::new(Mutex::new(workers));
        for _ in 0..workers {
            let (q, c, tx, ctx, left, popt) = (queue.clone(), checks.clone(), tx.clone(), ctx.clone(), left.clone(), popt.clone());
            std::thread::spawn(move || {
                loop {
                    let next = q.lock().unwrap().pop_front();
                    let Some(f) = next else { break };
                    let _ = tx.send(Msg::Result(checks::check_file_with(&f, &c, Some(&popt))));
                    ctx.request_repaint();
                }
                let mut l = left.lock().unwrap();
                *l -= 1;
                if *l == 0 {
                    let _ = tx.send(Msg::Done);
                    ctx.request_repaint();
                }
            });
        }
    }

    fn poll(&mut self, saved: &DashSaved, ctx: &egui::Context) {
        let Some(rx) = &self.rx else { return };
        let mut finished = false;
        while let Ok(m) = rx.try_recv() {
            match m {
                Msg::Result(r) => {
                    self.done += 1;
                    match self.results.iter_mut().find(|x| x.file.path == r.file.path) {
                        Some(x) => *x = r,
                        None => self.results.push(r),
                    }
                }
                Msg::Repaired(r) => {
                    self.done += 1;
                    match r {
                        Ok(rep) => {
                            self.repair_log.push(format!(
                                "Repaired {} ({} timestamps, {} dates)",
                                rep.file, rep.stats.timestamps_fixed, rep.stats.header_dates_filled
                            ));
                            self.repaired.push(PathBuf::from(rep.file));
                        }
                        Err(e) => self.repair_log.push(format!("Not repaired: {e}")),
                    }
                }
                Msg::Done => finished = true,
            }
        }
        if finished {
            self.rx = None;
            self.refresh_changed(saved);
            if self.repairing {
                self.repairing = false;
                let files: Vec<LogFile> = self.results.iter().filter(|r| self.repaired.contains(&r.file.path)).map(|r| r.file.clone()).collect();
                self.status = format!("Repaired {} files; checking them again…", files.len());
                if !files.is_empty() {
                    self.total = files.len();
                    self.done = 0;
                    self.spawn_checks(files, saved.checks.clone(), ctx);
                }
            } else {
                self.results.sort_by(|a, b| a.file.date.cmp(&b.file.date).then(a.file.name.cmp(&b.file.name)));
                let failing: usize = saved.checks.iter().filter(|c| c.enabled && checks::tally(&self.results, &c.id).failed > 0).count();
                self.status = format!("Checked {} logs · {} checks with failures", self.results.len(), failing);
            }
        }
    }

    fn refresh_changed(&mut self, saved: &DashSaved) {
        self.changed = if saved.folder.is_empty() {
            Vec::new()
        } else {
            crate::backup::list(&PathBuf::from(&saved.folder)).into_iter().filter(|s| s.can_revert()).collect()
        };
    }

    /// Put files back from their backups (each current version is backed up first), then check them again.
    fn revert_files(&mut self, files: Vec<PathBuf>, saved: &DashSaved, ctx: &egui::Context) {
        self.repair_log.clear();
        let mut ok = Vec::new();
        for f in &files {
            match crate::backup::revert(f) {
                Ok(m) => {
                    self.repair_log.push(format!("Reverted {}: {m}", f.display()));
                    ok.push(f.clone());
                }
                Err(e) => self.repair_log.push(format!("Not reverted {}: {e}", f.display())),
            }
        }
        self.refresh_changed(saved);
        self.status = format!("Reverted {} of {} files; checking them again…", ok.len(), files.len());
        let again: Vec<LogFile> = self.results.iter().filter(|r| ok.contains(&r.file.path)).map(|r| r.file.clone()).collect();
        if !again.is_empty() {
            self.total = again.len();
            self.done = 0;
            self.spawn_checks(again, saved.checks.clone(), ctx);
        }
    }

    fn start_repair(&mut self, files: Vec<PathBuf>, root: PathBuf, ctx: &egui::Context) {
        let (tx, rx) = channel();
        self.rx = Some(rx);
        self.repairing = true;
        self.total = files.len();
        self.done = 0;
        self.repair_log.clear();
        self.repaired.clear();
        self.status = format!("Repairing {} files…", files.len());
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            for f in files {
                let _ = tx.send(Msg::Repaired(repair::repair_in_place(&f, &root)));
                ctx.request_repaint();
            }
            let _ = tx.send(Msg::Done);
            ctx.request_repaint();
        });
    }

    pub fn ui(&mut self, ctx: &egui::Context, saved: &mut DashSaved) -> Option<Request> {
        self.poll(saved, ctx);
        self.rescan(saved, false);
        if self.autorun && !self.busy() {
            self.autorun = false;
            self.run(saved, ctx);
        }
        if self.busy() {
            ctx.request_repaint_after(std::time::Duration::from_millis(150));
        }
        let mut request = None;

        egui::TopBottomPanel::top("dashhead").show(ctx, |ui| {
            ui.add_space(4.0);
            ui.horizontal(|ui| {
                ui.label(RichText::new("Log folder").strong());
                let shown = if saved.folder.is_empty() { "(none chosen)".to_string() } else { saved.folder.clone() };
                ui.label(RichText::new(shown).monospace());
                if ui.button("📂 Choose folder…").clicked() {
                    let mut dlg = rfd::FileDialog::new();
                    if !saved.folder.is_empty() {
                        dlg = dlg.set_directory(&saved.folder);
                    }
                    if let Some(d) = dlg.pick_folder() {
                        self.open_folder(saved, &d);
                    }
                }
                if !saved.folder.is_empty() && ui.small_button("⟳").on_hover_text("List the folder's logs again").clicked() {
                    self.rescan(saved, true);
                    self.refresh_changed(saved);
                }
                ui.checkbox(&mut saved.recursive, "Include sub-folders");
            });
            ui.horizontal(|ui| {
                ui.label(RichText::new("Logs to check").strong());
                let mut kind = match saved.filter {
                    Filter::All => 0,
                    Filter::FromDate(_) => 1,
                    Filter::FromLogNumber(_) => 2,
                };
                let before = kind;
                ui.radio_value(&mut kind, 0, "All");
                ui.radio_value(&mut kind, 1, "From date");
                let date_edit = ui.add_enabled(kind == 1, egui::TextEdit::singleline(&mut self.date_text).hint_text("YYYY-MM-DD").desired_width(90.0));
                ui.radio_value(&mut kind, 2, "From log number");
                let num_edit = ui.add_enabled(kind == 2, egui::DragValue::new(&mut self.number).range(0..=100000));
                if kind != before || date_edit.changed() || num_edit.changed() {
                    saved.filter = match kind {
                        1 => match NaiveDate::parse_from_str(self.date_text.trim(), "%Y-%m-%d") {
                            Ok(d) => Filter::FromDate(d),
                            Err(_) => {
                                if self.date_text.trim().is_empty() {
                                    self.date_text = chrono::Local::now().date_naive().to_string();
                                }
                                NaiveDate::parse_from_str(self.date_text.trim(), "%Y-%m-%d").map(Filter::FromDate).unwrap_or(saved.filter.clone())
                            }
                        },
                        2 => Filter::FromLogNumber(self.number),
                        _ => Filter::All,
                    };
                }
                ui.separator();
                let busy = self.busy();
                if ui.add_enabled(!busy && !saved.folder.is_empty(), egui::Button::new(RichText::new("▶ Run checks").strong())).clicked() {
                    self.run(saved, ctx);
                }
                if ui.button("⚙ Manage checks…").clicked() {
                    self.manage_open = true;
                }
                if !self.changed.is_empty()
                    && ui
                        .button(format!("↩ Changed files ({})", self.changed.len()))
                        .on_hover_text("Files DynoLens changed in this folder; each can be put back from its backup")
                        .clicked()
                {
                    self.selected = None;
                }
                if busy && self.total > 0 {
                    ui.add(egui::ProgressBar::new(self.done as f32 / self.total as f32).desired_width(160.0).text(format!("{}/{}", self.done, self.total)));
                }
            });
            if !self.status.is_empty() {
                ui.label(RichText::new(&self.status).weak());
            }
            ui.add_space(4.0);
        });

        // Check list.
        let mut rows: Vec<(usize, checks::Tally)> = saved
            .checks
            .iter()
            .enumerate()
            .filter(|(_, c)| c.enabled)
            .map(|(i, c)| (i, checks::tally(&self.results, &c.id)))
            .collect();
        rows.sort_by(|a, b| {
            let (ca, cb) = (&saved.checks[a.0], &saved.checks[b.0]);
            (b.1.failed > 0).cmp(&(a.1.failed > 0)).then(cb.severity.cmp(&ca.severity)).then(b.1.failed.cmp(&a.1.failed))
        });
        egui::SidePanel::left("checklist").default_width(330.0).resizable(true).show(ctx, |ui| {
            ui.add_space(4.0);
            let shown = self.files.iter().filter(|f| saved.filter.keeps(f)).count();
            let fsel = self.selected.as_deref() == Some(FILES_VIEW);
            let ftxt = format!("📁 Log files ({shown})");
            if ui.selectable_label(fsel, if fsel { RichText::new(ftxt).strong().color(Color32::WHITE) } else { RichText::new(ftxt) }).clicked() {
                self.selected = Some(FILES_VIEW.to_string());
            }
            let ssel = self.selected.is_none();
            if ui.selectable_label(ssel, if ssel { RichText::new("📊 Summary").strong().color(Color32::WHITE) } else { RichText::new("📊 Summary") }).clicked() {
                self.selected = None;
            }
            ui.separator();
            ui.label(RichText::new("Checks").strong().size(16.0));
            if self.results.is_empty() && !self.busy() {
                ui.label(RichText::new("Choose a folder and press Run checks.").weak());
            }
            egui::ScrollArea::vertical().auto_shrink(false).show(ui, |ui| {
                for (i, t) in &rows {
                    let c = &saved.checks[*i];
                    let sel = self.selected.as_deref() == Some(c.id.as_str());
                    let (badge, color) = if self.results.is_empty() {
                        ("–".to_string(), GREY)
                    } else if t.failed > 0 {
                        (t.failed.to_string(), sev_color(c.severity))
                    } else {
                        ("✔".to_string(), GREEN)
                    };
                    let resp = ui
                        .horizontal(|ui| {
                            let (rect, _) = ui.allocate_exact_size(egui::vec2(44.0, 22.0), egui::Sense::hover());
                            ui.painter().rect_filled(rect, 11.0, color.gamma_multiply(if t.failed > 0 { 1.0 } else { 0.35 }));
                            ui.painter().text(rect.center(), egui::Align2::CENTER_CENTER, badge, egui::FontId::proportional(13.0), Color32::WHITE);
                            let txt = if sel { RichText::new(&c.name).strong().color(Color32::WHITE) } else { RichText::new(&c.name) };
                            ui.selectable_label(sel, txt)
                        })
                        .inner;
                    if resp.clicked() {
                        self.selected = Some(c.id.clone());
                    }
                }
            });
        });

        egui::CentralPanel::default().show(ctx, |ui| {
            let Some(id) = self.selected.clone() else {
                self.overview(ui, saved);
                return;
            };
            if id == FILES_VIEW {
                self.files_view(ui, saved);
                return;
            }
            let Some(check) = saved.checks.iter().find(|c| c.id == id).cloned() else {
                self.selected = None;
                return;
            };
            let t = checks::tally(&self.results, &check.id);
            ui.horizontal(|ui| {
                ui.label(RichText::new(&check.name).strong().size(20.0));
                ui.label(RichText::new(check.severity.label()).color(sev_color(check.severity)));
                if !check.builtin {
                    ui.label(RichText::new("your check").weak());
                    if ui.small_button(RichText::new("🗑 Delete check").color(RED)).on_hover_text("Remove this check you made").clicked() {
                        self.confirm_delete = Some(check.id.clone());
                    }
                }
            });
            ui.label(&check.description);
            if let Some(r) = check.rule_text() {
                ui.label(RichText::new(format!("Rule: {r}")).weak().monospace());
            }
            ui.add_space(4.0);
            ui.label(format!("{} failed · {} passed · {} not applicable · {} couldn't be read", t.failed, t.passed, t.not_applicable, t.errors));
            if check.action() == Some(Action::RepairFiles) && t.fixable > 0 {
                let files: Vec<PathBuf> = self
                    .results
                    .iter()
                    .filter(|r| r.outcomes.iter().any(|(cid, o)| cid == &check.id && matches!(o, Outcome::Fail { fixable: true, .. })))
                    .map(|r| r.file.path.clone())
                    .collect();
                ui.add_space(6.0);
                if ui
                    .add_enabled(!self.busy(), egui::Button::new(RichText::new(format!("🛠 Repair {} file{}", files.len(), if files.len() == 1 { "" } else { "s" })).strong().color(Color32::WHITE)).fill(ACCENT))
                    .on_hover_text("Fixes the files where they are. Each original is copied to a \"DynoLens backup\" folder inside the log folder first.")
                    .clicked()
                {
                    self.confirm = Some((check.id.clone(), files));
                }
            }
            let revertable: Vec<PathBuf> = self.repaired.iter().filter(|p| self.changed.iter().any(|c| &c.file == *p)).cloned().collect();
            if !revertable.is_empty() && !self.busy() {
                if ui
                    .button(format!("↩ Revert these {} repairs", revertable.len()))
                    .on_hover_text("Put the repaired files back exactly as they were, from their backups")
                    .clicked()
                {
                    self.confirm_revert = Some(revertable);
                }
            }
            if let CheckKind::KnockThreshold { margin_db, tolerance_db } = check.kind {
                self.knock_section(ui, saved, margin_db, tolerance_db);
            }
            if !self.repair_log.is_empty() {
                egui::CollapsingHeader::new(format!("Last repair ({} lines)", self.repair_log.len())).show(ui, |ui| {
                    for l in &self.repair_log {
                        ui.label(RichText::new(l).weak());
                    }
                });
            }
            ui.separator();
            let failing: Vec<&FileResult> = self.results.iter().filter(|r| r.outcomes.iter().any(|(cid, o)| cid == &check.id && o.failed())).collect();
            let errors: Vec<(&FileResult, String)> = self
                .results
                .iter()
                .filter_map(|r| r.outcomes.iter().find(|(cid, _)| cid == &check.id).and_then(|(_, o)| if let Outcome::Error(e) = o { Some((r, e.clone())) } else { None }))
                .collect();
            use egui_extras::{Column, TableBuilder};
            TableBuilder::new(ui)
                .striped(true)
                .resizable(true)
                .cell_layout(egui::Layout::left_to_right(egui::Align::Center))
                .column(Column::initial(130.0))
                .column(Column::initial(60.0))
                .column(Column::initial(250.0))
                .column(Column::remainder().at_least(200.0))
                .column(Column::exact(110.0))
                .header(24.0, |mut h| {
                    for t in ["Date", "Log #", "File", "What was found", ""] {
                        h.col(|ui| {
                            ui.strong(t);
                        });
                    }
                })
                .body(|body| {
                    body.rows(26.0, failing.len(), |mut row| {
                        let r = failing[row.index()];
                        let (msg, at) = r
                            .outcomes
                            .iter()
                            .find(|(cid, _)| cid == &check.id)
                            .map(|(_, o)| match o {
                                Outcome::Fail { message, at_s, .. } => (message.clone(), *at_s),
                                _ => (String::new(), None),
                            })
                            .unwrap_or_default();
                        row.col(|ui| {
                            ui.label(r.file.date.map(|d| d.format("%Y-%m-%d %H:%M").to_string()).unwrap_or("—".into()));
                        });
                        row.col(|ui| {
                            ui.label(r.file.log_number.map(|n| n.to_string()).unwrap_or("—".into()));
                        });
                        row.col(|ui| {
                            ui.add(egui::Label::new(&r.file.rel).truncate()).on_hover_text(r.file.path.to_string_lossy());
                        });
                        row.col(|ui| {
                            ui.add(egui::Label::new(&msg).truncate()).on_hover_text(&msg);
                        });
                        row.col(|ui| {
                            if ui.small_button("Open").on_hover_text("Open this log (at the first occurrence)").clicked() {
                                request = Some(Request::Open(r.file.path.clone(), at));
                            }
                            if self.show_nsp && ui.small_button("NSP").on_hover_text("Open this log in Haltech NSP").clicked() {
                                request = Some(Request::OpenInNsp(r.file.path.clone()));
                            }
                        });
                    });
                });
            if !errors.is_empty() {
                egui::CollapsingHeader::new(format!("{} files couldn't be read for this check", errors.len())).show(ui, |ui| {
                    for (r, e) in errors {
                        ui.label(RichText::new(format!("{}: {e}", r.file.rel)).weak());
                    }
                });
            }
        });

        self.confirm_window(ctx, saved);
        self.revert_window(ctx, saved);
        self.manage_window(ctx, saved);
        self.delete_window(ctx, saved);
        request.or(self.pending.take())
    }

    /// Every log in the folder (as filtered), with what the checks found and what DynoLens changed.
    fn files_view(&mut self, ui: &mut egui::Ui, saved: &DashSaved) {
        ui.horizontal(|ui| {
            ui.label(RichText::new("Log files").strong().size(20.0));
            ui.label(RichText::new(if saved.folder.is_empty() { "Choose a folder above.".to_string() } else { saved.folder.clone() }).weak().monospace());
        });
        if saved.folder.is_empty() {
            return;
        }
        ui.horizontal(|ui| {
            ui.add(egui::TextEdit::singleline(&mut self.file_search).hint_text("🔍 Search file names").desired_width(220.0));
            ui.label("Sort");
            let labels = ["Newest first", "Oldest first", "Log number", "File name"];
            egui::ComboBox::from_id_salt("filesort").selected_text(labels[self.file_sort as usize % 4]).show_ui(ui, |ui| {
                for (i, l) in labels.iter().enumerate() {
                    ui.selectable_value(&mut self.file_sort, i as u8, *l);
                }
            });
        });
        let q = self.file_search.to_lowercase();
        let mut list: Vec<&LogFile> = self.files.iter().filter(|f| saved.filter.keeps(f) && (q.is_empty() || f.rel.to_lowercase().contains(&q))).collect();
        match self.file_sort {
            0 => list.sort_by(|a, b| b.date.cmp(&a.date).then(b.log_number.cmp(&a.log_number))),
            1 => list.sort_by(|a, b| a.date.cmp(&b.date).then(a.log_number.cmp(&b.log_number))),
            2 => list.sort_by(|a, b| b.log_number.cmp(&a.log_number).then(b.date.cmp(&a.date))),
            _ => list.sort_by(|a, b| a.rel.to_lowercase().cmp(&b.rel.to_lowercase())),
        }
        let checked = list.iter().filter(|f| self.results.iter().any(|r| r.file.path == f.path)).count();
        ui.label(RichText::new(format!(
            "{} logs shown ({}) of {} in the folder · {} checked{}",
            list.len(),
            saved.filter.describe(),
            self.files.len(),
            checked,
            if checked < list.len() { " — press Run checks to check the rest" } else { "" }
        )).weak());
        let mut open: Option<Request> = None;
        let mut revert: Option<PathBuf> = None;
        use egui_extras::{Column, TableBuilder};
        TableBuilder::new(ui)
            .striped(true)
            .resizable(true)
            .cell_layout(egui::Layout::left_to_right(egui::Align::Center))
            .column(Column::initial(125.0))
            .column(Column::initial(55.0))
            .column(Column::initial(70.0))
            .column(Column::initial(270.0).at_least(120.0))
            .column(Column::initial(70.0))
            .column(Column::initial(60.0))
            .column(Column::initial(75.0))
            .column(Column::initial(85.0))
            .column(Column::initial(150.0))
            .column(Column::remainder().at_least(150.0))
            .header(24.0, |mut h| {
                for t in ["Date", "Log #", "Type", "File", "Size", "Pulls", "Max RPM", "Max boost", "Checks", ""] {
                    h.col(|ui| {
                        ui.strong(t);
                    });
                }
            })
            .body(|body| {
                body.rows(26.0, list.len(), |mut row| {
                    let f = list[row.index()];
                    let result = self.results.iter().find(|r| r.file.path == f.path);
                    let changed = self.changed.iter().any(|c| c.file == f.path);
                    row.col(|ui| {
                        ui.label(f.date.map(|d| d.format("%Y-%m-%d %H:%M").to_string()).unwrap_or("—".into()));
                    });
                    row.col(|ui| {
                        let n = match (f.log_number, f.log_number_end) {
                            (Some(a), Some(b)) => format!("{a}–{b}"),
                            (Some(a), None) => a.to_string(),
                            _ => "—".into(),
                        };
                        ui.label(n);
                    });
                    row.col(|ui| {
                        ui.label(RichText::new(f.kind).weak());
                    });
                    row.col(|ui| {
                        let txt = if changed { RichText::new(format!("↩ {}", f.rel)).color(AMBER) } else { RichText::new(&f.rel) };
                        let r = ui.add(egui::Label::new(txt).truncate());
                        r.on_hover_text(if changed { format!("{}\nChanged by DynoLens (backup kept)", f.path.display()) } else { f.path.to_string_lossy().to_string() });
                    });
                    row.col(|ui| {
                        let mb = f.bytes as f64 / 1_048_576.0;
                        ui.label(if mb >= 1.0 { format!("{mb:.1} MB") } else { format!("{:.0} KB", f.bytes as f64 / 1024.0) });
                    });
                    row.col(|ui| match result.and_then(|r| r.pulls) {
                        None => {
                            ui.label(RichText::new("—").weak()).on_hover_text("Counted when the checks run");
                        }
                        Some(0) => {
                            ui.label(RichText::new("0").weak());
                        }
                        Some(n) => {
                            if ui
                                .link(RichText::new(n.to_string()).strong().color(ACCENT))
                                .on_hover_text(format!("{n} full-throttle pull{} in one gear — open the log on the Pulls tab", if n == 1 { "" } else { "s" }))
                                .clicked()
                            {
                                open = Some(Request::OpenPulls(f.path.clone()));
                            }
                        }
                    });
                    row.col(|ui| match result.and_then(|r| r.max_rpm) {
                        Some(v) => {
                            ui.label(format!("{v:.0}"));
                        }
                        None => {
                            ui.label(RichText::new("—").weak()).on_hover_text("Read when the checks run");
                        }
                    });
                    row.col(|ui| match result.and_then(|r| r.max_map) {
                        Some((raw, ut)) => {
                            let c = crate::units::Converter::for_type(ut, self.units);
                            let v = c.convert_raw(raw);
                            let kpa = crate::units::Converter::for_type(ut, crate::units::UnitSystem::Metric).convert_raw(raw);
                            if kpa > 0.5 {
                                ui.label(RichText::new(format!("{} {}", c.format(v), c.unit)).color(AMBER)).on_hover_text("Highest manifold pressure above atmospheric");
                            } else {
                                ui.label(RichText::new("none").weak()).on_hover_text(format!("Manifold pressure never went above atmospheric (highest {} {})", c.format(v), c.unit));
                            }
                        }
                        None => {
                            ui.label(RichText::new("—").weak()).on_hover_text("Read when the checks run");
                        }
                    });
                    row.col(|ui| match result {
                        None => {
                            ui.label(RichText::new("not checked").weak());
                        }
                        Some(r) => {
                            let failed: Vec<&CheckDef> = r
                                .outcomes
                                .iter()
                                .filter(|(_, o)| o.failed())
                                .filter_map(|(id, _)| saved.checks.iter().find(|c| &c.id == id))
                                .collect();
                            if failed.is_empty() {
                                ui.label(RichText::new("✔ all passed").color(GREEN));
                            } else {
                                let worst = failed.iter().map(|c| c.severity).max().unwrap_or(Severity::Info);
                                let resp = ui.label(RichText::new(format!("{} failed", failed.len())).color(sev_color(worst)));
                                resp.on_hover_text(failed.iter().map(|c| format!("• {}", c.name)).collect::<Vec<_>>().join("\n"));
                            }
                        }
                    });
                    row.col(|ui| {
                        if ui.small_button("Open").on_hover_text("Open this log in DynoLens").clicked() {
                            open = Some(Request::Open(f.path.clone(), None));
                        }
                        if self.show_nsp && ui.small_button("NSP").on_hover_text("Open this log in Haltech NSP").clicked() {
                            open = Some(Request::OpenInNsp(f.path.clone()));
                        }
                        if changed && !self.busy() && ui.small_button("↩ Revert").on_hover_text("Put this file back from its backup").clicked() {
                            revert = Some(f.path.clone());
                        }
                    });
                });
            });
        if open.is_some() {
            self.pending = open;
        }
        if let Some(p) = revert {
            self.confirm_revert = Some(vec![p]);
        }
    }

    fn overview(&mut self, ui: &mut egui::Ui, saved: &DashSaved) {
        ui.label(RichText::new("Dashboard").strong().size(20.0));
        ui.label(RichText::new("Runs every check on the chosen logs. Pick a check on the left to see which files failed and what can be done.").weak());
        ui.add_space(8.0);
        if !self.changed.is_empty() {
            egui::Frame::group(ui.style()).fill(Color32::from_rgb(34, 36, 43)).show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.label(RichText::new(format!("↩ Changed by DynoLens ({})", self.changed.len())).strong());
                    if !self.busy() && ui.button("Revert all").on_hover_text("Put every changed file back from its backup").clicked() {
                        self.confirm_revert = Some(self.changed.iter().map(|c| c.file.clone()).collect());
                    }
                });
                ui.label(RichText::new("Each original was backed up (and checked) before it was changed. Reverting backs up the current version too, so it can be undone.").weak());
                let root = PathBuf::from(&saved.folder);
                egui::ScrollArea::vertical().id_salt("changed").max_height(180.0).show(ui, |ui| {
                    for c in self.changed.clone() {
                        ui.horizontal(|ui| {
                            if !self.busy() && ui.small_button("Revert").clicked() {
                                self.confirm_revert = Some(vec![c.file.clone()]);
                            }
                            let rel = c.file.strip_prefix(&root).map(|r| r.to_string_lossy().to_string()).unwrap_or_else(|_| c.file.to_string_lossy().to_string());
                            ui.label(rel);
                            ui.label(RichText::new(format!("{} {}", c.last_action, c.last_change.clone().unwrap_or_default())).weak());
                        });
                    }
                });
            });
            ui.add_space(8.0);
        }
        if self.results.is_empty() {
            return;
        }
        let with_problems = self.results.iter().filter(|r| r.outcomes.iter().any(|(_, o)| o.failed())).count();
        ui.label(RichText::new(format!("{} logs checked (of {} in the folder) · {} with at least one failed check", self.results.len(), self.files_in_folder, with_problems)).size(15.0));
        ui.add_space(6.0);
        egui::Grid::new("overview").striped(true).spacing([18.0, 6.0]).show(ui, |ui| {
            for h in ["Check", "Failed", "Passed", "N/A"] {
                ui.strong(h);
            }
            ui.end_row();
            for c in saved.checks.iter().filter(|c| c.enabled) {
                let t = checks::tally(&self.results, &c.id);
                if ui.link(&c.name).clicked() {
                    self.selected = Some(c.id.clone());
                }
                ui.label(RichText::new(t.failed.to_string()).color(if t.failed > 0 { sev_color(c.severity) } else { GREY }));
                ui.label(t.passed.to_string());
                ui.label(RichText::new(t.not_applicable.to_string()).weak());
                ui.end_row();
            }
        });
    }

    fn revert_window(&mut self, ctx: &egui::Context, saved: &DashSaved) {
        let Some(files) = self.confirm_revert.clone() else { return };
        let mut open = true;
        let mut go = false;
        egui::Window::new("Revert to backup").collapsible(false).resizable(false).open(&mut open).show(ctx, |ui| {
            ui.label(format!("Put {} file{} back from the backup made before DynoLens changed {}?", files.len(), if files.len() == 1 { "" } else { "s" }, if files.len() == 1 { "it" } else { "them" }));
            ui.label(RichText::new("The current version of each file is backed up first, so this can be undone too.").weak());
            ui.horizontal(|ui| {
                if ui.button(RichText::new("Revert").strong()).clicked() {
                    go = true;
                }
                if ui.button("Cancel").clicked() {
                    self.confirm_revert = None;
                }
            });
        });
        if !open {
            self.confirm_revert = None;
        }
        if go {
            self.confirm_revert = None;
            self.revert_files(files, saved, ctx);
        }
    }

    fn confirm_window(&mut self, ctx: &egui::Context, saved: &DashSaved) {
        let Some((_, files)) = self.confirm.clone() else { return };
        let mut open = true;
        let mut go = false;
        egui::Window::new("Repair logs").collapsible(false).resizable(false).open(&mut open).show(ctx, |ui| {
            ui.label(format!("Repair {} file{} in place?", files.len(), if files.len() == 1 { "" } else { "s" }));
            ui.label(RichText::new(format!("A checked backup of each file is made (or an existing one verified) first, in\n{}\nand each can be reverted afterwards.", PathBuf::from(&saved.folder).join(repair::BACKUP_FOLDER).display())).weak());
            ui.label(RichText::new("Only the clock offset and missing dates are changed; every recorded value stays the same.").weak());
            ui.horizontal(|ui| {
                if ui.button(RichText::new("Repair").strong()).clicked() {
                    go = true;
                }
                if ui.button("Cancel").clicked() {
                    self.confirm = None;
                }
            });
        });
        if !open {
            self.confirm = None;
        }
        if go {
            self.confirm = None;
            self.start_repair(files, PathBuf::from(&saved.folder), ctx);
        }
    }

    /// Ask before deleting a check someone made (built-in checks can only be turned off).
    fn delete_window(&mut self, ctx: &egui::Context, saved: &mut DashSaved) {
        let Some(id) = self.confirm_delete.clone() else { return };
        let Some(check) = saved.checks.iter().find(|c| c.id == id && !c.builtin).cloned() else {
            self.confirm_delete = None;
            return;
        };
        let mut open = true;
        let mut go = false;
        let mut cancel = false;
        egui::Window::new("Delete check").collapsible(false).resizable(false).open(&mut open).show(ctx, |ui| {
            ui.label(format!("Delete the check \"{}\"?", check.name));
            ui.label(RichText::new("It can't be brought back unless you exported your checks (Manage checks… > Export…).").weak());
            ui.horizontal(|ui| {
                if ui.button(RichText::new("🗑 Delete").color(RED)).clicked() {
                    go = true;
                }
                if ui.button("Cancel").clicked() {
                    cancel = true;
                }
            });
        });
        if go {
            saved.checks.retain(|c| c.id != id);
            for r in &mut self.results {
                r.outcomes.retain(|(cid, _)| cid != &id);
            }
            if self.selected.as_deref() == Some(id.as_str()) {
                self.selected = Some(FILES_VIEW.to_string());
            }
            self.editing = None;
            self.status = format!("Deleted the check \"{}\".", check.name);
        }
        if go || cancel || !open {
            self.confirm_delete = None;
        }
    }

    /// The suggested Knock Threshold Table from every checked log, laid out for pasting into NSP.
    fn knock_section(&mut self, ui: &mut egui::Ui, saved: &mut DashSaved, margin: f64, tolerance: f64) {
        ui.add_space(6.0);
        let mut grids: Vec<&FileResult> = self.results.iter().filter(|r| r.knock.is_some()).collect();
        grids.sort_by(|a, b| b.file.date.cmp(&a.file.date).then(b.file.log_number.cmp(&a.file.log_number)));
        let newest = grids.first().map(|r| r.file.name.clone()).unwrap_or_default();
        let Some((g, used, skipped)) = crate::knock::combine(grids.iter().filter_map(|r| r.knock.as_ref())) else {
            ui.label(RichText::new("Run checks to build a suggested Knock Threshold Table (it needs logs with a knock signal and the tune saved in them).").weak());
            return;
        };
        let suggested = g.suggested(margin);
        egui::Frame::group(ui.style()).show(ui, |ui| {
            ui.label(RichText::new(format!("Suggested Knock Threshold Table — average knock signal + {margin} dB")).strong().size(16.0));
            ui.label(
                RichText::new(format!(
                    "From {used} log{} ({} samples from {}; {} samples the ECU called knock left out). Grid and starting values from the tune in {newest}.{}",
                    if used == 1 { "" } else { "s" },
                    g.samples,
                    g.sensors.join(", "),
                    g.knock_samples,
                    if skipped > 0 { format!(" {skipped} log(s) whose tune has a different grid were left out.") } else { String::new() }
                ))
                .weak(),
            );
            ui.horizontal(|ui| {
                ui.checkbox(&mut saved.knock_layout.high_at_top, "Highest value at the top")
                    .on_hover_text("NSP's default shows the side axis with its highest value at the top");
                ui.checkbox(&mut saved.knock_layout.swap, format!("{} across the top", g.row_name))
                    .on_hover_text("Tick if NSP shows this table with columns and rows swapped");
            });
            let lay = saved.knock_layout;
            let (nr, nc) = (g.rows.len(), g.cols.len());
            let mut side: Vec<usize> = (0..if lay.swap { nc } else { nr }).collect();
            if lay.high_at_top {
                side.reverse();
            }
            let top: Vec<usize> = (0..if lay.swap { nr } else { nc }).collect();
            let (top_axis, top_name, top_unit, side_axis, side_name, side_unit) = if lay.swap {
                (&g.rows, &g.row_name, &g.row_unit, &g.cols, &g.col_name, &g.col_unit)
            } else {
                (&g.cols, &g.col_name, &g.col_unit, &g.rows, &g.row_name, &g.row_unit)
            };
            ui.label(RichText::new(format!("Across: {top_name} ({top_unit}) · down: {side_name} ({side_unit}) · values in dB")).weak());
            egui::Grid::new("knockgrid").striped(true).spacing([10.0, 3.0]).show(ui, |ui| {
                ui.label("");
                for &j in &top {
                    ui.label(RichText::new(format!("{}", top_axis[j])).strong());
                }
                ui.end_row();
                for &i in &side {
                    ui.label(RichText::new(format!("{}", side_axis[i])).strong());
                    for &j in &top {
                        let (r, c) = if lay.swap { (j, i) } else { (i, j) };
                        let v = suggested[r][c];
                        let tune = g.tune[r][c];
                        let txt = match g.average(r, c) {
                            Some(avg) => {
                                let col = if (tune - v).abs() > tolerance { AMBER } else { GREEN };
                                ui.label(RichText::new(format!("{v:.1}")).color(col).monospace()).on_hover_text(format!(
                                    "Average knock signal {avg:.1} dB (weight {:.0})\nSuggested {v:.1} dB · tune now {tune:.1} dB ({:+.1})",
                                    g.weight[r][c],
                                    tune - v
                                ));
                                continue;
                            }
                            None => format!("{v:.1}"),
                        };
                        ui.label(RichText::new(txt).color(GREY).monospace()).on_hover_text("Not enough data here: the tune's value is kept");
                    }
                    ui.end_row();
                }
            });
            ui.label(RichText::new("Green: near the tune's value · amber: more than the tolerance away · grey: no data, tune's value kept.").weak().small());
            ui.horizontal(|ui| {
                if ui.button(RichText::new("📋 Copy for NSP").strong()).on_hover_text("Copies the table as NSP pastes it: tab-separated, one line per row as laid out above").clicked() {
                    let text = crate::knock::paste_text(&g, &suggested, lay);
                    ui.output_mut(|o| o.copied_text = text);
                    self.knock_note = "Copied. In NSP open the Knock Threshold Table, click its top-left cell, then press Ctrl+V. Check the axes in NSP match the ones above first (use the two ticks if they don't).".into();
                }
                if ui.button("Copy with axes").on_hover_text("For a spreadsheet: the same table with its axis values").clicked() {
                    let mut t = format!("{side_name} \\ {top_name}");
                    for &j in &top {
                        t += &format!("\t{}", top_axis[j]);
                    }
                    for &i in &side {
                        t += &format!("\n{}", side_axis[i]);
                        for &j in &top {
                            let (r, c) = if lay.swap { (j, i) } else { (i, j) };
                            t += &format!("\t{:.1}", suggested[r][c]);
                        }
                    }
                    ui.output_mut(|o| o.copied_text = t);
                    self.knock_note = "Copied with axes.".into();
                }
            });
            if !self.knock_note.is_empty() {
                ui.label(RichText::new(&self.knock_note).color(GREEN));
            }
        });
    }

    fn manage_window(&mut self, ctx: &egui::Context, saved: &mut DashSaved) {
        if !self.manage_open {
            return;
        }
        let mut open = true;
        egui::Window::new("Manage checks").default_size([760.0, 520.0]).open(&mut open).show(ctx, |ui| {
            ui.horizontal(|ui| {
                if ui.button("➕ Add rule check").clicked() {
                    let n = saved.checks.iter().filter(|c| !c.builtin).count() + 1;
                    saved.checks.push(CheckDef {
                        id: format!("user-{}-{}", n, chrono::Local::now().timestamp()),
                        name: format!("My check {n}"),
                        description: "Describe what this finds.".into(),
                        severity: Severity::Warning,
                        enabled: true,
                        builtin: false,
                        kind: CheckKind::Rule(Rule { channel: "229".into(), cmp: Cmp::Above, threshold: 100.0, when: None, min_duration_s: 1.0 }),
                    });
                    self.editing = Some(saved.checks.len() - 1);
                }
                if ui.button("Export…").on_hover_text("Save all checks to a file to share or keep").clicked() {
                    if let Some(p) = rfd::FileDialog::new().add_filter("Checks", &["json"]).set_file_name("dynolens-checks.json").save_file() {
                        let root = p.parent().map(|d| d.to_path_buf()).unwrap_or_default();
                        match crate::backup::protect(&p, &root, "checks export") {
                            Ok(g) => {
                                let _ = std::fs::write(&p, serde_json::to_string_pretty(&saved.checks).unwrap_or_default());
                                if let Some(g) = g {
                                    let _ = crate::backup::mark_modified(&g, &p, "overwritten by checks export");
                                }
                                self.status = "Checks exported.".into();
                            }
                            Err(e) => self.status = format!("Not exported: {e}"),
                        }
                    }
                }
                if ui.button("Import…").on_hover_text("Add checks from a file (checks with the same id are replaced)").clicked() {
                    if let Some(p) = rfd::FileDialog::new().add_filter("Checks", &["json"]).pick_file() {
                        match std::fs::read_to_string(&p).map_err(|e| e.to_string()).and_then(|t| serde_json::from_str::<Vec<CheckDef>>(&t).map_err(|e| e.to_string())) {
                            Ok(list) => {
                                for c in list {
                                    match saved.checks.iter_mut().find(|x| x.id == c.id) {
                                        Some(x) => *x = c,
                                        None => saved.checks.push(c),
                                    }
                                }
                                self.status = "Checks imported.".into();
                            }
                            Err(e) => self.status = format!("Couldn't import checks: {e}"),
                        }
                    }
                }
                if ui.button("Restore built-in checks").on_hover_text("Puts the starting library back as it came; your own checks stay").clicked() {
                    let user: Vec<CheckDef> = saved.checks.iter().filter(|c| !c.builtin).cloned().collect();
                    saved.checks = checks::builtin_checks();
                    saved.checks.extend(user);
                    self.editing = None;
                }
            });
            ui.separator();
            ui.columns(2, |cols| {
                egui::ScrollArea::vertical().id_salt("checklist_manage").show(&mut cols[0], |ui| {
                    for (i, c) in saved.checks.iter_mut().enumerate() {
                        ui.horizontal(|ui| {
                            ui.checkbox(&mut c.enabled, "");
                            let label = if c.builtin { c.name.clone() } else { format!("{} (yours)", c.name) };
                            if ui.selectable_label(self.editing == Some(i), label).clicked() {
                                self.editing = Some(i);
                            }
                            if !c.builtin && ui.small_button(RichText::new("🗑").color(RED)).on_hover_text("Delete this check").clicked() {
                                self.confirm_delete = Some(c.id.clone());
                            }
                        });
                    }
                });
                let ui = &mut cols[1];
                let Some(i) = self.editing.filter(|&i| i < saved.checks.len()) else {
                    ui.label(RichText::new("Pick a check to edit it. Untick a check to stop running it.").weak());
                    return;
                };
                let mut delete = false;
                let mut duplicate = false;
                {
                    let c = &mut saved.checks[i];
                    egui::Grid::new("editcheck").num_columns(2).spacing([8.0, 6.0]).show(ui, |ui| {
                        ui.label("Name");
                        ui.text_edit_singleline(&mut c.name);
                        ui.end_row();
                        ui.label("Severity");
                        egui::ComboBox::from_id_salt("sev").selected_text(c.severity.label()).show_ui(ui, |ui| {
                            for s in [Severity::Info, Severity::Warning, Severity::Error] {
                                ui.selectable_value(&mut c.severity, s, s.label());
                            }
                        });
                        ui.end_row();
                        ui.label("Description");
                        ui.add(egui::TextEdit::multiline(&mut c.description).desired_rows(3));
                        ui.end_row();
                        if let CheckKind::Rule(r) = &mut c.kind {
                            ui.label("Channel");
                            ui.text_edit_singleline(&mut r.channel).on_hover_text("Channel id (e.g. 229) or exact name (e.g. Coolant Temperature)");
                            ui.end_row();
                            ui.label("Fails when");
                            ui.horizontal(|ui| {
                                egui::ComboBox::from_id_salt("cmp").width(80.0).selected_text(r.cmp.word()).show_ui(ui, |ui| {
                                    ui.selectable_value(&mut r.cmp, Cmp::Above, "above");
                                    ui.selectable_value(&mut r.cmp, Cmp::Below, "below");
                                });
                                ui.add(egui::DragValue::new(&mut r.threshold).speed(0.1));
                                ui.label(RichText::new("metric units").weak());
                            });
                            ui.end_row();
                            ui.label("Only while");
                            let mut use_when = r.when.is_some();
                            ui.horizontal(|ui| {
                                if ui.checkbox(&mut use_when, "").changed() {
                                    r.when = if use_when { Some(Cond { channel: "225".into(), cmp: Cmp::Above, threshold: 85.0 }) } else { None };
                                }
                                if let Some(w) = &mut r.when {
                                    ui.add(egui::TextEdit::singleline(&mut w.channel).desired_width(110.0));
                                    egui::ComboBox::from_id_salt("wcmp").width(70.0).selected_text(w.cmp.word()).show_ui(ui, |ui| {
                                        ui.selectable_value(&mut w.cmp, Cmp::Above, "above");
                                        ui.selectable_value(&mut w.cmp, Cmp::Below, "below");
                                    });
                                    ui.add(egui::DragValue::new(&mut w.threshold).speed(0.1));
                                }
                            });
                            ui.end_row();
                            ui.label("For at least");
                            ui.add(egui::DragValue::new(&mut r.min_duration_s).speed(0.05).range(0.0..=600.0).suffix(" s"));
                            ui.end_row();
                        } else if let CheckKind::KnockThreshold { margin_db, tolerance_db } = &mut c.kind {
                            ui.label("Margin");
                            ui.add(egui::DragValue::new(margin_db).speed(0.1).range(0.0..=20.0).suffix(" dB")).on_hover_text("How far above the average knock signal the threshold should sit (Haltech suggests 3–5 dB)");
                            ui.end_row();
                            ui.label("Tolerance");
                            ui.add(egui::DragValue::new(tolerance_db).speed(0.1).range(0.0..=20.0).suffix(" dB")).on_hover_text("Fail when the tune's threshold is further than this from average + margin");
                            ui.end_row();
                        } else {
                            ui.label("Kind");
                            ui.label(RichText::new("File check (built in)").weak());
                            ui.end_row();
                        }
                    });
                    ui.add_space(6.0);
                    ui.horizontal(|ui| {
                        if matches!(c.kind, CheckKind::Rule(_)) && ui.button("Duplicate").clicked() {
                            duplicate = true;
                        }
                        if !c.builtin && ui.button(RichText::new("🗑 Delete").color(RED)).clicked() {
                            delete = true;
                        }
                    });
                }
                if duplicate {
                    let mut c = saved.checks[i].clone();
                    c.id = format!("user-copy-{}", chrono::Local::now().timestamp_millis());
                    c.name = format!("{} (copy)", c.name);
                    c.builtin = false;
                    saved.checks.push(c);
                    self.editing = Some(saved.checks.len() - 1);
                }
                if delete {
                    self.confirm_delete = Some(saved.checks[i].id.clone());
                }
            });
            ui.separator();
            ui.label(RichText::new("Changes apply the next time you press Run checks. Built-in checks can be turned off (untick) but not deleted; checks you made can be deleted.").weak());
        });
        if !open {
            self.manage_open = false;
        }
    }
}
