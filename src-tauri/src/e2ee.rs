//! E2EE-Zustand des Sync-Ziels: gespeicherter Masterkey plus Marker auf dem Server. Gegenstück zu
//! Androids `E2eeKeyStore`, `E2eeState` und `E2eeGate.state`. Das Format selbst steht in `crypto.rs`.

use crate::crypto::Marker;
use crate::error::{AppError, Result};
use crate::webdav::WebDavClient;
use serde::{Deserialize, Serialize};
use std::io::{ErrorKind, Write};
use std::path::PathBuf;
use tauri::{AppHandle, Manager, Runtime};

/// Eigene Datei statt `settings.json`: nur für diesen Benutzer lesbar (0600).
const KEY_FILE: &str = "e2ee_key.json";

/// Ein Platz pro Gerät (wie Android). `target` ist die Marker-URL, also Server und Sync-Ordner.
#[derive(Serialize, Deserialize)]
struct StoredKey {
    target: String,
    key: String,
}

fn key_path(app: &AppHandle<impl Runtime>) -> Result<PathBuf> {
    let dir = app.path().app_data_dir();
    Ok(dir.map_err(storage)?.join(KEY_FILE))
}

fn storage(e: impl std::fmt::Display) -> AppError {
    AppError::StorageError(format!("{KEY_FILE}: {e}"))
}

/// Masterkey für `target`, `None` wenn keiner oder nur der eines anderen Ziels gespeichert ist.
/// Eine unlesbare Datei ist ein Fehler: als „kein Schlüssel" gelesen liefe ein Sync ohne Marker im
/// Klartext weiter.
fn load_key(app: &AppHandle<impl Runtime>, target: &str) -> Result<Option<Vec<u8>>> {
    let text = match std::fs::read_to_string(key_path(app)?) {
        Ok(text) => text,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(storage(e)),
    };
    let stored: StoredKey = serde_json::from_str(&text).map_err(storage)?;
    if stored.target != target {
        return Ok(None);
    }
    hex::decode(stored.key).map(Some).map_err(storage)
}

// Bis zum Beitritt (Slice 6, nächster Schritt) legen nur Tests einen Schlüssel ab.
#[cfg_attr(not(test), allow(dead_code))]
pub fn save_key(app: &AppHandle<impl Runtime>, target: &str, key: &[u8]) -> Result<()> {
    let path = key_path(app)?;
    let json = serde_json::to_vec(&StoredKey {
        target: target.to_string(),
        key: hex::encode(key),
    })
    .map_err(storage)?;
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(storage)?;
    }
    // Neu anlegen und umbenennen: `mode` gilt nur beim Anlegen, und ein Abbruch lässt die alte Datei stehen.
    let tmp = path.with_extension("tmp");
    let _ = std::fs::remove_file(&tmp);
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    let mut file = options.open(&tmp).map_err(storage)?;
    file.write_all(&json).map_err(storage)?;
    file.sync_all().map_err(storage)?;
    std::fs::rename(&tmp, &path).map_err(storage)
}

/// Darf dieses Gerät das Ziel anfassen, und wie? Ein GET auf den Marker, keine Schlüsselableitung.
///
/// Kein Marker, kein Schlüssel: Klartext wie bisher. Marker mit passendem Schlüssel: Client für das
/// verschlüsselte Layout. Sonst `E2eeBlocked` oder `E2eeMarkerGone`, Prüffehler kommen unverändert.
pub async fn open_target(
    client: &WebDavClient,
    app: &AppHandle<impl Runtime>,
) -> Result<WebDavClient> {
    let key = load_key(app, &client.e2ee_marker_url())?;
    match (client.fetch_e2ee_marker().await?, key) {
        (None, None) => Ok(client.clone()),
        // Nie still zurück auf Klartext, sonst reichte dem Serverbetreiber ein DELETE.
        (None, Some(_)) => Err(AppError::E2eeMarkerGone),
        (Some(_), None) => Err(AppError::E2eeBlocked),
        (Some(marker), Some(key)) => {
            match Marker::parse(&marker).and_then(|m| m.verify(&key)) {
                Ok(()) => Ok(client.with_key(key)),
                // Neu eingerichtet auf einem anderen Gerät, oder ein kaputter Marker.
                Err(e) => {
                    eprintln!("[e2ee] stored key does not open the marker: {e}");
                    Err(AppError::E2eeBlocked)
                }
            }
        }
    }
}

/// Verbindung prüfen, fehlende Verzeichnisse anlegen, aber nur dort, wo dieses Gerät auch syncen darf.
/// Eine Sperre ist hier kein Fehler: scheiterte `connect` daran, käme der Client nie in den State und
/// die Sperre höbe sich nie selbst auf. Ein Prüffehler bricht ab, ohne etwas anzulegen.
pub async fn check_connection(
    client: &WebDavClient,
    app: &AppHandle<impl Runtime>,
    write_markdown: bool,
) -> Result<()> {
    if client.folder_exists().await? {
        return Ok(());
    }
    match open_target(client, app).await {
        Ok(target) => target.ensure_directories(write_markdown).await,
        Err(AppError::E2eeBlocked | AppError::E2eeMarkerGone) => Ok(()),
        Err(e) => Err(e),
    }
}
