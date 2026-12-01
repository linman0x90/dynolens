#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod ai;
mod app;
mod backup;
mod checks;
mod dashboard;
mod repair;
mod workspace;
mod crypto;
mod csv_export;
mod dyno;
mod hlg;
mod knock;
mod nsp;
mod pulls;
mod tune;
mod units;
mod units_table;

use std::path::PathBuf;

/// A release build has no console window; when run from a terminal for a text command, borrow the
/// terminal's console so the output shows (pipes from AI tools are used as they are).
fn use_parent_console() {
    #[cfg(windows)]
    {
        extern "system" {
            fn GetStdHandle(n: u32) -> isize;
            fn AttachConsole(pid: u32) -> i32;
        }
        const STD_OUTPUT_HANDLE: u32 = -11i32 as u32;
        unsafe {
            let h = GetStdHandle(STD_OUTPUT_HANDLE);
            if h == 0 || h == -1 {
                AttachConsole(u32::MAX);
            }
        }
    }
}

fn main() -> eframe::Result<()> {
    let args: Vec<String> = std::env::args().collect();
    match args.get(1).map(|s| s.as_str()) {
        Some("mcp") => {
            ai::run_mcp();
            return Ok(());
        }
        Some("tools") => {
            use_parent_console();
            println!("{}", serde_json::to_string_pretty(&ai::tool_list()).unwrap_or_default());
            return Ok(());
        }
        Some("call") => {
            use_parent_console();
            std::process::exit(ai::run_cli(&args[2..]));
        }
        Some("--help") | Some("-h") | Some("help") => {
            use_parent_console();
            println!("DynoLens
  dynolens [log | folder]              open the window (a log opens on Graphs, a folder on the Dashboard)
  dynolens mcp                         MCP server for AI tools (stdin/stdout)
  dynolens tools                       list the AI/script tools as JSON
  dynolens call <tool> '<json>'        run one tool, print JSON
  dynolens --export-csv <log> <csv>    write a Haltech-style CSV
  dynolens --report <log>              text summary
See AI_TOOLS.md.");
            return Ok(());
        }
        _ => {}
    }
    let mut screenshot: Option<PathBuf> = None;
    let mut open: Option<PathBuf> = None;
    let mut i = 1;
    while i < args.len() {
        match args[i].as_str() {
            "--screenshot" if i + 1 < args.len() => {
                screenshot = Some(PathBuf::from(&args[i + 1]));
                i += 1;
            }
            "--folder" if i + 1 < args.len() => {
                std::env::set_var("DYNOLENS_START_FOLDER", &args[i + 1]);
                i += 1;
            }
            "--tab" if i + 1 < args.len() => {
                std::env::set_var("DYNOLENS_START_TAB", &args[i + 1]);
                i += 1;
            }
            "--open" if i + 1 < args.len() => {
                open = Some(PathBuf::from(&args[i + 1]));
                i += 1;
            }
            other if !other.starts_with("--") => open = Some(PathBuf::from(other)),
            _ => {}
        }
        i += 1;
    }

    if let Some(pos) = args.iter().position(|a| a == "--repair") {
        use_parent_console();
        let Some(src) = args.get(pos + 1).map(PathBuf::from) else {
            println!("usage: dynolens --repair <log> [<repaired copy>]   (without a copy path the file is fixed in place, original backed up)");
            return Ok(());
        };
        let res = match args.get(pos + 2) {
            Some(dst) => repair::repair_to(&src, std::path::Path::new(dst)),
            None => repair::repair_in_place(&src, src.parent().unwrap_or(std::path::Path::new("."))),
        };
        match res {
            Ok(r) => println!("{}", serde_json::to_string_pretty(&r).unwrap_or_default()),
            Err(e) => println!("ERROR {e}"),
        }
        return Ok(());
    }
    if let Some(pos) = args.iter().position(|a| a == "--open-in-nsp") {
        use_parent_console();
        let (Some(f), Some(exe)) = (args.get(pos + 1), nsp::find_nsp("")) else {
            println!("usage: dynolens --open-in-nsp <log>   (needs Haltech NSP installed)");
            return Ok(());
        };
        match nsp::open_in_nsp(std::path::Path::new(f), &exe) {
            Ok(m) => println!("OK {m}"),
            Err(e) => println!("ERROR {e}"),
        }
        return Ok(());
    }
    if let Some(pos) = args.iter().position(|a| a == "--revert") {
        use_parent_console();
        match args.get(pos + 1) {
            Some(f) => match backup::revert(std::path::Path::new(f)) {
                Ok(m) => println!("{m}"),
                Err(e) => println!("ERROR {e}"),
            },
            None => println!("usage: dynolens --revert <file>"),
        }
        return Ok(());
    }
    if let Some(pos) = args.iter().position(|a| a == "--check-folder") {
        use_parent_console();
        let Some(dir) = args.get(pos + 1) else { return Ok(()) };
        let files = workspace::scan(std::path::Path::new(dir), true);
        let defs = checks::builtin_checks();
        let t0 = std::time::Instant::now();
        let popt = pulls::PullOptions::default();
        let results: Vec<checks::FileResult> = files.iter().map(|f| checks::check_file_with(f, &defs, Some(&popt))).collect();
        println!("{} logs in {:?}", results.len(), t0.elapsed());
        for c in &defs {
            let t = checks::tally(&results, &c.id);
            println!("  {:<38} failed {:>4} (fixable {:>4})  passed {:>4}  n/a {:>4}  errors {:>3}", c.name, t.failed, t.fixable, t.passed, t.not_applicable, t.errors);
        }
        let with_pulls: Vec<&checks::FileResult> = results.iter().filter(|r| r.pulls.unwrap_or(0) > 0).collect();
        println!("pulls: {} in {} logs", with_pulls.iter().map(|r| r.pulls.unwrap_or(0)).sum::<usize>(), with_pulls.len());
        for r in results.iter().filter(|r| r.pulls.unwrap_or(0) > 0 || r.max_map.map(|m| units::Converter::for_type(m.1, units::UnitSystem::Metric).convert_raw(m.0) > 0.5).unwrap_or(false)) {
            let boost = r.max_map.map(|m| units::Converter::for_type(m.1, units::UnitSystem::Metric).convert_raw(m.0)).unwrap_or(f64::NAN);
            println!("  {:<45} pulls {:>2}  max RPM {:>5.0}  max MAP {:>6.1} kPa", r.file.name, r.pulls.unwrap_or(0), r.max_rpm.unwrap_or(f64::NAN), boost);
        }
        return Ok(());
    }
    if args.iter().any(|a| a == "--export-csv" || a == "--report") {
        use_parent_console();
    }
    if let Some(pos) = args.iter().position(|a| a == "--export-csv") {
        if let (Some(i), Some(o)) = (args.get(pos + 1), args.get(pos + 2)) {
            let t0 = std::time::Instant::now();
            match csv_export::export(std::path::Path::new(i), std::path::Path::new(o)) {
                Ok(s) => println!("wrote {} rows, {} channels in {:?} {}", s.rows, s.channels, t0.elapsed(), s.note.unwrap_or_default()),
                Err(e) => println!("ERROR {e}"),
            }
            return Ok(());
        }
    }
    if let Some(pos) = args.iter().position(|a| a == "--report") {
        if let Some(p) = args.get(pos + 1) {
            report(&PathBuf::from(p));
            return Ok(());
        }
    }

    let mut viewport = egui::ViewportBuilder::default()
        .with_title("DynoLens")
        .with_inner_size([1360.0, 860.0])
        .with_min_inner_size([900.0, 560.0]);
    if screenshot.is_some() {
        viewport = viewport.with_active(false);
        #[cfg(target_os = "windows")]
        {
            viewport = viewport.with_window_level(egui::WindowLevel::AlwaysOnBottom);
        }
    }
    let mut options = eframe::NativeOptions { viewport, ..Default::default() };
    #[cfg(target_os = "macos")]
    if screenshot.is_some() {
        options.event_loop_builder = Some(Box::new(|b| {
            use winit::platform::macos::EventLoopBuilderExtMacOS;
            b.with_activate_ignoring_other_apps(false);
        }));
    }
    if screenshot.is_some() {
        // Keep the check's run free of saved state from normal use.
        options.persist_window = false;
    }
    run(options, screenshot, open)
}

/// `--report <log>`: print what the app finds in a log (for checking without the window).
fn report(path: &std::path::Path) {
    use units::{Converter, UnitSystem};
    let t0 = std::time::Instant::now();
    let log = match hlg::open(path) {
        Ok(l) => l,
        Err(e) => {
            println!("ERROR {e}");
            return;
        }
    };
    println!("file {} | hlg {} | start {} | serial {} | log# {:?}", log.file_name, log.hlg_name, log.start, log.serial, log.log_number);
    println!("channels {} | duration {:.1}s | samples {} | read in {:?}", log.channels.len(), log.duration(), log.sample_count(), t0.elapsed());
    for (g, grp) in log.groups.iter().enumerate() {
        println!("  group {g}: {} ch, {} samples, t {:.2}..{:.2}", grp.ids.len(), grp.times.len(), grp.times.first().unwrap_or(&0.0), grp.times.last().unwrap_or(&0.0));
    }
    for n in &log.notes {
        println!("  note: {n}");
    }
    let pick = pulls::ChannelPick::auto(&log);
    for (label, ch) in [("rpm", pick.rpm), ("tps", pick.throttle), ("gear", pick.gear), ("speed", pick.speed), ("map", pick.map), ("lambda", pick.lambda)] {
        if let Some(c) = ch {
            let ch = &log.channels[c];
            let conv = Converter::for_type(ch.unit_type, UnitSystem::Metric);
            let vals: Vec<f64> = log.raw(c).iter().map(|&r| conv.convert_raw(r)).filter(|v| v.is_finite()).collect();
            let mx = vals.iter().cloned().fold(f64::NEG_INFINITY, f64::max);
            let mn = vals.iter().cloned().fold(f64::INFINITY, f64::min);
            println!("  {label}: {} (id {}, {}) range {mn:.2}..{mx:.2} {}", ch.name, ch.id, units::unit_type_name(ch.unit_type), conv.unit);
        }
    }
    let opts = pulls::PullOptions::default();
    match pulls::find_pulls(&log, &pick, &opts) {
        Ok(ps) => {
            println!("pulls {}", ps.len());
            let car = dyno::Vehicle::default();
            for p in ps.iter().take(12) {
                let d = dyno::calculate(&log, &pick, p, &car);
                let dy = match &d {
                    Ok(r) => format!("{:.1} whp @{:.0}, {:.1} lbft @{:.0}, rough {:.3}%", r.peak_hp, r.peak_hp_rpm, r.peak_tq, r.peak_tq_rpm, dyno::roughness(r)),
                    Err(e) => e.clone(),
                };
                let ratio = dyno::estimate_total_ratio(&log, &pick, p, car.tire_circ_m());
                println!(
                    "  #{} gear {:?} t {:.1}-{:.1} ({:.2}s) rpm {:.0}-{:.0} kmh {:.0}-{:.0} map {:.1} | {dy} | overall ratio {:?}",
                    p.number, p.gear, p.t_start, p.t_end, p.duration(), p.rpm_start, p.rpm_end, p.speed_start, p.speed_end, p.peak_map, ratio
                );
            }
        }
        Err(e) => println!("pulls error: {e}"),
    }
    if let Some((name, bytes)) = &log.bundled_map {
        let t1 = std::time::Instant::now();
        match tune::open_map(bytes) {
            Ok(map) => {
                println!("tune {name}: profile '{}' fw {} md5 {} values {}", map.meta.profile_name, tune::short_version(&map.meta.version), map.meta.hdef_md5, map.values.len());
                let dir = std::path::Path::new(tune::DEFAULT_DEFINITIONS_DIR);
                let def = tune::find_definition(dir, &map.meta).and_then(|p| tune::load_definition(&p).ok());
                println!("  definition {:?} ({} settings) in {:?}", def.as_ref().map(|d| d.file.clone()), def.as_ref().map(|d| d.settings.len()).unwrap_or(0), t1.elapsed());
                let entries = tune::build_entries(&map, def.as_ref());
                let shown = entries.iter().filter(|e| !e.internal).count();
                println!("  entries {} ({} shown by default)", entries.len(), shown);
                for key in ["TDC Angle", "Base Ignition Angle Table", "Injector", "Rev Limit", "Fuel - Base", "Engine Capacity", "Number of Cylinders"] {
                    for e in entries.iter().filter(|e| e.name.contains(key)).take(2) {
                        println!("   [{}] {} = {} ({:?}, axes {:?}/{:?})", e.module, e.name, e.display(UnitSystem::Metric), e.dims,
                            e.col_axis.as_ref().map(|a| (a.0.len(), a.2.clone())), e.row_axis.as_ref().map(|a| (a.0.len(), a.2.clone())));
                        if e.dims.len() == 3 && e.dims[1] > 1 {
                            let cols = e.dims[2];
                            let conv = e.converter(UnitSystem::Metric);
                            if let Some(a) = &e.col_axis {
                                println!("      cols: {:?}", a.0.iter().take(12).collect::<Vec<_>>());
                            }
                            if let Some(a) = &e.row_axis {
                                println!("      rows: {:?}", a.0.iter().take(21).collect::<Vec<_>>());
                            }
                            for r in [0usize, 5, 10, 15, 20] {
                                let row: Vec<String> = (0..12).map(|c| conv.format(conv.convert(e.raw[r * cols + c] as f64))).collect();
                                println!("      r{r:2}: {}", row.join(" "));
                            }
                        }
                    }
                }
            }
            Err(e) => println!("tune error: {e}"),
        }
    }
}

/// The app was called "HLG Log Analyzer" before; carry its saved settings over once.
fn migrate_old_settings() {
    if let Some(old) = eframe::storage_dir("HLG Log Analyzer") {
        if let Some(new) = eframe::storage_dir("DynoLens") {
            let old_file = old.join("app.ron");
            let new_file = new.join("app.ron");
            if old_file.exists() && !new_file.exists() {
                let _ = std::fs::create_dir_all(&new);
                let _ = std::fs::copy(&old_file, &new_file);
            }
        }
    }
}

fn run(options: eframe::NativeOptions, screenshot: Option<PathBuf>, open: Option<PathBuf>) -> eframe::Result<()> {
    if screenshot.is_none() {
        migrate_old_settings();
    }
    eframe::run_native(
        "DynoLens",
        options,
        Box::new(move |cc| Ok(Box::new(app::App::new(cc, screenshot, open)))),
    )
}
