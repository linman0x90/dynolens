//! Backups before any change to an existing file, and reverting to them.
//!
//! Rule: DynoLens never changes or overwrites an existing file until a backup of that exact content
//! exists. `protect` either finds an earlier backup whose SHA-256 matches the file as it is now
//! (verified by hashing the backup again) or copies the file into `<root>/DynoLens backup/<relative
//! path>` and checks the copy's SHA-256 before returning. If it can't, the change is refused.
//! Every backup and every change is recorded in `<root>/DynoLens backup/manifest.json`, which is what
//! "Revert to backup" uses.

use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};

pub const BACKUP_FOLDER: &str = "DynoLens backup";
const MANIFEST: &str = "manifest.json";

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct Entry {
    pub id: u64,
    /// The protected file, relative to the root (forward slashes).
    pub file: String,
    /// The backup copy, relative to the backup folder.
    pub backup: String,
    pub created: String,
    /// What was about to change the file ("repair", "csv export", "revert"...).
    pub action: String,
    /// SHA-256 of the file when it was backed up (= of the backup copy).
    pub original_sha256: String,
    /// SHA-256 of the file after DynoLens changed it; None until the change is done.
    pub modified_sha256: Option<String>,
    pub modified: Option<String>,
}

#[derive(Clone, Debug, Default, serde::Serialize, serde::Deserialize)]
struct Manifest {
    version: u32,
    entries: Vec<Entry>,
}

/// A backup that is known to hold the file's current content.
#[derive(Clone, Debug, serde::Serialize)]
pub struct Protected {
    pub root: PathBuf,
    pub entry_id: u64,
    pub backup_path: PathBuf,
    /// True when an existing backup was verified instead of making a new one.
    pub reused: bool,
}

pub fn sha256_file(p: &Path) -> Result<String, String> {
    let data = std::fs::read(p).map_err(|e| format!("Could not read {}: {e}", p.display()))?;
    Ok(Sha256::digest(&data).iter().map(|b| format!("{b:02x}")).collect())
}

fn now() -> String {
    chrono::Local::now().format("%Y-%m-%d %H:%M:%S").to_string()
}

fn rel_of(file: &Path, root: &Path) -> String {
    file.strip_prefix(root)
        .map(|r| r.to_string_lossy().replace('\\', "/"))
        .unwrap_or_else(|_| file.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default())
}

fn backup_dir(root: &Path) -> PathBuf {
    root.join(BACKUP_FOLDER)
}

fn load(root: &Path) -> Manifest {
    std::fs::read_to_string(backup_dir(root).join(MANIFEST))
        .ok()
        .and_then(|t| serde_json::from_str(&t).ok())
        .unwrap_or(Manifest { version: 1, entries: Vec::new() })
}

fn save(root: &Path, m: &Manifest) -> Result<(), String> {
    let dir = backup_dir(root);
    std::fs::create_dir_all(&dir).map_err(|e| format!("Could not make {}: {e}", dir.display()))?;
    let tmp = dir.join("manifest.json.tmp");
    std::fs::write(&tmp, serde_json::to_string_pretty(m).unwrap_or_default()).map_err(|e| format!("Could not write the backup list: {e}"))?;
    std::fs::rename(&tmp, dir.join(MANIFEST)).map_err(|e| format!("Could not save the backup list: {e}"))
}

/// Make sure a verified backup of `file`'s current content exists under `root` before it changes.
/// Returns None when the file doesn't exist yet (nothing to protect).
pub fn protect(file: &Path, root: &Path, action: &str) -> Result<Option<Protected>, String> {
    if !file.exists() {
        return Ok(None);
    }
    let current = sha256_file(file)?;
    let rel = rel_of(file, root);
    let mut m = load(root);
    // An earlier backup of exactly this content?
    for e in m.entries.iter().rev().filter(|e| e.file == rel && e.original_sha256 == current) {
        let bp = backup_dir(root).join(&e.backup);
        if bp.is_file() && sha256_file(&bp).ok().as_deref() == Some(current.as_str()) {
            return Ok(Some(Protected { root: root.to_path_buf(), entry_id: e.id, backup_path: bp, reused: true }));
        }
    }
    // Make a new one (numbered so nothing is overwritten) and verify it.
    let rel_path = PathBuf::from(&rel);
    let mut bp = backup_dir(root).join(&rel_path);
    let mut n = 1;
    while bp.exists() {
        let stem = rel_path.file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_default();
        let ext = rel_path.extension().map(|s| format!(".{}", s.to_string_lossy())).unwrap_or_default();
        bp = backup_dir(root).join(rel_path.parent().unwrap_or(Path::new(""))).join(format!("{stem} ({n}){ext}"));
        n += 1;
    }
    if let Some(dir) = bp.parent() {
        std::fs::create_dir_all(dir).map_err(|e| format!("Could not make the backup folder: {e}"))?;
    }
    std::fs::copy(file, &bp).map_err(|e| format!("Could not back up {}: {e}", file.display()))?;
    if sha256_file(&bp)? != current {
        let _ = std::fs::remove_file(&bp);
        return Err(format!("The backup of {} didn't match the original, so the file was left alone.", file.display()));
    }
    let id = m.entries.iter().map(|e| e.id).max().unwrap_or(0) + 1;
    m.entries.push(Entry {
        id,
        file: rel,
        backup: bp.strip_prefix(backup_dir(root)).map(|r| r.to_string_lossy().replace('\\', "/")).unwrap_or_default(),
        created: now(),
        action: action.into(),
        original_sha256: current,
        modified_sha256: None,
        modified: None,
    });
    save(root, &m)?;
    Ok(Some(Protected { root: root.to_path_buf(), entry_id: id, backup_path: bp, reused: false }))
}

