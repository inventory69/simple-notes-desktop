//! Auftrag „Verschlüsselung einschalten" (Android: `E2eeMigration`). Solange seine Datei da ist, läuft
//! kein normaler Sync, und Server, Ordner und Nutzer bleiben, wie sie sind.
//!
//! Der Masterkey steht bis zum Abschluss nur hier. Aus `e2ee_key.json` gäbe er in `open_target` den
//! Sync gegen den halb gefüllten Ordner frei, und der hielte fehlende Notizen für gelöscht.

use crate::crypto::KEY_BYTES;
use crate::error::{AppError, Result};
use crate::store::replace_file;
use crate::webdav::NoteFile;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::io::ErrorKind;
use std::path::PathBuf;
use tauri::{AppHandle, Manager, Runtime};

const JOB_FILE: &str = "e2ee_migration.json";

/// Namen wie Android (`MigrationPhase`). `SWITCHING` fehlt: Lokal stellt hier erst der Abschluss um.
#[derive(Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum Phase {
    Prepared,
    Claimed,
    Source,
    Copy,
    Verify,
    Publish,
}

/// Ohne `Debug`, der Schlüssel gehört in keine Ausgabe. Passphrase und Recovery-Code stehen nie hier.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub struct Migration {
    /// Marker-URL, also Server und Sync-Ordner, wie in `e2ee_key.json`.
    pub target: String,
    pub username: String,
    pub phase: Phase,
    /// Text der eigenen `e2ee.json`. Liegt dort ein anderer, gehört der Ordner einem anderen Gerät.
    pub marker: String,
    pub key: [u8; KEY_BYTES],
    /// Lesbare Notizdateien in `{sync_folder}/`, aus denen kopiert wird.
    pub sources: Vec<NoteFile>,
    /// Je Notiz der `text_hash` des Textes, der aus dem lokalen Stand kopiert wurde. Beim Abschluss der
    /// gemeinsame Stand, sonst wäre eine Änderung danach ein Konflikt mit sich selbst.
    pub copied: HashMap<String, String>,
    /// `deletions.json` für den neuen Ordner, einmal festgelegt und gleich über alle Wiederholungen.
    pub deletions: Option<String>,
}

fn job_path(app: &AppHandle<impl Runtime>) -> Result<PathBuf> {
    let dir = app.path().app_data_dir();
    Ok(dir.map_err(storage)?.join(JOB_FILE))
}

fn storage(e: impl std::fmt::Display) -> AppError {
    AppError::StorageError(format!("{JOB_FILE}: {e}"))
}

/// Der offene Auftrag. Eine unlesbare Datei ist ein Fehler, nie „kein Auftrag".
pub fn load(app: &AppHandle<impl Runtime>) -> Result<Option<Migration>> {
    match std::fs::read(job_path(app)?) {
        Ok(bytes) => serde_json::from_slice(&bytes).map(Some).map_err(storage),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
        Err(e) => Err(storage(e)),
    }
}

#[cfg_attr(not(test), expect(dead_code))] // Slice 7, Schritt 4
pub fn save(app: &AppHandle<impl Runtime>, job: &Migration) -> Result<()> {
    let json = serde_json::to_vec(job).map_err(storage)?;
    replace_file(&job_path(app)?, &json, true).map_err(storage)
}

/// Fehler, solange ein Auftrag offen oder seine Datei unlesbar ist.
pub fn ensure_none(app: &AppHandle<impl Runtime>) -> Result<()> {
    match load(app) {
        Ok(None) => return Ok(()),
        Ok(Some(_)) => {}
        Err(e) => eprintln!("[e2ee] {e}"),
    }
    Err(AppError::E2eeMigrating)
}
