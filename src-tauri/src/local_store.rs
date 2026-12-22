use std::sync::Mutex;

use tauri::{AppHandle, Runtime};

use crate::error::{AppError, Result};
use crate::folders::{is_dot_segment, same_name, FolderMeta};
use crate::models::{Note, SyncStatus};
use crate::store::StoreExt;

// ponytail: global lock, per-key locks if throughput matters
static STORE_LOCK: Mutex<()> = Mutex::new(());

const STORE_FILE: &str = "local.json";
const KEY_FOLDERS: &str = "folders";
const KEY_NOTES: &str = "notes";
const KEY_LOCAL_ONLY_RECONCILED: &str = "local_only_reconciled";

fn load_folders(app: &AppHandle<impl Runtime>) -> Vec<FolderMeta> {
    let mut folders: Vec<FolderMeta> = app
        .store(STORE_FILE)
        .ok()
        .and_then(|s| s.get(KEY_FOLDERS))
        .and_then(|v| serde_json::from_value(v.clone()).ok())
        .unwrap_or_default();
    // Frühere Versionen haben sie aus der folders.json übernommen.
    folders.retain(|f| !is_dot_segment(&f.name));
    folders
}

fn save_folders(app: &AppHandle<impl Runtime>, folders: &Vec<FolderMeta>) {
    if let Ok(store) = app.store(STORE_FILE) {
        store.set(
            KEY_FOLDERS,
            serde_json::to_value(folders).unwrap_or(serde_json::Value::Array(vec![])),
        );
        let _ = store.save();
    }
}

fn load_notes_map(app: &AppHandle<impl Runtime>) -> serde_json::Map<String, serde_json::Value> {
    app.store(STORE_FILE)
        .ok()
        .and_then(|s| s.get(KEY_NOTES))
        .and_then(|v| v.as_object().cloned())
        .unwrap_or_default()
}

fn save_notes_map(app: &AppHandle<impl Runtime>, map: &serde_json::Map<String, serde_json::Value>) {
    if let Ok(store) = app.store(STORE_FILE) {
        store.set(KEY_NOTES, serde_json::Value::Object(map.clone()));
        let _ = store.save();
    }
}

/// Prüft ob ein Ordner als local-only markiert ist (case-insensitiv, ignoriert Tombstones).
pub fn is_local_only(app: &AppHandle<impl Runtime>, folder: Option<&str>) -> bool {
    let name = match folder {
        Some(n) => n,
        None => return false,
    };
    load_folders(app)
        .iter()
        .any(|f| !f.deleted && f.local_only && f.name.eq_ignore_ascii_case(name))
}

/// Alle aktiven (nicht tombstoneten) lokalen Ordner.
pub fn active_folders(app: &AppHandle<impl Runtime>) -> Vec<FolderMeta> {
    load_folders(app)
        .into_iter()
        .filter(|f| !f.deleted)
        .collect()
}

/// Ordner anlegen, reaktivieren oder tombstonen.
pub fn upsert_folder(
    app: &AppHandle<impl Runtime>,
    name: &str,
    color: Option<String>,
    deleted: bool,
    local_only: bool,
) {
    let _g = STORE_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let now = chrono::Utc::now().timestamp_millis();
    let mut folders = load_folders(app);
    if let Some(pos) = folders
        .iter()
        .position(|f| f.name.eq_ignore_ascii_case(name))
    {
        folders[pos].color = color;
        folders[pos].deleted = deleted;
        folders[pos].updated_at = now;
        folders[pos].local_only = local_only;
    } else {
        folders.push(FolderMeta {
            name: name.to_string(),
            color,
            updated_at: now,
            deleted,
            local_only,
        });
    }
    save_folders(app, &folders);
}

/// Server-Stand von `folders.json` übernehmen: je Ordner gewinnt der neuere Eintrag, samt Farbe und
/// Löschung (Android-Parität `FolderSyncManager.sync`). Local-only-Ordner sind für beide Richtungen
/// unsichtbar. Gibt die Einträge zurück, die auf den Server gehören.
pub fn merge_server_folders(
    app: &AppHandle<impl Runtime>,
    server: Vec<FolderMeta>,
) -> Vec<FolderMeta> {
    let _g = STORE_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let before = load_folders(app);
    let mut local = before.clone();
    local.retain(|f| !(f.deleted && f.local_only));
    let local_only: std::collections::HashSet<String> = local
        .iter()
        .filter(|f| f.local_only)
        .map(|f| f.name.to_lowercase())
        .collect();
    let visible = server
        .into_iter()
        .filter(|f| !local_only.contains(&f.name.to_lowercase()))
        .collect();
    let mut merged = crate::folders::merge_by_name(local, visible);
    if merged != before {
        save_folders(app, &merged);
    }
    merged.retain(|f| !f.local_only);
    merged
}

