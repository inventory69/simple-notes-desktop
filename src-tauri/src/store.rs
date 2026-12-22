//! Die JSON-Dateien im Datenordner: `settings.json`, `local.json`, `sync_state.json`.
//!
//! Dateien, Format und Aufrufe wie bei `tauri-plugin-store`, das hier bis v0.17.0 lief. Das Plugin
//! leert die Datei und schreibt sie dann neu, auch beim Beenden. Bei vollem Datenträger oder Absturz
//! bliebe sie leer, und eine unlesbare Datei galt beim nächsten Start still als „keine Notizen".

use crate::error::{AppError, Result};
use crate::lock_recover;
use serde_json::{Map, Value};
use std::collections::HashMap;
use std::fs;
use std::io::{self, ErrorKind, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, Mutex};
use tauri::{AppHandle, Manager, Runtime};

/// Eine Instanz je Datei, sonst überschriebe eine die Änderungen der anderen.
static OPEN: LazyLock<Mutex<HashMap<PathBuf, Arc<Store>>>> = LazyLock::new(Mutex::default);

pub struct Store {
    path: PathBuf,
    values: Mutex<Map<String, Value>>,
}

pub trait StoreExt {
    /// Datei im Datenordner, beim ersten Mal gelesen. Eine fehlende ist leer.
    fn store(&self, file: &str) -> Result<Arc<Store>>;
}

impl<R: Runtime> StoreExt for AppHandle<R> {
    fn store(&self, file: &str) -> Result<Arc<Store>> {
        let dir = self.path().app_data_dir();
        let path = dir
            .map_err(|e| AppError::StorageError(e.to_string()))?
            .join(file);
        let mut open = lock_recover(&OPEN);
        if let Some(store) = open.get(&path) {
            return Ok(store.clone());
        }
        let store = Arc::new(Store {
            values: Mutex::new(load(&path)?),
            path: path.clone(),
        });
        open.insert(path, store.clone());
        Ok(store)
    }
}

impl Store {
    pub fn get(&self, key: &str) -> Option<Value> {
        lock_recover(&self.values).get(key).cloned()
    }

    pub fn set(&self, key: impl Into<String>, value: impl Into<Value>) {
        lock_recover(&self.values).insert(key.into(), value.into());
    }

    pub fn delete(&self, key: &str) {
        lock_recover(&self.values).remove(key);
    }

    /// Übersteht Absturz und vollen Datenträger. Nach einem Stromausfall kann der vorige Stand da sein.
    // ponytail: ohne fsync, ein Sync speichert je Notiz einmal. Gebündelt schreiben, falls nötig.
    pub fn save(&self) -> Result<()> {
        self.write(false)
    }

    /// Kehrt erst zurück, wenn der Stand einen Stromausfall übersteht. Für Schritte, deren Reihenfolge
    /// über mehrere Dateien zählt.
    pub fn save_durable(&self) -> Result<()> {
        self.write(true)
    }

    fn write(&self, durable: bool) -> Result<()> {
        // Bis zum Ende gehalten: sonst überholte ein älterer Stand einen neueren.
        let values = lock_recover(&self.values);
        let json = serde_json::to_vec_pretty(&*values).map_err(|e| storage(&self.path, e))?;
        // Die meisten Aufrufer können nichts tun. Im Speicher bleibt der neue Stand, das nächste
        // Speichern schreibt ihn mit.
        replace_file(&self.path, &json, durable)
            .map_err(|e| storage(&self.path, e))
            .inspect_err(|e| eprintln!("[store] {e}"))
    }
}

fn storage(path: &Path, e: impl std::fmt::Display) -> AppError {
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    AppError::StorageError(format!("{name}: {e}"))
}

fn load(path: &Path) -> Result<Map<String, Value>> {
    let bytes = match fs::read(path) {
        Ok(bytes) => bytes,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(Map::new()),
        Err(e) => return Err(storage(path, e)),
    };
    match serde_json::from_slice(&bytes) {
        Ok(values) => Ok(values),
        Err(e) => {
            // Aufheben statt überschreiben, vielleicht lässt sich noch etwas retten.
            let kept = path.with_extension("broken");
            eprintln!(
                "[store] {} unlesbar ({e}), liegt jetzt in {}",
                path.display(),
                kept.display()
            );
            fs::rename(path, kept).map_err(|e| storage(path, e))?;
            Ok(Map::new())
        }
    }
}

