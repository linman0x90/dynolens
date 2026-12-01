//! Hand a log over to Haltech NSP and have NSP open it.
//!
//! NSP can't be told to open a log from outside: its command line only takes a .nexmap tune
//! (NSP.dll A.L.A(string[]) → BM.qW) and its named pipe belongs to the updater. Its main form does
//! accept a *.hlgzip dropped on it (BM drag-drop handler → BM.a(path, false), the same call its
//! "Choose Log for Playback" menu ends in). So "Open in NSP" starts NSP if needed and drops the log
//! on NSP's title bar with an ordinary OLE drag-and-drop (nsp_open.ps1), exactly like dragging it
//! from File Explorer; the drop is only let go while the pointer is over NSP. With a map loaded NSP
//! then asks "Use the current map or the map from log file?"; that choice is left to the person. If
//! the drop can't be made, the log is shown selected in File Explorer to drag in by hand.
use std::path::{Path, PathBuf};
use std::process::Command;

pub const DEFAULT_NSP: &str = r"C:\Program Files (x86)\Haltech\Nexus Software\Haltech NSP\NSP.exe";

/// The configured NSP.exe, the default install, or any NSP.exe under Program Files\Haltech.
pub fn find_nsp(configured: &str) -> Option<PathBuf> {
    let c = PathBuf::from(configured.trim());
    if !configured.trim().is_empty() && c.is_file() {
        return Some(c);
    }
    let d = PathBuf::from(DEFAULT_NSP);
    if d.is_file() {
        return Some(d);
    }
    for base in [std::env::var_os("ProgramFiles(x86)"), std::env::var_os("ProgramFiles")].into_iter().flatten() {
        let root = PathBuf::from(base).join("Haltech");
        let mut stack = vec![(root, 0)];
        while let Some((dir, depth)) = stack.pop() {
            let Ok(rd) = std::fs::read_dir(&dir) else { continue };
            for e in rd.flatten() {
                let p = e.path();
                if p.is_dir() && depth < 3 {
                    stack.push((p, depth + 1));
                } else if p.file_name().map(|n| n.eq_ignore_ascii_case("NSP.exe")).unwrap_or(false) {
                    return Some(p);
                }
            }
        }
    }
    None
}

/// Is an NSP.exe process running?
pub fn is_running() -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        if let Ok(out) = Command::new("tasklist").args(["/FI", "IMAGENAME eq NSP.exe", "/NH", "/FO", "CSV"]).creation_flags(CREATE_NO_WINDOW).output() {
            return String::from_utf8_lossy(&out.stdout).to_ascii_lowercase().contains("\"nsp.exe\"");
        }
    }
    false
}

/// Show the file selected in File Explorer.
pub fn reveal(file: &Path) {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        let p = file.to_string_lossy().replace('/', "\\");
        let _ = Command::new("explorer").raw_arg(format!("/select,\"{p}\"")).spawn();
    }
    #[cfg(not(windows))]
    {
        let _ = file;
    }
}

/// Script that drops the log onto NSP's window (OLE drag-and-drop, like dragging it from Explorer).
const OPEN_SCRIPT: &str = include_str!("nsp_open.ps1");

/// Ask the running NSP to open `log` for playback by dropping it onto NSP's window. Returns at the
/// helper's first OK:/ERR: line; the helper may keep running while NSP asks which map to use.
fn drive_nsp(log: &Path) -> Result<String, String> {
    #[cfg(windows)]
    {
        use std::io::{BufRead, Read};
        use std::os::windows::process::CommandExt;
        use std::process::Stdio;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        let script = std::env::temp_dir().join(format!("dynolens-nsp-open-{}.ps1", std::process::id()));
        std::fs::write(&script, OPEN_SCRIPT).map_err(|e| format!("Couldn't write the NSP helper: {e}"))?;
        let mut child = Command::new("powershell")
            .args(["-NoProfile", "-NonInteractive", "-ExecutionPolicy", "Bypass", "-File"])
            .arg(&script)
            .env("DYNOLENS_NSP_LOG", log.to_string_lossy().replace('/', "\\"))
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .creation_flags(CREATE_NO_WINDOW)
            .spawn()
            .map_err(|e| format!("Couldn't run Windows PowerShell: {e}"))?;
        let mut reader = std::io::BufReader::new(child.stdout.take().unwrap());
        let mut line = String::from("ERR:No answer from the NSP helper.");
        let mut buf = String::new();
        while matches!(reader.read_line(&mut buf), Ok(n) if n > 0) {
            let l = buf.trim();
            if l.starts_with("OK:") || l.starts_with("ERR:") {
                line = l.to_string();
                break;
            }
            buf.clear();
        }
        // The helper may still be waiting on NSP (its drop returns once NSP's question is answered);
        // tidy up its temporary script once it ends.
        std::thread::spawn(move || {
            let mut rest = String::new();
            let _ = reader.read_to_string(&mut rest);
            let _ = child.wait();
            let _ = std::fs::remove_file(&script);
        });
        match line.strip_prefix("OK:") {
            Some(m) => Ok(m.trim().to_string()),
            None => Err(line.trim_start_matches("ERR:").trim().to_string()),
        }
    }
    #[cfg(not(windows))]
    {
        let _ = log;
        Err("Opening logs in NSP needs Windows.".into())
    }
}

/// Start NSP if needed and have it open the log for playback. If NSP's menus can't be driven, the
/// log is shown in File Explorer to drag in (its path is also on the clipboard).
pub fn open_in_nsp(log: &Path, nsp_exe: &Path) -> Result<String, String> {
    if !is_running() {
        Command::new(nsp_exe)
            .current_dir(nsp_exe.parent().unwrap_or(Path::new(".")))
            .spawn()
            .map_err(|e| format!("Couldn't start Haltech NSP ({}): {e}", nsp_exe.display()))?;
    }
    match drive_nsp(log) {
        Ok(m) => Ok(m),
        Err(e) if e.starts_with("NSP showed an error") => Err(e),
        Err(e) => {
            reveal(log);
            Err(format!(
                "Couldn't hand it to NSP automatically ({e}). Drag the file selected in File Explorer onto NSP (its path is also copied)."
            ))
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn finds_nsp_and_checks_running() {
        // On a PC without NSP this only checks nothing panics.
        let found = super::find_nsp("");
        if std::path::Path::new(super::DEFAULT_NSP).is_file() {
            assert!(found.is_some());
        }
        let _ = super::is_running();
    }
}