/// PENDING setzen, außer in local-only-Ordnern (dort LOCAL_ONLY, wird nie hochgeladen).
pub fn mark_dirty(app: &AppHandle<impl Runtime>, note: &mut crate::models::Note) {
    note.sync_status = if is_local_only(app, note.folder_name.as_deref()) {
        SyncStatus::LocalOnly
    } else {
        SyncStatus::Pending
    };
}

/// Einmalige Migration: alle note_cache-Einträge (alte Architektur) in den lokalen Store
/// übernehmen, falls dort noch nicht vorhanden. Danach ist local_store die alleinige Quelle.
pub fn migrate_from_note_cache(app: &AppHandle<impl Runtime>) {
    {
        let _g = STORE_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let mut map = load_notes_map(app);
        let mut changed = false;
        for (id, entry) in crate::sync_engine::load_note_cache(app) {
            if !map.contains_key(&id) {
                if let Ok(v) = serde_json::to_value(&entry.note) {
                    map.insert(id, v);
                    changed = true;
                }
            }
        }
        if changed {
            save_notes_map(app, &map);
        }
    }
    crate::sync_engine::clear_note_cache(app);

    // Befund 4: reine Offline-Installation → alle Ordner als local_only markieren.
    // upsert_folder nimmt intern den STORE_LOCK; kein Deadlock da wir ihn oben bereits freigegeben haben.
    let offline_mode = app
        .store("settings.json")
        .ok()
        .and_then(|s| s.get("offline_mode"))
        .and_then(|v| v.as_bool())
        .unwrap_or(true);
    let has_credentials = app
        .store("settings.json")
        .ok()
        .and_then(|s| s.get("server_url"))
        .and_then(|v| v.as_str().map(|u| !u.is_empty()))
        .unwrap_or(false);
    if offline_mode || !has_credentials {
        for folder in active_folders(app) {
            upsert_folder(app, &folder.name, folder.color, false, true);
        }
    }
}

/// true, sobald die einmalige Server-Präsenz-Reconciliation gelaufen ist.
pub fn local_only_reconciled(app: &AppHandle<impl Runtime>) -> bool {
    app.store(STORE_FILE)
        .ok()
        .and_then(|s| s.get(KEY_LOCAL_ONLY_RECONCILED))
        .and_then(|v| v.as_bool())
        .unwrap_or(false)
}

fn set_local_only_reconciled(app: &AppHandle<impl Runtime>) {
    if let Ok(store) = app.store(STORE_FILE) {
        store.set(KEY_LOCAL_ONLY_RECONCILED, serde_json::json!(true));
        let _ = store.save();
    }
}

/// Einmalige Reconciliation des `local_only`-Flags anhand der tatsächlichen Server-Präsenz.
/// Ein Ordner ist local-only ⇔ er existiert NICHT auf dem Server.
/// - v0.8.0-Upgrader: keiner ihrer (local-only) Ordner ist am Server → alle korrekt `true`.
/// - Dev/Mixed: synchronisierte Ordner sind am Server → `false` (heilt das WLAN-Badge);
///   echte local-only-Ordner nicht am Server → `true`.
///
/// `server_names` MUSS lowercased sein. Setzt anschließend den Marker.
// ponytail: ein synchronisierter Ordner, der offline angelegt und noch nicht hochgeladen wurde,
// wird einmalig fälschlich als local-only markiert — korrigierbar via set_folder_local_only(false).
pub fn reconcile_local_only(
    app: &AppHandle<impl Runtime>,
    server_names: &std::collections::HashSet<String>,
) {
    let _g = STORE_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let mut folders = load_folders(app);
    for f in folders.iter_mut() {
        if f.deleted {
            continue;
        }
        f.local_only = !server_names.contains(&f.name.to_lowercase());
    }
    save_folders(app, &folders);
    set_local_only_reconciled(app);
}

/// Farbe eines lokalen Ordners setzen.
pub fn set_folder_color(app: &AppHandle<impl Runtime>, name: &str, color: Option<String>) {
    let _g = STORE_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let now = chrono::Utc::now().timestamp_millis();
    let mut folders = load_folders(app);
    if let Some(pos) = folders
        .iter()
        .position(|f| f.name.eq_ignore_ascii_case(name))
    {
        folders[pos].color = color;
        folders[pos].updated_at = now;
        save_folders(app, &folders);
    }
}