/// Ersetzt eine Datei in einem Zug: scheitert das Schreiben, bleibt die alte. Nur für diesen Benutzer
/// lesbar. `durable` siehe [`Store::save_durable`].
pub fn replace_file(path: &Path, bytes: &[u8], durable: bool) -> io::Result<()> {
    // Ein Symlink bleibt einer.
    let path = &fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let dir = path.parent().unwrap_or(Path::new("."));
    fs::create_dir_all(dir)?;
    let tmp = path.with_extension("tmp");
    // Neu anlegen: `mode` gilt nur dann.
    let _ = fs::remove_file(&tmp);
    let mut options = fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    let mut file = options.open(&tmp)?;
    file.write_all(bytes)?;
    if durable {
        file.sync_all()?;
    }
    drop(file);
    // Unter Windows kann ein Virenscanner die alte Datei gerade offen halten. Der neue Stand liegt dann
    // schon vollständig daneben und bleibt dort, bis er sicher in der alten steht.
    if fs::rename(&tmp, path).is_err() {
        let mut file = fs::File::create(path)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        let _ = fs::remove_file(&tmp);
    }
    #[cfg(unix)]
    if durable {
        fs::File::open(dir)?.sync_all()?;
    }
    Ok(())
}

/// Datei löschen, eine fehlende ist kein Fehler.
pub fn remove_if_present(path: &Path) -> io::Result<()> {
    match fs::remove_file(path) {
        Err(e) if e.kind() != ErrorKind::NotFound => Err(e),
        _ => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_file() -> PathBuf {
        let dir = std::env::temp_dir().join(format!("simple-notes-store-{}", uuid::Uuid::new_v4()));
        dir.join("local.json")
    }

    #[test]
    fn a_failed_write_keeps_the_old_file() {
        let path = temp_file();
        replace_file(&path, b"old", false).unwrap();
        // Steht für „kein Platz": die neue Datei lässt sich nicht anlegen.
        let tmp = path.with_extension("tmp");
        fs::create_dir(&tmp).unwrap();
        assert!(replace_file(&path, b"new", false).is_err());
        assert_eq!(fs::read(&path).unwrap(), b"old");

        fs::remove_dir(&tmp).unwrap();
        replace_file(&path, b"new", true).unwrap();
        assert_eq!(fs::read(&path).unwrap(), b"new");
        assert!(!tmp.exists());
        fs::remove_dir_all(path.parent().unwrap()).unwrap();
    }

    #[test]
    fn a_broken_file_is_kept_and_a_missing_one_is_empty() {
        let path = temp_file();
        assert!(load(&path).unwrap().is_empty());
        // Wie vom Plugin geschrieben.
        replace_file(&path, b"{\n  \"notes\": {}\n}", false).unwrap();
        assert!(load(&path).unwrap().contains_key("notes"));
        fs::write(&path, b"{ \"notes\": {").unwrap();
        assert!(load(&path).unwrap().is_empty());
        let kept = fs::read(path.with_extension("broken")).unwrap();
        assert_eq!(kept, b"{ \"notes\": {");
        fs::remove_dir_all(path.parent().unwrap()).unwrap();
    }

    #[cfg(windows)]
    #[test]
    fn a_file_held_open_is_overwritten_in_place() {
        use std::os::windows::fs::OpenOptionsExt;
        const SHARE_READ: u32 = 1;
        const SHARE_WRITE: u32 = 2;
        let path = temp_file();
        let tmp = path.with_extension("tmp");
        replace_file(&path, b"old", true).unwrap();
        let hold = |share| {
            let mut options = fs::OpenOptions::new();
            options.read(true).share_mode(share).open(&path).unwrap()
        };

        // Ohne FILE_SHARE_DELETE lässt sich die Datei nicht ersetzen, nur beschreiben.
        let held = hold(SHARE_READ | SHARE_WRITE);
        replace_file(&path, b"new", true).unwrap();
        assert_eq!(fs::read(&path).unwrap(), b"new");
        assert!(!tmp.exists());
        drop(held);

        // Auch nicht beschreiben: der neue Stand bleibt daneben liegen.
        let held = hold(SHARE_READ);
        assert!(replace_file(&path, b"newer", true).is_err());
        assert_eq!(fs::read(&path).unwrap(), b"new");
        assert_eq!(fs::read(&tmp).unwrap(), b"newer");
        drop(held);
        fs::remove_dir_all(path.parent().unwrap()).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn a_symlink_stays_one() {
        let path = temp_file();
        let real = path.with_file_name("elsewhere.json");
        replace_file(&real, b"old", false).unwrap();
        std::os::unix::fs::symlink(&real, &path).unwrap();
        replace_file(&path, b"new", false).unwrap();
        assert!(path.is_symlink());
        assert_eq!(fs::read(&real).unwrap(), b"new");
        fs::remove_dir_all(path.parent().unwrap()).unwrap();
    }
}