/// Record that the protected file has now been changed.
pub fn mark_modified(p: &Protected, file: &Path, action: &str) -> Result<(), String> {
    let hash = sha256_file(file)?;
    let mut m = load(&p.root);
    if let Some(e) = m.entries.iter_mut().find(|e| e.id == p.entry_id) {
        e.modified_sha256 = Some(hash);
        e.modified = Some(now());
        e.action = action.into();
    }
    save(&p.root, &m)
}

/// Where a file's backups are recorded: the nearest parent folder holding a backup list that
/// mentions the file.
fn find_root(file: &Path) -> Option<(PathBuf, Manifest, String)> {
    let mut dir = file.parent();
    for _ in 0..8 {
        let d = dir?;
        if backup_dir(d).join(MANIFEST).is_file() {
            let m = load(d);
            let rel = rel_of(file, d);
            if m.entries.iter().any(|e| e.file == rel) {
                return Some((d.to_path_buf(), m, rel));
            }
        }
        dir = d.parent();
    }
    None
}

#[derive(Clone, Debug, serde::Serialize)]
pub struct Status {
    pub file: PathBuf,
    /// The file is exactly as DynoLens left it after a change.
    pub modified_by_dynolens: bool,
    /// The file already matches its original backup.
    pub matches_original: bool,
    pub original_backup: PathBuf,
    pub original_backup_exists: bool,
    pub backed_up: String,
    pub last_change: Option<String>,
    pub last_action: String,
}

impl Status {
    pub fn can_revert(&self) -> bool {
        self.original_backup_exists && !self.matches_original
    }
}

/// The file's first (original) backup and whether the file is currently DynoLens's modified version.
pub fn status(file: &Path) -> Option<Status> {
    let (root, m, rel) = find_root(file)?;
    let mine: Vec<&Entry> = m.entries.iter().filter(|e| e.file == rel).collect();
    let first = mine.first()?;
    let last_modified = mine.iter().filter(|e| e.modified_sha256.is_some()).max_by_key(|e| (e.modified.clone(), e.id));
    let current = sha256_file(file).ok();
    let bp = backup_dir(&root).join(&first.backup);
    Some(Status {
        file: file.to_path_buf(),
        modified_by_dynolens: current.is_some() && last_modified.map(|e| e.modified_sha256 == current).unwrap_or(false),
        matches_original: current.as_deref() == Some(first.original_sha256.as_str()),
        original_backup_exists: bp.is_file(),
        original_backup: bp,
        backed_up: first.created.clone(),
        last_change: last_modified.and_then(|e| e.modified.clone()),
        last_action: last_modified.map(|e| e.action.clone()).unwrap_or_default(),
    })
}

/// Put the file back to its original backup. The current content is backed up first (so the
/// revert can itself be undone), the restored file is verified against the backup's SHA-256, and
/// the original modified time is kept.
pub fn revert(file: &Path) -> Result<String, String> {
    let (root, m, rel) = find_root(file).ok_or("No backup is recorded for this file.")?;
    let first = m.entries.iter().find(|e| e.file == rel).ok_or("No backup is recorded for this file.")?.clone();
    let bp = backup_dir(&root).join(&first.backup);
    if !bp.is_file() {
        return Err(format!("The backup {} is missing.", bp.display()));
    }
    if sha256_file(&bp)? != first.original_sha256 {
        return Err("The backup no longer matches what was saved, so nothing was changed.".into());
    }
    if file.exists() && sha256_file(file)? == first.original_sha256 {
        return Ok("The file already matches its backup.".into());
    }
    let p = protect(file, &root, "revert")?;
    let tmp = file.with_extension("dynolens-tmp");
    std::fs::copy(&bp, &tmp).map_err(|e| format!("Could not restore the backup: {e}"))?;
    if sha256_file(&tmp)? != first.original_sha256 {
        let _ = std::fs::remove_file(&tmp);
        return Err("The restored copy didn't match the backup, so nothing was changed.".into());
    }
    std::fs::rename(&tmp, file).map_err(|e| format!("Could not replace {}: {e}", file.display()))?;
    if let Ok(t) = std::fs::metadata(&bp).and_then(|m| m.modified()) {
        if let Ok(f) = std::fs::File::options().write(true).open(file) {
            let _ = f.set_modified(t);
        }
    }
    if let Some(p) = p {
        mark_modified(&p, file, "reverted to original")?;
    }
    Ok(format!("Restored the original from {} (backed up {}).", bp.display(), first.created))
}

/// Every file under `root` with a recorded backup, with its status.
pub fn list(root: &Path) -> Vec<Status> {
    let m = load(root);
    let mut seen = std::collections::HashSet::new();
    let mut out = Vec::new();
    for e in &m.entries {
        if seen.insert(e.file.clone()) {
            let f = root.join(&e.file);
            if let Some(s) = status(&f) {
                out.push(s);
            }
        }
    }
    out
}