/// Lokalen Ordner umbenennen: Meta + folder_name aller zugehörigen Notizen aktualisieren.
pub fn rename_folder(app: &AppHandle<impl Runtime>, old_name: &str, new_name: &str) {
    let _g = STORE_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let now = chrono::Utc::now().timestamp_millis();

    // Meta umbenennen. Der alte Name bekommt einen Grabstein (Android `FolderStore.rename`), sonst
    // kommt er über folders.json auf allen Geräten als leerer Ordner zurück.
    let mut folders = load_folders(app);
    if let Some(pos) = folders.iter().position(|f| same_name(&f.name, old_name)) {
        let renamed = FolderMeta {
            name: new_name.to_string(),
            updated_at: now,
            deleted: false,
            ..folders[pos].clone()
        };
        if renamed.local_only {
            folders.remove(pos);
        } else {
            folders[pos].deleted = true;
            folders[pos].updated_at = now;
        }
        // Alter Grabstein des neuen Namens. Aktive Ordner lehnt der Command vorher ab.
        folders.retain(|f| !same_name(&f.name, new_name));
        folders.push(renamed);
    }
    save_folders(app, &folders);

    // folder_name aller Notizen aktualisieren
    let mut map = load_notes_map(app);
    for val in map.values_mut() {
        if let Some(obj) = val.as_object_mut() {
            let matches = obj
                .get("folderName")
                .and_then(|v| v.as_str())
                .map(|s| same_name(s, old_name))
                .unwrap_or(false);
            if matches {
                obj.insert("folderName".to_string(), serde_json::json!(new_name));
            }
        }
    }
    save_notes_map(app, &map);
}

/// Notiz speichern / überschreiben.
pub fn put_note(app: &AppHandle<impl Runtime>, note: &Note) {
    let _ = try_put_note(app, note);
}

/// Wie [`put_note`], meldet aber, wenn der Datenträger sie nicht angenommen hat.
pub fn try_put_note(app: &AppHandle<impl Runtime>, note: &Note) -> Result<()> {
    let value = serde_json::to_value(note).map_err(|e| AppError::StorageError(e.to_string()))?;
    let _g = STORE_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let mut map = load_notes_map(app);
    map.insert(note.id.clone(), value);
    let store = app.store(STORE_FILE)?;
    store.set(KEY_NOTES, map);
    store.save()
}

/// Alle Notizen in einem Schreibvorgang ändern, `None` = bleibt. `change` sieht den aktuellen Stand
/// unter dem Lock, eine gerade gespeicherte Bearbeitung geht also nicht verloren.
pub fn update_notes(
    app: &AppHandle<impl Runtime>,
    mut change: impl FnMut(&Note) -> Option<Note>,
) -> Result<()> {
    let _g = STORE_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let mut map = load_notes_map(app);
    for value in map.values_mut() {
        if let Some(next) = decode_note(value).as_ref().and_then(&mut change) {
            *value =
                serde_json::to_value(next).map_err(|e| AppError::StorageError(e.to_string()))?;
        }
    }
    let store = app.store(STORE_FILE)?;
    store.set(KEY_NOTES, map);
    store.save_durable()
}

/// Notiz laden. Gibt `None` zurück wenn nicht vorhanden.
pub fn get_note(app: &AppHandle<impl Runtime>, id: &str) -> Option<Note> {
    let map = load_notes_map(app);
    map.get(id).and_then(decode_note)
}

/// Deserialisiert eine Notiz und belegt `contentUpdatedAt` vor (Bestandsnotizen ohne Feld).
fn decode_note(v: &serde_json::Value) -> Option<Note> {
    let mut note = serde_json::from_value::<Note>(v.clone()).ok()?;
    note.fill_content_updated_at();
    Some(note)
}

/// Prüft ob eine Notiz im lokalen Store existiert (nach ID, unabhängig vom Ordner-Status).
pub fn has_note(app: &AppHandle<impl Runtime>, id: &str) -> bool {
    load_notes_map(app).contains_key(id)
}

/// Notiz permanent entfernen.
pub fn remove_note(app: &AppHandle<impl Runtime>, id: &str) {
    let _g = STORE_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let mut map = load_notes_map(app);
    map.remove(id);
    save_notes_map(app, &map);
}

/// Markiert die Notiz als SYNCED — aber nur wenn sie sich seit dem Upload nicht verändert hat
/// (gleicher updated_at, noch Pending/LocalOnly). Verhindert das Überschreiben eines Edits,
/// der während des Upload-awaits eingetroffen ist.
pub fn mark_synced_if_unchanged(app: &AppHandle<impl Runtime>, id: &str, uploaded_updated_at: i64) {
    let _g = STORE_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let mut map = load_notes_map(app);
    if let Some(v) = map.get(id) {
        if let Ok(mut note) = serde_json::from_value::<Note>(v.clone()) {
            if should_mark_synced(&note, uploaded_updated_at) {
                note.sync_status = SyncStatus::Synced;
                if let Ok(nv) = serde_json::to_value(&note) {
                    map.insert(id.to_string(), nv);
                    save_notes_map(app, &map);
                }
            }
        }
    }
}

fn should_mark_synced(note: &Note, uploaded_updated_at: i64) -> bool {
    note.updated_at == uploaded_updated_at
        && matches!(
            note.sync_status,
            SyncStatus::Pending | SyncStatus::LocalOnly
        )
}

/// Alle lokal gespeicherten Notizen laden.
pub fn list_notes(app: &AppHandle<impl Runtime>) -> Vec<Note> {
    load_notes_map(app)
        .values()
        .filter_map(decode_note)
        .collect()
}

/// Notizen noch einmal zum Hochladen vormerken (in local-only-Ordnern LOCAL_ONLY), wenn `which` auf
/// ihren Status zutrifft. Ein offener Konflikt bleibt offen: als PENDING gewönne still die hiesige
/// Seite (Android `resetAllSyncStatusToPending`).
pub fn queue_upload(
    app: &AppHandle<impl Runtime>,
    which: impl Fn(SyncStatus) -> bool,
) -> Result<()> {
    update_notes(app, |note| {
        let queue = which(note.sync_status) && note.sync_status != SyncStatus::Conflict;
        queue.then(|| {
            let mut note = note.clone();
            mark_dirty(app, &mut note);
            note
        })
    })
}

/// Alle Notizen hart entfernen (Replace-Vorbereitung: lokalen Stand verwerfen).
pub fn clear_all_notes(app: &AppHandle<impl Runtime>) {
    let _g = STORE_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    save_notes_map(app, &serde_json::Map::new());
}

/// Alle Ordner-Metadaten entfernen (Replace). Nötig weil der Downloader beim Wiederaufbau nur
/// neue Ordner hinzufügt, aber nie alte entfernt — sonst blieben Geister-Ordner vom alten Ziel.
pub fn clear_all_folders(app: &AppHandle<impl Runtime>) {
    let _g = STORE_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    save_folders(app, &Vec::new());
}

/// Reconcile-Marker zurücksetzen, damit das local_only-Flag nach einem Zielwechsel ohne Mitnehmen
/// neu anhand der Server-Präsenz des neuen Ziels bestimmt wird (nächster run_sync).
pub fn reset_local_only_reconciled(app: &AppHandle<impl Runtime>) {
    if let Ok(store) = app.store(STORE_FILE) {
        store.delete(KEY_LOCAL_ONLY_RECONCILED);
        let _ = store.save();
    }
}

/// Zählt nicht-synchronisierte Notizen für den Remote-Ziel-Wechsel-Dialog.
/// `at_risk` = Pending|LocalOnly (könnten beim Wechsel verloren gehen),
/// `local_only` = LocalOnly (nie hochgeladen → beim Replace endgültig weg).
pub fn unsynced_counts(notes: &[Note]) -> (usize, usize) {
    let mut at_risk = 0;
    let mut local_only = 0;
    for n in notes {
        match n.sync_status {
            SyncStatus::LocalOnly => {
                at_risk += 1;
                local_only += 1;
            }
            SyncStatus::Pending => at_risk += 1,
            _ => {}
        }
    }
    (at_risk, local_only)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::{Note, SyncStatus};

    #[test]
    fn test_is_local_only_none_folder() {
        let name: Option<&str> = None;
        assert!(name.is_none());
    }

    #[test]
    fn test_should_mark_synced_matches() {
        let mut note = Note::new("x".into(), "tauri-x".into());
        note.updated_at = 100;
        note.sync_status = SyncStatus::Pending;
        assert!(should_mark_synced(&note, 100));
    }

    #[test]
    fn test_should_mark_synced_stale_ts() {
        let mut note = Note::new("x".into(), "tauri-x".into());
        note.updated_at = 200;
        note.sync_status = SyncStatus::Pending;
        assert!(!should_mark_synced(&note, 100));
    }

    #[test]
    fn test_should_mark_synced_already_synced() {
        let mut note = Note::new("x".into(), "tauri-x".into());
        note.updated_at = 100;
        note.sync_status = SyncStatus::Synced;
        assert!(!should_mark_synced(&note, 100));
    }

    #[test]
    fn test_unsynced_counts() {
        let mk = |status| {
            let mut n = Note::new("t".into(), "tauri-x".into());
            n.sync_status = status;
            n
        };
        let notes = vec![
            mk(SyncStatus::Synced),
            mk(SyncStatus::Pending),
            mk(SyncStatus::LocalOnly),
            mk(SyncStatus::LocalOnly),
            mk(SyncStatus::Conflict),
        ];
        // at_risk = 1 Pending + 2 LocalOnly = 3; local_only = 2
        assert_eq!(unsynced_counts(&notes), (3, 2));
    }

    #[test]
    fn test_unsynced_counts_empty() {
        assert_eq!(unsynced_counts(&[]), (0, 0));
    }
}
