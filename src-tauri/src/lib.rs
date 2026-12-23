mod activity_log;
mod assets;
mod calendar;
mod crypto;
mod e2ee;
mod e2ee_migration;
mod error;
mod folders;
mod images;
mod local_store;
mod markdown;
mod models;
mod scheduler;
mod storage;
mod store;
mod sync_engine;
mod sync_queue;
// Nicht unter Windows: Test-Binaries mit Tauri-App brauchen dort ein eigenes Manifest. Die Logik ist
// plattformneutral, der Linux-Lauf genügt.
#[cfg(all(test, not(target_os = "windows")))]
mod sync_tests;
mod webdav;

use error::{AppError, Result};
use folders::{same_name, validate_folder_name, Folder};
use models::{Note, NoteMetadata, SyncStatus};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use storage::{Credentials, Settings};
use store::StoreExt;
use tauri::{
    menu::{MenuBuilder, MenuItemBuilder},
    tray::TrayIconBuilder,
    AppHandle, Emitter, Manager, Runtime, State,
};
use tauri_plugin_autostart::{MacosLauncher, ManagerExt};
use uuid::Uuid;
use webdav::{etags_match, NoteFile, WebDavClient};

pub(crate) const TRASH_RETENTION_MS: i64 = 30 * 24 * 60 * 60 * 1000;

/// Global WebDAV Client State
pub(crate) struct WebDavState(Mutex<Option<WebDavClient>>);

/// Global Device ID
pub(crate) struct DeviceIdState(pub(crate) Mutex<Option<String>>);

/// Verhindert parallele Sync-Läufe (try_lock → Ok bei freiem Slot, Err wenn belegt).
pub(crate) struct SyncLockState(tokio::sync::Mutex<()>);

/// Recovers from a poisoned mutex by extracting the inner value.
pub(crate) fn lock_recover<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Liest die `markdown_export`-Einstellung direkt aus dem Store (kein State-Cache), damit ein
/// Toggle beim nächsten Sync greift ohne Reconnect (Android-Parität, default false).
pub(crate) fn markdown_export_enabled(app: &AppHandle<impl Runtime>) -> bool {
    app.store("settings.json")
        .ok()
        .and_then(|s| s.get("markdown_export"))
        .and_then(|v| v.as_bool())
        .unwrap_or(false)
}

/// Generiert oder lädt Device ID
pub(crate) fn get_or_create_device_id(
    app: &AppHandle<impl Runtime>,
    state: &State<DeviceIdState>,
) -> Result<String> {
    let mut device_id_lock = lock_recover(&state.0);

    if let Some(id) = &*device_id_lock {
        return Ok(id.clone());
    }

    let store = app.store("settings.json")?;

    if let Some(stored_id) = store.get("device_id") {
        if let Some(id_str) = stored_id.as_str() {
            *device_id_lock = Some(id_str.to_string());
            return Ok(id_str.to_string());
        }
    }

    let uuid = Uuid::new_v4().simple().to_string();
    let new_id = format!("tauri-{}", &uuid[..16]);

    store.set("device_id", serde_json::json!(new_id.clone()));
    store.save()?;

    *device_id_lock = Some(new_id.clone());
    Ok(new_id)
}

// ============ TAURI COMMANDS ============

#[tauri::command]
async fn connect<R: Runtime>(
    url: String,
    username: String,
    password: String,
    sync_folder: Option<String>,
    app: AppHandle<R>,
    device_id_state: State<'_, DeviceIdState>,
    state: State<'_, WebDavState>,
) -> Result<bool> {
    let folder = sync_folder.unwrap_or_else(|| "notes".to_string());
    keep_target_while_migrating(&app, &url, &username, &folder)?;
    let client = WebDavClient::new(&url, &username, &password, &folder)?;
    e2ee::check_connection(&client, &app, markdown_export_enabled(&app)).await?;

    // Hat der Nutzer inzwischen ein anderes Ziel oder Konto gewählt, darf ein später Versuch es nicht ersetzen.
    let saved_login = (
        saved_string(&app, "username")?,
        saved_string(&app, "password")?,
    );
    if !is_saved_target(&app, &client)? || saved_login != (Some(username), Some(password)) {
        return Ok(false);
    }

    let _ = get_or_create_device_id(&app, &device_id_state)?;
    *lock_recover(&state.0) = Some(client);
    // Sofort synchronisieren (nicht erst nach Debounce), damit die Liste gleich aktuell ist.
    tauri::async_runtime::spawn(async move {
        scheduler::run_once(&app).await;
    });
    Ok(true)
}

/// Notiz endgültig löschen: hier sofort, auf dem Server mit dem nächsten Sync. War sie nie dort, stünde
/// sonst eine Notiz in der geteilten Löschliste, die niemand kennt.
fn purge(app: &AppHandle<impl Runtime>, note: &Note, why: Option<&str>) {
    // Der Auftrag erst danach, aber sofort: Solange die Notiz noch lebt, hält ein laufender Sync ihn für
    // überholt, und kommt er spät, ist der gemeinsame Stand schon vergessen, gegen den er prüft.
    local_store::remove_note(app, &note.id);
    if matches!(
        note.sync_status,
        SyncStatus::Synced | SyncStatus::Pending | SyncStatus::Conflict
    ) {
        sync_queue::enqueue_deletions(app, &[(note.id.clone(), note.folder_name.clone())]);
    }
    scheduler::trigger_sync(app);
    activity_log::log(
        app,
        activity_log::Op::Purge,
        activity_log::Src::Local,
        Some(&note.id),
        Some(&note.title),
        note.folder_name.as_deref(),
        why,
        None,
    );
}

#[tauri::command]
async fn list_notes<R: Runtime>(app: AppHandle<R>) -> Result<Vec<NoteMetadata>> {
    let now = chrono::Utc::now().timestamp_millis();
    let mut notes = Vec::new();
    for mut note in local_store::list_notes(&app) {
        if let Some(trashed_at) = note.trashed_at {
            // Abgelaufene getrashte Notizen aufräumen (DeletedOnServer bleiben sichtbar im Trash)
            if note.sync_status != SyncStatus::DeletedOnServer
                && now - trashed_at > TRASH_RETENTION_MS
            {
                purge(&app, &note, Some("auto_purge_expired"));
            }
            continue; // getrashte Notizen erscheinen nicht in der Hauptliste
        }
        if note.archived_at.is_some() {
            continue; // archivierte Notizen erscheinen nicht in der Hauptliste
        }
        note.fix_note_type();
        notes.push(NoteMetadata::from(&note));
    }
    notes.sort_by(|a, b| {
        let a_pin = a.is_pinned.unwrap_or(false);
        let b_pin = b.is_pinned.unwrap_or(false);
        b_pin
            .cmp(&a_pin)
            .then_with(|| b.edited_at().cmp(&a.edited_at()))
    });
    Ok(notes)
}

#[tauri::command]
async fn get_note(id: String, app: AppHandle) -> Result<Note> {
    let mut note =
        local_store::get_note(&app, &id).ok_or_else(|| AppError::NoteNotFound(id.clone()))?;
    note.fix_note_type();
    Ok(note)
}

#[tauri::command]
async fn save_note<R: Runtime>(mut note: Note, app: AppHandle<R>) -> Result<Note> {
    // ponytail: get + put ohne gemeinsamen Lock — ein Download genau dazwischen entgeht der
    // Prüfung. Fenster ohne await, also winzig; ein update-Closure im local_store schlösse es.
    let stored = local_store::get_note(&app, &note.id);
    let outdated = stored
        .as_ref()
        .is_some_and(|s| editor_base_outdated(&note, s));
    // Ordner, Anheften, Archiv und Papierkorb ändern nur die Listen-Commands. Die offene Notiz im
    // Editor kennt davon nichts, ihr alter Stand machte ein Verschieben oder Löschen rückgängig.
    if let Some(s) = &stored {
        note.folder_name = s.folder_name.clone();
        note.is_pinned = s.is_pinned;
        note.archived_at = s.archived_at;
        note.trashed_at = s.trashed_at;
    }
    note.updated_at = chrono::Utc::now().timestamp_millis();
    note.content_updated_at = Some(content_time(&note, stored.as_ref()));
    local_store::mark_dirty(&app, &mut note);
    // Ein bestehender Konflikt bleibt bis zur Auflösung stehen, sonst machte ihn der nächste
    // Autosave zu PENDING (Android-Parität).
    if outdated || stored.is_some_and(|s| s.sync_status == SyncStatus::Conflict) {
        note.sync_status = SyncStatus::Conflict;
    }
    // Voller Datenträger: der Editor zeigt „Save error" und versucht es wieder, statt „Saved".
    local_store::try_put_note(&app, &note)?;
    if outdated {
        eprintln!(
            "[save_note] {} während der Bearbeitung vom Sync aktualisiert → CONFLICT",
            note.id
        );
        activity_log::log(
            &app,
            activity_log::Op::Conflict,
            activity_log::Src::Local,
            Some(&note.id),
            Some(&note.title),
            note.folder_name.as_deref(),
            Some("editor_outdated_base"),
            None,
        );
    }
    scheduler::trigger_sync(&app);
    Ok(note)
}

/// Hat der Sync eine fremde Fassung heruntergeladen, während die Notiz im Editor offen war?
/// (Android-Parität `editor_outdated_base`). Das Frontend schickt die Inhaltszeit der zuletzt
/// geladenen bzw. gespeicherten Fassung mit — die Basis des Editors. Steht lokal inzwischen eine
/// SYNCED-Fassung mit anderer Inhaltszeit und anderem Inhalt, hat der Download die ETag-Basis schon
/// aufgefrischt: ohne diese Prüfung überschriebe der Upload die fremde Änderung ohne Rückfrage.
/// Fehlt die Basis, gibt es kein Urteil (Zweifelsfall blockiert nicht).
fn editor_base_outdated(note: &Note, stored: &Note) -> bool {
    stored.sync_status == SyncStatus::Synced
        && note
            .content_updated_at
            .is_some_and(|base| base != stored.edited_at())
        && note.content_differs(stored)
}

/// Inhaltszeit für `save_note`: neu bei neuer Notiz oder geändertem Inhalt, sonst die der
/// **gespeicherten** Notiz, nicht die des Frontend-Objekts. So bleibt eine reine Farbänderung
/// aus dem Editor ohne Effekt.
fn content_time(note: &Note, stored: Option<&Note>) -> i64 {
    match stored {
        Some(prev) if !note.content_differs(prev) => prev.edited_at(),
        _ => note.updated_at,
    }
}

/// Erzeugt ein .ics-Event aus Titel/Beschreibung und öffnet es mit der Standard-App
/// des Betriebssystems (Android-Parität: reines Intent-Hand-off, keine Kalender-Berechtigungen).
#[tauri::command]
async fn export_to_calendar(title: String, description: String) -> Result<()> {
    let ics = calendar::generate_ics(&title, &description);
    let path = std::env::temp_dir().join(format!("{}.ics", Uuid::new_v4()));
    std::fs::write(&path, ics).map_err(|e| AppError::Io(e.to_string()))?;
    tauri_plugin_opener::open_path(path.to_string_lossy().to_string(), None::<&str>)
        .map_err(|e| AppError::Io(e.to_string()))
}

/// Verarbeitet ein per Datei-Picker gewähltes Bild (Kompression gemäß `mode`) und legt es
/// content-adressiert im lokalen Asset-Store ab. Gibt den Dateinamen zurück — die JS-Seite
/// baut daraus die Content-Referenz `.assets/<name>`.
#[tauri::command]
async fn attach_image(path: String, mode: String, app: AppHandle) -> Result<String> {
    let bytes = tokio::fs::read(&path)
        .await
        .map_err(|e| AppError::Io(e.to_string()))?;
    let src_ext = std::path::Path::new(&path)
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("bin");
    let (out, ext) = images::process(&bytes, src_ext, images::CompressionMode::parse(&mode))?;
    let name = images::content_name(&out, &ext);
    if !assets::is_cached(&app, &name) {
        assets::save_asset(&app, &name, &out)?;
    }
    Ok(name)
}

/// Liest EXIF-Metadaten + Dimensionen eines lokal gecachten Assets für den Info-Dialog.
/// `None` wenn die Datei fehlt oder nicht dekodierbar ist — der Dialog blendet den „i"-Button
/// dann gar nicht erst ein (siehe Original-Mode-Gate im Frontend, `ImageActionsMenu.js`).
#[tauri::command]
async fn get_image_metadata(name: String, app: AppHandle) -> Result<Option<images::ImageMetadata>> {
    let path = assets::asset_path(&app, &name)?;
    Ok(images::read_metadata(&path))
}

/// Liefert ein lokal gecachtes Asset als `data:`-URL für Share/Copy-Text. `None` wenn die
/// Datei (noch) nicht gesynct ist — der Aufrufer degradiert dann zu einem Text-Platzhalter.
#[tauri::command]
async fn get_asset_data_url(name: String, app: AppHandle) -> Result<Option<String>> {
    let path = assets::asset_path(&app, &name)?;
    match tokio::fs::read(&path).await {
        Ok(bytes) => Ok(Some(assets::data_url(&name, &bytes))),
        Err(_) => Ok(None),
    }
}

/// Kopiert ein Asset als Bild in die System-Zwischenablage (Bild-Menü „Kopieren").
#[tauri::command]
async fn copy_image_to_clipboard(name: String, app: AppHandle) -> Result<()> {
    use tauri_plugin_clipboard_manager::ClipboardExt;

    let path = assets::asset_path(&app, &name)?;
    let rgba = image::open(&path)
        .map_err(|e| AppError::Image(e.to_string()))?
        .to_rgba8();
    let (width, height) = rgba.dimensions();
    let img = tauri::image::Image::new(&rgba, width, height);
    app.clipboard()
        .write_image(&img)
        .map_err(|e| AppError::Image(e.to_string()))
}

#[tauri::command]
async fn disconnect(state: State<'_, WebDavState>) -> Result<()> {
    let mut lock = lock_recover(&state.0);
    *lock = None;
    Ok(())
}

#[tauri::command]
async fn is_connected(state: State<'_, WebDavState>) -> Result<bool> {
    Ok(lock_recover(&state.0).is_some())
}

/// Reiner Verbindungstest — KEINE Seiteneffekte.
#[tauri::command]
async fn test_connection(
    url: String,
    username: String,
    password: String,
    sync_folder: Option<String>,
) -> Result<bool> {
    let folder = sync_folder.unwrap_or_else(|| "notes".to_string());
    let client = WebDavClient::new(&url, &username, &password, &folder)?;
    // Ein fehlender Sync-Ordner ist in Ordnung, den legt erst `connect` an.
    client.folder_exists().await?;
    Ok(true)
}

#[tauri::command]
async fn create_note(
    title: String,
    note_type: String,
    app: AppHandle,
    device_id_state: State<'_, DeviceIdState>,
) -> Result<Note> {
    let device_id = get_or_create_device_id(&app, &device_id_state)?;

    let note = match note_type.as_str() {
        "CHECKLIST" => Note::new_checklist(title, device_id),
        _ => Note::new(title, device_id),
    };

    Ok(note)
}

#[tauri::command]
async fn delete_note<R: Runtime>(id: String, app: AppHandle<R>) -> Result<()> {
    let now = chrono::Utc::now().timestamp_millis();
    if let Some(mut note) = local_store::get_note(&app, &id) {
        note.trashed_at = Some(now);
        note.updated_at = now;
        local_store::mark_dirty(&app, &mut note);
        local_store::put_note(&app, &note);
        scheduler::trigger_sync(&app);
        activity_log::log(
            &app,
            activity_log::Op::Trash,
            activity_log::Src::Local,
            Some(&note.id),
            Some(&note.title),
            note.folder_name.as_deref(),
            None,
            None,
        );
    }
    Ok(())
}

#[tauri::command]
async fn restore_note<R: Runtime>(id: String, app: AppHandle<R>) -> Result<()> {
    let now = chrono::Utc::now().timestamp_millis();
    if let Some(mut note) = local_store::get_note(&app, &id) {
        // Ordner zwischenzeitlich gelöscht? → in den Root wiederherstellen statt in einen toten Ordner.
        if let Some(fname) = note.folder_name.clone() {
            let exists = local_store::active_folders(&app)
                .iter()
                .any(|f| f.name.eq_ignore_ascii_case(&fname));
            if !exists {
                note.folder_name = None;
            }
        }
        note.trashed_at = None;
        note.updated_at = now;
        local_store::mark_dirty(&app, &mut note);
        local_store::put_note(&app, &note);
        scheduler::trigger_sync(&app);
        activity_log::log(
            &app,
            activity_log::Op::Restore,
            activity_log::Src::Local,
            Some(&note.id),
            Some(&note.title),
            note.folder_name.as_deref(),
            None,
            None,
        );
    }
    Ok(())
}

#[tauri::command]
async fn delete_note_permanent<R: Runtime>(id: String, app: AppHandle<R>) -> Result<()> {
    match local_store::get_note(&app, &id) {
        Some(note) => purge(&app, &note, None),
        // Da, aber unlesbar.
        None => local_store::remove_note(&app, &id),
    }
    Ok(())
}

#[tauri::command]
async fn list_trash(app: AppHandle) -> Result<Vec<NoteMetadata>> {
    let now = chrono::Utc::now().timestamp_millis();
    let mut trashed: Vec<NoteMetadata> = Vec::new();
    for note in local_store::list_notes(&app) {
        if let Some(trashed_at) = note.trashed_at {
            if now - trashed_at > TRASH_RETENTION_MS {
                purge(&app, &note, Some("auto_purge_expired"));
            } else {
                trashed.push(NoteMetadata::from(&note));
            }
        }
    }
    trashed.sort_by_key(|n| std::cmp::Reverse(n.trashed_at));
    Ok(trashed)
}

#[tauri::command]
async fn empty_trash<R: Runtime>(app: AppHandle<R>) -> Result<()> {
    let notes = local_store::list_notes(&app).into_iter();
    for note in notes.filter(|n| n.trashed_at.is_some()) {
        purge(&app, &note, None);
    }
    Ok(())
}

#[tauri::command]
async fn get_credentials(app: AppHandle) -> Result<Option<Credentials>> {
    let store = app.store("settings.json")?;

    let url = store
        .get("server_url")
        .and_then(|v| v.as_str().map(String::from));
    let username = store
        .get("username")
        .and_then(|v| v.as_str().map(String::from));
    let password = store
        .get("password")
        .and_then(|v| v.as_str().map(String::from));

    match (url, username, password) {
        (Some(url), Some(username), Some(password)) => Ok(Some(Credentials {
            url,
            username,
            password,
        })),
        _ => Ok(None),
    }
}

#[tauri::command]
async fn save_credentials<R: Runtime>(credentials: Credentials, app: AppHandle<R>) -> Result<()> {
    let folder = saved_string(&app, "sync_folder")?.unwrap_or_else(|| "notes".to_string());
    keep_target_while_migrating(&app, &credentials.url, &credentials.username, &folder)?;
    let store = app.store("settings.json")?;

    store.set("server_url", serde_json::json!(credentials.url));
    store.set("username", serde_json::json!(credentials.username));
    store.set("password", serde_json::json!(credentials.password));

    store.save()?;

    Ok(())
}

#[tauri::command]
async fn clear_credentials<R: Runtime>(app: AppHandle<R>) -> Result<()> {
    e2ee_migration::leave_target(&app)?;
    let store = app.store("settings.json")?;

    store.delete("server_url");
    store.delete("username");
    store.delete("password");

    store.save()?;

    Ok(())
}

#[tauri::command]
async fn get_device_id(app: AppHandle, state: State<'_, DeviceIdState>) -> Result<String> {
    get_or_create_device_id(&app, &state)
}

#[tauri::command]
async fn get_settings(app: AppHandle) -> Result<Settings> {
    let store = app.store("settings.json")?;

    let mut map = serde_json::Map::new();
    for key in [
        "theme",
        "autosave",
        "minimize_to_tray",
        "autostart",
        "sync_folder",
        "update_notifications",
        "default_open_mode",
        "font_size",
        "offline_mode",
        "markdown_export",
        "image_compression_mode",
        "default_image_size_percent",
    ] {
        if let Some(val) = store.get(key) {
            map.insert(key.to_string(), val.clone());
        }
    }

    Ok(serde_json::from_value(serde_json::Value::Object(map)).unwrap_or_default())
}

#[tauri::command]
async fn save_settings<R: Runtime>(settings: Settings, app: AppHandle<R>) -> Result<()> {
    // Ohne Server ist der Ordner noch kein Ziel, dann prüft `save_credentials` beides.
    if let Some(url) = saved_string(&app, "server_url")? {
        let username = saved_string(&app, "username")?.unwrap_or_default();
        keep_target_while_migrating(&app, &url, &username, &settings.sync_folder)?;
    }
    let store = app.store("settings.json")?;

    let value = serde_json::to_value(&settings).map_err(|e| AppError::ParseError(e.to_string()))?;
    if let serde_json::Value::Object(map) = value {
        for (k, v) in map {
            store.set(k, v);
        }
    }

    if settings.autostart {
        let _ = app.autolaunch().enable();
    } else {
        let _ = app.autolaunch().disable();
    }

    store.save()?;

    Ok(())
}

#[tauri::command]
fn get_app_version() -> String {
    env!("CARGO_PKG_VERSION").to_string()
}

/// Extrahiert, damit `activity_log::device_display_name()` dieselbe Logik ohne den
/// `#[tauri::command]`-Wrapper wiederverwenden kann (die Makro-generierten Items vertragen sich
/// nicht mit einer geänderten Sichtbarkeit auf der Kommando-Funktion selbst).
pub(crate) fn desktop_environment_impl() -> Option<String> {
    if let Ok(session) = std::env::var("XDG_CURRENT_DESKTOP") {
        return Some(session.to_lowercase());
    }
    if let Ok(session) = std::env::var("DESKTOP_SESSION") {
        return Some(session.to_lowercase());
    }
    if std::env::var("KDE_FULL_SESSION").is_ok() {
        return Some("kde".to_string());
    }
    if std::env::var("GNOME_DESKTOP_SESSION_ID").is_ok() {
        return Some("gnome".to_string());
    }
    None
}

#[tauri::command]
fn get_desktop_environment() -> Option<String> {
    desktop_environment_impl()
}

pub(crate) fn platform_impl() -> &'static str {
    if cfg!(target_os = "windows") {
        "windows"
    } else if cfg!(target_os = "linux") {
        "linux"
    } else if cfg!(target_os = "macos") {
        "macos"
    } else {
        "unknown"
    }
}

#[tauri::command]
fn get_platform() -> &'static str {
    platform_impl()
}

#[cfg(target_os = "windows")]
fn humanize_updater_error(e: impl ToString) -> AppError {
    let msg = e.to_string();
    let lower = msg.to_lowercase();
    if lower.contains("error sending request")
        || lower.contains("dns error")
        || lower.contains("connection refused")
        || lower.contains("timed out")
        || lower.contains("failed to connect")
    {
        AppError::StorageError(
            "Network error while contacting the update server. Please check your connection and try again.".to_string(),
        )
    } else if lower.contains("different key") || lower.contains("signature") {
        AppError::StorageError(
            "Update signature mismatch — please reinstall manually from GitHub.".to_string(),
        )
    } else {
        AppError::StorageError(msg)
    }
}

#[cfg(target_os = "windows")]
#[tauri::command]
async fn check_for_updates(app: AppHandle) -> Result<Option<String>> {
    use tauri_plugin_updater::UpdaterExt;
    let updater = app
        .updater_builder()
        .timeout(std::time::Duration::from_secs(30))
        .build()
        .map_err(|e| AppError::StorageError(e.to_string()))?;
    let update = updater.check().await.map_err(humanize_updater_error)?;
    Ok(update.map(|u| u.version))
}

#[cfg(not(target_os = "windows"))]
#[tauri::command]
async fn check_for_updates(_app: AppHandle) -> Result<Option<String>> {
    Ok(None)
}

#[cfg(target_os = "windows")]
#[tauri::command]
async fn install_update(app: AppHandle) -> Result<()> {
    use tauri_plugin_updater::UpdaterExt;
    let updater = app
        .updater_builder()
        .timeout(std::time::Duration::from_secs(30))
        .build()
        .map_err(|e| AppError::StorageError(e.to_string()))?;
    if let Some(update) = updater.check().await.map_err(humanize_updater_error)? {
        let setup = update
            .download(|_, _| {}, || {})
            .await
            .map_err(humanize_updater_error)?;
        // `install` beendet den Prozess, und während des Ladens kann man weiterschreiben
        if !save_open_note(&app, false).await {
            return Err(AppError::StorageError(
                "The open note could not be saved. Try again.".to_string(),
            ));
        }
        update.install(setup).map_err(humanize_updater_error)?;
        app.exit(0);
        Ok(())
    } else {
        Err(AppError::StorageError(
            "Update no longer available. Please click 'Check for Updates' again.".to_string(),
        ))
    }
}

#[cfg(not(target_os = "windows"))]
#[tauri::command]
async fn install_update(_app: AppHandle) -> Result<()> {
    Err(AppError::StorageError(
        "In-app updates are not available on this platform. Please use your package manager."
            .to_string(),
    ))
}

#[tauri::command]
async fn update_tray_setting(enabled: bool, state: State<'_, TraySettings>) -> Result<()> {
    let mut lock = lock_recover(&state.0);
    *lock = enabled;
    Ok(())
}

#[tauri::command]
async fn color_notes(ids: Vec<String>, color: Option<String>, app: AppHandle) -> Result<()> {
    for id in &ids {
        if let Some(mut note) = local_store::get_note(&app, id) {
            note.color = color.clone();
            note.updated_at = chrono::Utc::now().timestamp_millis();
            local_store::mark_dirty(&app, &mut note);
            local_store::put_note(&app, &note);
        }
    }
    scheduler::trigger_sync(&app);
    Ok(())
}

#[tauri::command]
async fn pin_notes<R: Runtime>(ids: Vec<String>, pinned: bool, app: AppHandle<R>) -> Result<()> {
    for id in &ids {
        if let Some(mut note) = local_store::get_note(&app, id) {
            note.is_pinned = if pinned { Some(true) } else { None };
            note.updated_at = chrono::Utc::now().timestamp_millis();
            local_store::mark_dirty(&app, &mut note);
            local_store::put_note(&app, &note);
        }
    }
    scheduler::trigger_sync(&app);
    Ok(())
}

#[tauri::command]
async fn archive_notes(ids: Vec<String>, archived: bool, app: AppHandle) -> Result<()> {
    for id in &ids {
        if let Some(mut note) = local_store::get_note(&app, id) {
            note.archived_at = if archived {
                Some(chrono::Utc::now().timestamp_millis())
            } else {
                None
            };
            note.updated_at = chrono::Utc::now().timestamp_millis();
            local_store::mark_dirty(&app, &mut note);
            local_store::put_note(&app, &note);
        }
    }
    scheduler::trigger_sync(&app);
    Ok(())
}

#[tauri::command]
async fn list_archive(app: AppHandle) -> Result<Vec<NoteMetadata>> {
    let mut archived: Vec<NoteMetadata> = local_store::list_notes(&app)
        .into_iter()
        .filter(|note| note.archived_at.is_some() && note.trashed_at.is_none())
        .map(|note| NoteMetadata::from(&note))
        .collect();
    archived.sort_by(|a, b| {
        let a_pin = a.is_pinned.unwrap_or(false);
        let b_pin = b.is_pinned.unwrap_or(false);
        b_pin
            .cmp(&a_pin)
            .then_with(|| b.edited_at().cmp(&a.edited_at()))
    });
    Ok(archived)
}

// ── Ordner-Commands ──────────────────────────────────────────────────────────

#[tauri::command]
async fn list_folders<R: Runtime>(app: AppHandle<R>) -> Result<Vec<Folder>> {
    let mut folders: Vec<Folder> = local_store::active_folders(&app)
        .into_iter()
        .map(|meta| Folder {
            name: meta.name,
            color: meta.color,
            local_only: meta.local_only,
        })
        .collect();
    // Liegt noch eine Notiz in einem anderswo gelöschten Ordner, bleibt er sichtbar, sonst stünde
    // sie in keiner Ansicht. Nur abgeleitet, der Ordner bleibt gelöscht (Android `loadFolders`).
    for note in local_store::list_notes(&app) {
        let Some(name) = note.folder_name else {
            continue;
        };
        if note.trashed_at.is_none()
            && note.archived_at.is_none()
            && !folders.iter().any(|f| f.name.eq_ignore_ascii_case(&name))
        {
            folders.push(Folder {
                name,
                color: None,
                local_only: false,
            });
        }
    }
    Ok(folders)
}

#[tauri::command]
async fn create_folder<R: Runtime>(
    name: String,
    color: Option<String>,
    local_only: bool,
    app: AppHandle<R>,
) -> Result<Vec<Folder>> {
    if !validate_folder_name(&name) {
        return Err(AppError::WebDav(format!("Invalid folder name: {}", name)));
    }
    local_store::upsert_folder(&app, &name, color, false, local_only);
    if !local_only {
        scheduler::trigger_sync(&app);
    }
    list_folders(app).await
}

#[tauri::command]
async fn rename_folder<R: Runtime>(
    old_name: String,
    new_name: String,
    app: AppHandle<R>,
) -> Result<Vec<Folder>> {
    if !validate_folder_name(&new_name) {
        return Err(AppError::WebDav(format!(
            "Invalid folder name: {}",
            new_name
        )));
    }
    // Wie Android: kein Umbenennen auf einen vorhandenen Ordner, auch nicht nur in Groß-/Klein-
    // schreibung. Das eine mischte einen nur-lokalen Ordner in einen gesyncten, beim anderen sind
    // alter und neuer Server-Pfad je nach Server dasselbe oder zwei verschiedene Verzeichnisse.
    if same_name(&old_name, &new_name)
        || local_store::active_folders(&app)
            .iter()
            .any(|f| same_name(&f.name, &new_name))
    {
        return Err(AppError::FolderExists(new_name));
    }
    let now = chrono::Utc::now().timestamp_millis();
    // Notizen mit Server-Kopie sammeln — für Move-Cleanup der alten Server-Pfade. Nicht bei einem
    // nur-lokalen Ordner: dort behaltene Server-Kopien gehen dieses Gerät nichts mehr an.
    let is_local = local_store::is_local_only(&app, Some(&old_name));
    let to_move: Vec<(String, Option<String>)> = local_store::list_notes(&app)
        .into_iter()
        .filter(|n| {
            !is_local
                && n.folder_name
                    .as_deref()
                    .map(|f| same_name(f, &old_name))
                    .unwrap_or(false)
                && matches!(
                    n.sync_status,
                    SyncStatus::Synced | SyncStatus::Pending | SyncStatus::Conflict
                )
        })
        .map(|n| (n.id, Some(old_name.clone())))
        .collect();

    // Ordner-Meta + folder_name aller Notizen umbenennen
    local_store::rename_folder(&app, &old_name, &new_name);

    // Umbenannte Notizen als PENDING markieren (müssen zum neuen Pfad hochgeladen werden)
    for note in local_store::list_notes(&app) {
        if note
            .folder_name
            .as_deref()
            .map(|f| same_name(f, &new_name))
            .unwrap_or(false)
        {
            let mut n = note;
            n.updated_at = now;
            local_store::mark_dirty(&app, &mut n);
            local_store::put_note(&app, &n);
        }
    }

    if !to_move.is_empty() {
        sync_queue::enqueue_move_deletions(&app, &to_move);
    }
    scheduler::trigger_sync(&app);
    list_folders(app).await
}

#[tauri::command]
async fn delete_folder<R: Runtime>(
    name: String,
    keep_notes: bool,
    app: AppHandle<R>,
) -> Result<Vec<Folder>> {
    let now = chrono::Utc::now().timestamp_millis();
    let is_local = local_store::is_local_only(&app, Some(&name));
    let notes: Vec<_> = local_store::list_notes(&app)
        .into_iter()
        .filter(|n| {
            n.folder_name
                .as_deref()
                .map(|f| f.eq_ignore_ascii_case(&name))
                .unwrap_or(false)
        })
        .collect();

    for note in &notes {
        let trashed = note.trashed_at.is_some();
        // Nur-lokaler Ordner: der Papierkorb bleibt lokal, auf dem Server liegt nichts
        if trashed && is_local {
            continue;
        }
        let mut n = note.clone();
        if keep_notes || trashed {
            // Auf Root, auch Notizen im Papierkorb (Android: queueOldPathDeletions). Der
            // Ordner-Grabstein löscht das Server-Verzeichnis samt Inhalt: mit altem folderName
            // stünde eine Notiz im Papierkorb danach ohne Server-Datei da.
            if !is_local
                && matches!(
                    note.sync_status,
                    SyncStatus::Synced | SyncStatus::Pending | SyncStatus::Conflict
                )
            {
                sync_queue::enqueue_move_deletions(&app, &[(note.id.clone(), Some(name.clone()))]);
            }
            n.folder_name = None;
        } else {
            n.trashed_at = Some(now);
        }
        n.updated_at = now;
        local_store::mark_dirty(&app, &mut n);
        local_store::put_note(&app, &n);
    }

    local_store::upsert_folder(&app, &name, None, true, is_local);
    if !is_local {
        sync_queue::enqueue_folder_tombstone(&app, &name);
    }
    scheduler::trigger_sync(&app);
    activity_log::log(
        &app,
        activity_log::Op::FolderDelete,
        activity_log::Src::Local,
        None,
        None,
        Some(&name),
        None,
        None,
    );
    list_folders(app).await
}

#[tauri::command]
async fn set_folder_color(
    name: String,
    color: Option<String>,
    app: AppHandle,
) -> Result<Vec<Folder>> {
    local_store::set_folder_color(&app, &name, color);
    let is_local = local_store::is_local_only(&app, Some(&name));
    if !is_local {
        scheduler::trigger_sync(&app);
    }
    list_folders(app).await
}

#[tauri::command]
async fn move_notes<R: Runtime>(
    ids: Vec<String>,
    target_folder: Option<String>,
    app: AppHandle<R>,
) -> Result<()> {
    let now = chrono::Utc::now().timestamp_millis();
    let mut move_deletions: Vec<(String, Option<String>)> = Vec::new();
    for id in &ids {
        if let Some(mut note) = local_store::get_note(&app, id) {
            // Alte Server-Datei aufräumen wenn Notiz eine Server-Kopie hatte und Ordner wechselt
            // (Synced | Pending | Conflict — konsistent mit rename_folder/delete_folder).
            if matches!(
                note.sync_status,
                SyncStatus::Synced | SyncStatus::Pending | SyncStatus::Conflict
            ) && note.folder_name.as_deref().map(str::to_lowercase)
                != target_folder.as_deref().map(str::to_lowercase)
            {
                move_deletions.push((note.id.clone(), note.folder_name.clone()));
            }
            note.folder_name = target_folder.clone();
            note.updated_at = now;
            local_store::mark_dirty(&app, &mut note);
            local_store::put_note(&app, &note);
        }
    }
    if !move_deletions.is_empty() {
        sync_queue::enqueue_move_deletions(&app, &move_deletions);
    }
    scheduler::trigger_sync(&app);
    Ok(())
}

#[tauri::command]
async fn set_folder_local_only<R: Runtime>(
    name: String,
    local_only: bool,
    remove_from_server: bool,
    app: AppHandle<R>,
) -> Result<Vec<Folder>> {
    if local_only {
        // Ordner als local-only markieren — Sync-Engine überspringt ihn künftig
        let color = local_store::active_folders(&app)
            .into_iter()
            .find(|f| f.name.eq_ignore_ascii_case(&name))
            .and_then(|f| f.color);
        local_store::upsert_folder(&app, &name, color, false, true);

        if remove_from_server {
            // Server-Kopien löschen + Ordner-Tombstone
            let ids: Vec<(String, Option<String>)> = local_store::list_notes(&app)
                .into_iter()
                .filter(|n| {
                    n.folder_name
                        .as_deref()
                        .map(|f| f.eq_ignore_ascii_case(&name))
                        .unwrap_or(false)
                        && matches!(n.sync_status, SyncStatus::Synced | SyncStatus::Pending)
                })
                .map(|n| (n.id, Some(name.clone())))
                .collect();
            sync_queue::enqueue_deletions(&app, &ids);
            sync_queue::enqueue_folder_tombstone(&app, &name);
            scheduler::trigger_sync(&app);
        }
    } else {
        // Ordner wieder in den Sync aufnehmen
        sync_queue::cancel_folder_deletions(&app, &name);
        let now = chrono::Utc::now().timestamp_millis();
        for note in local_store::list_notes(&app) {
            if note
                .folder_name
                .as_deref()
                .map(|f| f.eq_ignore_ascii_case(&name))
                .unwrap_or(false)
                && note.trashed_at.is_none()
            {
                let mut n = note;
                if n.sync_status == SyncStatus::Synced {
                    // Seit dem letzten Abgleich hier nicht geändert: Eine neuere Fassung vom Server
                    // gewinnt dann ohne Konflikt, fehlt sie dort, wird diese hochgeladen.
                    n.sync_status = SyncStatus::LocalOnly;
                } else {
                    n.updated_at = now;
                    n.sync_status = SyncStatus::Pending;
                }
                local_store::put_note(&app, &n);
            }
        }
        let color = local_store::active_folders(&app)
            .into_iter()
            .find(|f| f.name.eq_ignore_ascii_case(&name))
            .and_then(|f| f.color);
        local_store::upsert_folder(&app, &name, color, false, false);
        scheduler::trigger_sync(&app);
    }
    list_folders(app).await
}

/// Jetzt synchronisieren. Mit offenem Auftrag setzt es zuerst den fort.
#[tauri::command]
async fn sync<R: Runtime>(app: AppHandle<R>) -> Result<scheduler::SyncOutcome> {
    scheduler::run(&app, false).await
}

/// Die fremde Fassung auf dem Server samt ETag, dazu Dateien mit der Fassung, die dieses Gerät schon
/// kennt: Nach einem Verschieben kann beides nebeneinander liegen. Lokal ändert sich nichts.
async fn fetch_server_version(
    id: &str,
    app: &AppHandle<impl Runtime>,
    state: &WebDavState,
) -> Result<(Note, Option<String>, Vec<NoteFile>)> {
    let client = lock_recover(&state.0)
        .clone()
        .ok_or(AppError::NotConnected)?;
    // Direktpfad: frisch prüfen, fail-closed (kein nächster Lauf fasst hier nach).
    let client = e2ee::open_target(&client, app).await?;
    let listing = client.list_notes_with_folders().await?;
    let base = sync_engine::load_bases(app).etags.remove(id);
    let (mut known, mut foreign): (Vec<_>, Vec<_>) = listing
        .files
        .into_iter()
        .filter(|f| f.id.eq_ignore_ascii_case(id))
        .partition(|f| etags_match(f.etag.as_deref(), base.as_deref()));
    if foreign.is_empty() {
        std::mem::swap(&mut known, &mut foreign);
    }
    let mut newest: Option<(Note, Option<String>)> = None;
    for file in &foreign {
        match client.get_note_with_etag(id, file.folder.as_deref()).await {
            Ok(copy)
                if newest
                    .as_ref()
                    .is_some_and(|(n, _)| n.updated_at > copy.0.updated_at) => {}
            Ok(copy) => newest = Some(copy),
            Err(AppError::NoteNotFound(_)) => {}
            Err(e) => return Err(e),
        }
    }
    match newest {
        Some((note, etag)) => Ok((note, etag, known)),
        None if listing.failed.is_empty() => Err(AppError::GoneFromServer),
        None => Err(AppError::WebDav("Folder listing is incomplete".to_string())),
    }
}

/// Zum Vergleichen vor der Entscheidung, siehe [`resolve_conflict`].
#[tauri::command]
async fn get_server_version<R: Runtime>(
    id: String,
    app: AppHandle<R>,
    state: State<'_, WebDavState>,
) -> Result<Note> {
    let (mut note, ..) = fetch_server_version(&id, &app, &state).await?;
    note.fix_note_type();
    Ok(note)
}

#[tauri::command]
async fn resolve_conflict<R: Runtime>(
    id: String,
    resolution: String,
    app: AppHandle<R>,
    state: State<'_, WebDavState>,
) -> Result<()> {
    let now = chrono::Utc::now().timestamp_millis();
    match resolution.as_str() {
        "keep_mine" => {
            if let Some(mut note) = local_store::get_note(&app, &id) {
                note.sync_status = SyncStatus::Pending;
                note.updated_at = now;
                local_store::put_note(&app, &note);
                // Gemeinsamen Stand verwerfen: genau er hat den Upload blockiert. Ohne das liefe der
                // nächste Sync in denselben Konflikt (und das PUT in dieselbe Precondition).
                sync_engine::forget_base(&app, &id);
                scheduler::trigger_sync(&app);
            }
        }
        "use_server" => {
            let (mut note, etag, known) = fetch_server_version(&id, &app, &state).await?;
            note.sync_status = SyncStatus::Synced;
            local_store::put_note(&app, &note);
            // Die lokale Kopie ist jetzt exakt diese Server-Fassung — sie ist die neue Basis.
            // Ohne ETag lieber keiner: dann läuft der nächste Upload ungeprüft durch, statt an einem
            // veralteten einen Konflikt zu erfinden.
            sync_engine::remember_base(&app, &note, etag);
            if !known.is_empty() {
                sync_queue::enqueue_outdated_files(&app, &known);
                scheduler::trigger_sync(&app);
            }
        }
        other => {
            return Err(AppError::WebDav(format!(
                "Ungültige Konflikt-Auflösung: {}",
                other
            )));
        }
    }
    Ok(())
}

/// Zähl-Ergebnis für den Remote-Ziel-Wechsel-Dialog (Migrate/Replace/Cancel).
#[derive(serde::Serialize)]
struct UnsyncedCounts {
    at_risk: usize,
    local_only: usize,
}

#[tauri::command]
async fn count_unsynced(app: AppHandle) -> Result<UnsyncedCounts> {
    let notes = local_store::list_notes(&app);
    let (at_risk, local_only) = local_store::unsynced_counts(&notes);
    Ok(UnsyncedCounts {
        at_risk,
        local_only,
    })
}

/// "Notizen mitnehmen": alle Notizen außer offenen Konflikten auf PENDING zurücksetzen. Der
/// Frontend-Aufrufer verbindet danach mit dem neuen Ziel (`connect`), was einen normalen Merge-Sync
/// anstößt — nichts wird hier gelöscht oder heruntergeladen.
#[tauri::command]
async fn migrate_to_new_target<R: Runtime>(app: AppHandle<R>) -> Result<()> {
    e2ee_migration::leave_target(&app)?;
    local_store::queue_upload(&app, |_| true)?;
    sync_engine::clear_bases(&app);
    Ok(())
}

/// Wird aufgerufen wenn der Nutzer den Markdown-Export in den Einstellungen einschaltet (false →
/// true). Setzt alle synchronen Notizen auf PENDING, damit der nächste Sync den `.md`-Spiegel für den
/// gesamten Bestand nachträgt — sonst hätten nur künftig bearbeitete Notizen eine `.md`-Datei.
// ponytail: re-uploadet dabei auch die unveränderte JSON (kein md-only Export-Pass) — auf einem
// LAN-Server ein einmaliger, vernachlässigbarer Zusatz-Traffic; reuse statt Sonderlogik.
#[tauri::command]
async fn backfill_markdown<R: Runtime>(app: AppHandle<R>) -> Result<()> {
    // Danach gibt es keinen Spiegel mehr, und „offen" gälte beim Abschluss als hier geändert.
    e2ee_migration::ensure_none(&app)?;
    // Verschlüsselt gibt es keinen Spiegel, es lüde nur jede Notiz neu hoch.
    if e2ee::status(&app, configured_target(&app)?.as_ref()).encrypted {
        return Ok(());
    }
    local_store::queue_upload(&app, |status| status == SyncStatus::Synced)?;
    scheduler::trigger_sync(&app);
    Ok(())
}

/// "Nicht mitnehmen": lokalen Stand (Notizen + Ordner-Metadaten + Offline-Queue) verwerfen und
/// durch den Inhalt des neuen Ziels ersetzen. Prüft zuerst die Erreichbarkeit (Guard); ein leeres
/// neues Ziel ist kein Fehler. Läuft exklusiv zum Scheduler-Sync und kehrt erst nach dem
/// vollständigen Download zurück (Race-Fix: das Frontend darf erst danach schließen/neu laden).
///
/// `secret`: Passphrase oder Recovery-Code, wenn das neue Ziel verschlüsselt ist ([`e2ee_check`]).
#[tauri::command]
async fn replace_with_new_target<R: Runtime>(
    url: String,
    username: String,
    password: String,
    sync_folder: Option<String>,
    secret: Option<String>,
    app: AppHandle<R>,
    device_id_state: State<'_, DeviceIdState>,
    state: State<'_, WebDavState>,
    sync_lock: State<'_, SyncLockState>,
) -> Result<()> {
    e2ee_migration::ensure_idle(&app)?;
    let folder = sync_folder.unwrap_or_else(|| "notes".to_string());
    let client = WebDavClient::new(&url, &username, &password, &folder)?;
    e2ee::check_connection(&client, &app, markdown_export_enabled(&app)).await?;
    // Verschlüsseltes Ziel ohne passenden Schlüssel: ablehnen, bevor lokal etwas gelöscht wird.
    // Danach käme sonst „keine Notizen auf dem Server" heraus, mit leerem lokalen Stand.
    // Prüffehler ebenso.
    let unlocked = match secret {
        Some(secret) => e2ee::unlock(&client, secret).await?,
        None => None,
    };
    if unlocked.is_none() {
        e2ee::open_target(&client, &app).await?;
    }

    let _guard = sync_lock.0.lock().await;
    // Noch einmal: Während des Wartens kann das Ein- oder Ausschalten begonnen haben, und ab hier ist alles weg.
    e2ee_migration::leave_target(&app)?;

    local_store::clear_all_notes(&app);
    local_store::clear_all_folders(&app);
    sync_queue::clear_all(&app);
    sync_engine::clear_bases(&app);
    if let Some(unlocked) = unlocked {
        unlocked.adopt(&app, &sync_engine::Bases::default())?;
    }

    {
        let mut lock = lock_recover(&state.0);
        *lock = Some(client.clone());
    }
    let device_id = get_or_create_device_id(&app, &device_id_state)?;
    let summary = sync_engine::run_sync(&client, &app, &device_id, TRASH_RETENTION_MS).await;
    summary.emit(&app);
    Ok(())
}

/// Solange die Verschlüsselung eingeschaltet wird, bleiben Server, Ordner und Nutzer. Das gespeicherte
/// Ziel geht immer, auch mit unlesbarem Auftrag: So lassen sich Passwort und übrige Einstellungen
/// ändern. Sonst nur das Ziel des Auftrags, falls `settings.json` verloren ging.
fn keep_target_while_migrating(
    app: &AppHandle<impl Runtime>,
    url: &str,
    username: &str,
    folder: &str,
) -> Result<()> {
    let Err(migrating) = e2ee_migration::ensure_idle(app) else {
        return Ok(());
    };
    let client = WebDavClient::new(url, "", "", folder)?;
    let saved_user = saved_string(app, "username")?;
    if is_saved_target(app, &client)? && saved_user.as_deref() == Some(username) {
        return Ok(());
    }
    match e2ee_migration::load(app) {
        Ok(Some(job)) if job.target == client.e2ee_marker_url() && job.username == username => {
            Ok(())
        }
        _ => Err(migrating),
    }
}

/// Gleicher Server und gleicher Ordner wie gespeichert?
fn is_saved_target(app: &AppHandle<impl Runtime>, client: &WebDavClient) -> Result<bool> {
    let saved = configured_target(app)?;
    Ok(saved.is_some_and(|c| c.e2ee_marker_url() == client.e2ee_marker_url()))
}

/// Client für das gespeicherte Ziel, nur für seine URLs. Geht auch ohne Verbindung.
fn configured_target(app: &AppHandle<impl Runtime>) -> Result<Option<WebDavClient>> {
    let Some(url) = saved_string(app, "server_url")? else {
        return Ok(None);
    };
    let folder = saved_string(app, "sync_folder")?.unwrap_or_else(|| "notes".to_string());
    WebDavClient::new(&url, "", "", &folder).map(Some)
}

/// Client mit den gespeicherten Zugangsdaten, dazu der Nutzer. Anders als der Client im State immer
/// auf dem Stand der Einstellungen.
pub(crate) fn saved_account(app: &AppHandle<impl Runtime>) -> Result<(WebDavClient, String)> {
    let saved = |key| saved_string(app, key);
    let url = saved("server_url")?.ok_or(AppError::NotConnected)?;
    let username = saved("username")?.ok_or(AppError::NotConnected)?;
    let password = saved("password")?.ok_or(AppError::NotConnected)?;
    let folder = saved("sync_folder")?.unwrap_or_else(|| "notes".to_string());
    let client = WebDavClient::new(&url, &username, &password, &folder)?;
    Ok((client, username))
}

fn saved_string(app: &AppHandle<impl Runtime>, key: &str) -> Result<Option<String>> {
    let value = app.store("settings.json")?.get(key);
    Ok(value.and_then(|v| v.as_str().map(String::from)))
}

/// Verschlüsselung des gespeicherten Ziels, Stand des letzten Syncs. Ohne Request.
#[tauri::command]
async fn e2ee_status<R: Runtime>(app: AppHandle<R>) -> Result<e2ee::Status> {
    Ok(e2ee::status(&app, configured_target(&app)?.as_ref()))
}

/// Mit Passphrase oder Recovery-Code entsperren. Danach lädt das Frontend neu und synchronisiert.
#[tauri::command]
async fn join_encryption<R: Runtime>(
    secret: String,
    app: AppHandle<R>,
    state: State<'_, WebDavState>,
    sync_lock: State<'_, SyncLockState>,
) -> Result<()> {
    let client = lock_recover(&state.0).clone();
    let client = client.ok_or(AppError::NotConnected)?;
    let _guard = sync_lock.0.lock().await;
    e2ee::join(&client, &app, secret).await
}

/// Für die Rückfrage vor [`leave_encryption`]: liegen noch verschlüsselte Notizen auf dem Server?
#[tauri::command]
async fn encrypted_notes_left(state: State<'_, WebDavState>) -> Result<bool> {
    let client = lock_recover(&state.0).clone();
    let client = client.ok_or(AppError::NotConnected)?;
    client.encrypted_notes_left().await
}

/// Unverschlüsselt weiter, nachdem anderswo ausgeschaltet wurde. Nur nach Rückfrage.
#[tauri::command]
async fn leave_encryption<R: Runtime>(
    app: AppHandle<R>,
    state: State<'_, WebDavState>,
    sync_lock: State<'_, SyncLockState>,
) -> Result<()> {
    let client = lock_recover(&state.0).clone();
    let client = client.ok_or(AppError::NotConnected)?;
    let _guard = sync_lock.0.lock().await;
    e2ee::leave(&client, &app, markdown_export_enabled(&app)).await
}

/// Wie [`e2ee_status`] für ein noch nicht gespeichertes Ziel, frisch vom Server: für Verbindungstest
/// und Zielwechsel.
#[tauri::command]
async fn e2ee_check<R: Runtime>(
    url: String,
    username: String,
    password: String,
    sync_folder: Option<String>,
    app: AppHandle<R>,
) -> Result<e2ee::Status> {
    let folder = sync_folder.unwrap_or_else(|| "notes".to_string());
    let client = WebDavClient::new(&url, &username, &password, &folder)?;
    let (encrypted, blocked) = match e2ee::open_target(&client, &app).await {
        Ok(target) => (target.encrypted(), None),
        Err(e) => (false, Some(e.e2ee_why().ok_or(e)?.to_string())),
    };
    Ok(e2ee::Status {
        blocked,
        encrypted,
        ..Default::default()
    })
}

/// Neuer Recovery-Code zum Aufschreiben, noch ohne jede Wirkung. Er geht mit an [`start_encryption`].
#[tauri::command]
fn create_recovery_code() -> Result<String> {
    Ok(crypto::generate_recovery_code()?)
}

/// Verschlüsselung einschalten. Kehrt zurück, sobald es keine Fragen mehr gibt und der Auftrag steht. Das
/// Kopieren läuft im Hintergrund, auch nach einem Neustart, den Stand zeigen [`e2ee_status`] und das Event
/// `e2ee-progress`.
#[tauri::command]
async fn start_encryption<R: Runtime>(
    passphrase: String,
    recovery_code: String,
    confirmed: e2ee_migration::Confirmed,
    app: AppHandle<R>,
) -> Result<Option<e2ee_migration::Question>> {
    let question = e2ee_migration::turn_on(&app, passphrase, recovery_code, confirmed).await?;
    if question.is_none() {
        tauri::async_runtime::spawn(async move {
            scheduler::run_once(&app).await;
        });
    }
    Ok(question)
}

/// Wie [`sync`], dazu die Antwort auf `replace_leftover`, falls der Auftrag danach fragt.
#[tauri::command]
async fn continue_encryption<R: Runtime>(
    replace_leftover: bool,
    app: AppHandle<R>,
) -> Result<scheduler::SyncOutcome> {
    scheduler::run(&app, replace_leftover).await
}

/// Zurück zum Klartext. Hält eine laufende Kopie an.
#[tauri::command]
async fn cancel_encryption<R: Runtime>(
    confirmed: e2ee_migration::Confirmed,
    app: AppHandle<R>,
) -> Result<Option<e2ee_migration::Question>> {
    let result = e2ee_migration::cancel_now(&app, confirmed).await;
    // Der normale Sync holt alles nach. War es zu spät, läuft stattdessen der Auftrag weiter.
    scheduler::trigger_sync(&app);
    result
}

/// Verschlüsselung ausschalten. `Ok`: Geprüft und synchronisiert, zurückgeschrieben wird im Hintergrund,
/// den Stand zeigen [`e2ee_status`] und das Event `e2ee-progress`. Nach einem Halt derselbe Befehl noch
/// einmal, abbrechen geht mit [`cancel_encryption`].
#[tauri::command]
async fn turn_off_encryption<R: Runtime>(app: AppHandle<R>) -> Result<()> {
    e2ee_migration::turn_off(&app).await?;
    tauri::async_runtime::spawn(async move {
        scheduler::run_once(&app).await;
    });
    Ok(())
}

/// Letzte lokale Aktivitätsprotokoll-Einträge, neueste zuerst (Tail-Read, kein Voll-Laden).
#[tauri::command]
async fn list_activity_log(app: AppHandle) -> Result<Vec<activity_log::Entry>> {
    let mut entries = activity_log::read_tail(&app, activity_log::UI_PAGE_SIZE);
    entries.reverse();
    Ok(entries)
}

/// Lokales Aktivitätsprotokoll löschen. Das Protokoll ist rein lokal — es gibt keine Serverkopie,
/// die mitgelöscht werden müsste.
#[tauri::command]
async fn clear_activity_log(app: AppHandle) -> Result<()> {
    activity_log::clear_local(&app);
    Ok(())
}

/// State to track minimize-to-tray setting at runtime
struct TraySettings(Mutex<bool>);

/// Ab dann bleibt die Seite stehen: Neu laden (F5, Strg+R oder das Menü der WebView) würde verwerfen, was noch
/// nicht gespeichert ist.
static PAGE_LOADED: AtomicBool = AtomicBool::new(false);

/// Wartet auf die Antwort der Oberfläche auf `save-now`.
#[derive(Default)]
struct SaveReply(Mutex<Option<tokio::sync::oneshot::Sender<bool>>>);

/// Vor dem Ende der App: Die Oberfläche speichert den offenen Text, Autosave wartet damit 3 s.
/// false: Das ging nicht, oder eine neuere Anfrage hat diese abgelöst. Mit `quitting` fragt die Oberfläche
/// dann, ob trotzdem beendet werden soll.
async fn save_open_note(app: &AppHandle<impl Runtime>, quitting: bool) -> bool {
    let (reply, saved) = tokio::sync::oneshot::channel();
    *lock_recover(&app.state::<SaveReply>().0) = Some(reply);
    let _ = app.emit("save-now", quitting);
    match tokio::time::timeout(Duration::from_secs(5), saved).await {
        Ok(saved) => saved.unwrap_or(false),
        // Keine Antwort: noch nicht geladen oder abgestürzt. Beenden muss trotzdem gehen.
        Err(_) => true,
    }
}

/// Fenster geschlossen oder „Quit“ im Tray.
fn request_quit(app: &AppHandle) {
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        if save_open_note(&app, true).await {
            app.exit(0);
        } else if let Some(window) = app.get_webview_window("main") {
            // Aus dem Tray beendet: Die Frage soll man sehen
            let _ = app.run_on_main_thread(move || restore_window(&window));
        }
    });
}

/// Abmelden und Herunterfahren: Das System schickt SIGTERM, manchmal zugleich SIGHUP. Gefragt wird nicht,
/// die Sitzung endet so oder so.
#[cfg(unix)]
fn quit_on_signal(app: AppHandle) {
    use tokio::signal::unix::{signal, SignalKind};
    tauri::async_runtime::spawn(async move {
        let (Ok(mut term), Ok(mut hup)) = (
            signal(SignalKind::terminate()),
            signal(SignalKind::hangup()),
        ) else {
            return;
        };
        tokio::select! { _ = term.recv() => {}, _ = hup.recv() => {} }
        save_open_note(&app, false).await;
        app.exit(0);
    });
}

/// Antwort auf `save-now`.
#[tauri::command]
fn note_saved(saved: bool, reply: State<'_, SaveReply>) {
    if let Some(reply) = lock_recover(&reply.0).take() {
        let _ = reply.send(saved);
    }
}

/// Beenden, obwohl sich die offene Notiz nicht speichern ließ.
#[tauri::command]
fn quit(app: AppHandle) {
    app.exit(0);
}

/// Zeigt das (per `visible: false` initial versteckte) Hauptfenster. Vom Frontend aufgerufen,
/// sobald die Splash-Markup im DOM ist — verhindert einen weißen Frame vor dem ersten Paint.
#[tauri::command]
fn show_main_window(app: tauri::AppHandle) {
    PAGE_LOADED.store(true, Ordering::Relaxed);
    if let Some(window) = app.get_webview_window("main") {
        show_first_time(&window);
    }
}

/// Erstes Anzeigen: vorher an den Bildschirm anpassen. Erst hier, nicht in `setup`: dort steckt
/// die von window-state wiederhergestellte Größe noch in der Event-Queue. Nur im Main-Thread.
fn show_first_time(window: &tauri::WebviewWindow) {
    if let Ok(false) = window.is_visible() {
        fit_to_monitor(window);
    }
    let _ = window.show();
}

/// Neue Fenstergröße, wenn das Fenster nicht auf die Arbeitsfläche passt, sonst `None`. Eine zu
/// große Achse wird auf 90 % der Fläche verkleinert; die Mindestgröße aus tauri.conf.json setzt
/// das Fenstersystem selbst durch.
fn fit_window_size(window: (u32, u32), area: (u32, u32)) -> Option<(u32, u32)> {
    let fit = |w: u32, a: u32| if w > a { a * 9 / 10 } else { w };
    let fitted = (fit(window.0, area.0), fit(window.1, area.1));
    (fitted != window).then_some(fitted)
}

/// Der Standard 1000×850 oder eine auf einem größeren Monitor gespeicherte Größe ragt auf kleinen
/// Bildschirmen über den Rand; zentriert landet dann die Titelleiste oberhalb des Bildschirms
/// (z. B. 1366×768, oder der 800×600-Test des AppImage-Katalogs).
fn fit_to_monitor(window: &tauri::WebviewWindow) {
    if window.is_maximized().unwrap_or(false) {
        return;
    }
    // Ein noch verstecktes Fenster kennt seinen Monitor nicht überall (Wayland), daher Fallbacks
    let monitor = window
        .current_monitor()
        .ok()
        .flatten()
        .or_else(|| window.primary_monitor().ok().flatten())
        .or_else(|| window.available_monitors().ok()?.into_iter().next());
    // Nur die Innengröße: outer_size() und damit center() liefern für ein noch verstecktes
    // X11-Fenster Unsinn (negative Werte als u32). Für Rahmen/Titelleiste reichen die 10 % Luft.
    let (Some(monitor), Some(size)) = (monitor, pending_inner_size(window)) else {
        return;
    };
    let area = monitor.work_area();
    let Some((w, h)) = fit_window_size(
        (size.width, size.height),
        (area.size.width, area.size.height),
    ) else {
        return;
    };
    eprintln!(
        "[window] {}x{} does not fit the {}x{} work area, resizing to {}x{}",
        size.width, size.height, area.size.width, area.size.height, w, h
    );
    let _ = window.set_size(tauri::PhysicalSize::new(w, h));
    let _ = window.set_position(tauri::PhysicalPosition::new(
        area.position.x + ((area.size.width - w) / 2) as i32,
        area.position.y + ((area.size.height - h) / 2) as i32,
    ));
}

/// Innengröße eines noch versteckten Fensters. tao kennt sie unter Linux erst nach dem ersten
/// configure-Event (also nach dem Anzeigen); GTK liefert vorher die angeforderte Größe.
fn pending_inner_size(window: &tauri::WebviewWindow) -> Option<tauri::PhysicalSize<u32>> {
    #[cfg(target_os = "linux")]
    {
        use gtk::prelude::GtkWindowExt;
        let (w, h) = window.gtk_window().ok()?.size();
        let scale = window.scale_factor().ok()?;
        Some(tauri::LogicalSize::new(w as f64, h as f64).to_physical(scale))
    }
    #[cfg(not(target_os = "linux"))]
    window.inner_size().ok()
}

fn restore_window(window: &tauri::WebviewWindow) {
    #[cfg(target_os = "linux")]
    {
        use gtk::prelude::GtkWindowExt;

        if let Ok(gtk_window) = window.gtk_window() {
            gtk_window.present();
        }

        if let Ok(true) = window.is_minimized() {
            let _ = window.unminimize();
        }
    }

    #[cfg(not(target_os = "linux"))]
    {
        if let Ok(false) = window.is_visible() {
            let _ = window.show();
        }
        if let Ok(true) = window.is_minimized() {
            let _ = window.unminimize();
        }
        let _ = window.set_focus();
    }
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    // ponytail: Arc<Notify> für den Scheduler — einmal erstellt, dann geteilt zw. manage() und spawn()
    let notify = Arc::new(tokio::sync::Notify::new());
    let notify_for_manage = notify.clone();

    let builder = tauri::Builder::default()
        .plugin(
            tauri_plugin_window_state::Builder::default()
                .with_state_flags(
                    tauri_plugin_window_state::StateFlags::SIZE
                        | tauri_plugin_window_state::StateFlags::MAXIMIZED,
                )
                .build(),
        )
        .plugin(
            tauri::plugin::Builder::<tauri::Wry>::new("stay-on-page")
                .on_navigation(|_, url| {
                    // Vite lädt beim Entwickeln selbst neu
                    if cfg!(dev) || !PAGE_LOADED.load(Ordering::Relaxed) {
                        return true;
                    }
                    // „Link öffnen“ im Menü der WebView. Unter Windows ist tauri.localhost die App selbst.
                    if url.scheme().starts_with("http") && url.host_str() != Some("tauri.localhost")
                    {
                        let _ = tauri_plugin_opener::open_url(url, None::<&str>);
                    }
                    false
                })
                .build(),
        )
        .plugin(tauri_plugin_opener::init())
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_clipboard_manager::init())
        .plugin(tauri_plugin_autostart::init(
            MacosLauncher::LaunchAgent,
            Some(vec!["--minimized"]),
        ))
        .plugin(tauri_plugin_single_instance::init(|app, args, _cwd| {
            #[cfg(debug_assertions)]
            eprintln!(
                "[SingleInstance] Second instance detected with args: {:?}",
                args
            );
            if let Some(window) = app.get_webview_window("main") {
                restore_window(&window);
            }
        }));

    #[cfg(target_os = "windows")]
    let builder = builder.plugin(tauri_plugin_updater::Builder::new().build());

    builder
        .manage(WebDavState(Mutex::new(None)))
        .manage(DeviceIdState(Mutex::new(None)))
        .manage(TraySettings(Mutex::new(false)))
        .manage(SaveReply::default())
        .manage(SyncLockState(tokio::sync::Mutex::new(())))
        .manage(e2ee_migration::MigrationState::default())
        .manage(scheduler::SyncTrigger(notify_for_manage))
        .register_asynchronous_uri_scheme_protocol("snasset", |ctx, req, responder| {
            let app = ctx.app_handle().clone();
            let raw_path = req.uri().path().trim_start_matches('/').to_string();
            tauri::async_runtime::spawn(async move {
                let name = urlencoding::decode(&raw_path)
                    .map(|c| c.into_owned())
                    .unwrap_or(raw_path);
                let not_found = || {
                    tauri::http::Response::builder()
                        .status(404)
                        .body(Vec::new())
                        .unwrap()
                };
                let Ok(path) = assets::asset_path(&app, &name) else {
                    responder.respond(not_found());
                    return;
                };
                match tokio::fs::read(&path).await {
                    Ok(bytes) => {
                        let ext = std::path::Path::new(&name)
                            .extension()
                            .and_then(|e| e.to_str())
                            .unwrap_or("");
                        let response = tauri::http::Response::builder()
                            .status(200)
                            .header("Content-Type", assets::mime_for_ext(ext))
                            .header("Cache-Control", "max-age=31536000, immutable")
                            .body(bytes)
                            .unwrap();
                        responder.respond(response);
                    }
                    Err(_) => responder.respond(not_found()),
                }
            });
        })
        .setup(move |app| {
            // Einmalige Migration: note_cache → local_store
            local_store::migrate_from_note_cache(app.handle());
            local_store::migrate_to_offline_mode(app.handle());

            // Hintergrund-Sync starten
            scheduler::spawn(app.handle().clone(), notify.clone());

            // Minimize-to-tray und Autostart aus gespeicherten Settings laden
            if let Ok(store) = app.handle().store("settings.json") {
                let minimize = store
                    .get("minimize_to_tray")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false);
                let state = app.state::<TraySettings>();
                *lock_recover(&state.0) = minimize;

                let autostart = store
                    .get("autostart")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false);
                if autostart {
                    let _ = app.autolaunch().enable();
                }
            }

            #[cfg(unix)]
            quit_on_signal(app.handle().clone());

            // Tray-Menü aufbauen
            let show_item = MenuItemBuilder::with_id("show", "Show Window").build(app)?;
            let quit_item = MenuItemBuilder::with_id("quit", "Quit").build(app)?;

            let tray_menu = MenuBuilder::new(app)
                .item(&show_item)
                .separator()
                .item(&quit_item)
                .build()?;

            let icon_bytes = include_bytes!("../icons/tray.png");
            let icon = tauri::image::Image::from_bytes(icon_bytes)
                .expect("failed to load tray icon")
                .to_owned();

            let _tray = TrayIconBuilder::new()
                .icon(icon)
                .menu(&tray_menu)
                .tooltip("Simple Notes Desktop")
                .on_menu_event(|app, event| match event.id().as_ref() {
                    "show" => {
                        if let Some(window) = app.get_webview_window("main") {
                            restore_window(&window);
                        }
                    }
                    "quit" => request_quit(app),
                    _ => {}
                })
                .on_tray_icon_event(|tray, event| {
                    if let tauri::tray::TrayIconEvent::Click {
                        button: tauri::tray::MouseButton::Left,
                        ..
                    } = event
                    {
                        let app = tray.app_handle();
                        if let Some(window) = app.get_webview_window("main") {
                            restore_window(&window);
                        }
                    }
                })
                .build(app)?;

            let window_icon_bytes = include_bytes!("../icons/128x128.png");
            let window_icon = tauri::image::Image::from_bytes(window_icon_bytes)
                .expect("failed to load window icon")
                .to_owned();
            if let Some(window) = app.get_webview_window("main") {
                let _ = window.set_icon(window_icon);

                #[cfg(target_os = "linux")]
                {
                    use gtk::prelude::{GtkWindowExt, WidgetExt};
                    if let Ok(gtk_window) = window.gtk_window() {
                        gtk_window.set_titlebar(Option::<&gtk::Widget>::None);

                        if std::env::var("WAYLAND_DISPLAY").is_ok() {
                            extern "C" {
                                fn gdk_wayland_window_set_application_id(
                                    window: *mut std::ffi::c_void,
                                    application_id: *const std::ffi::c_char,
                                );
                            }

                            if let Some(gdk_win) = gtk_window.window() {
                                use glib::translate::ToGlibPtr;
                                let app_id =
                                    std::ffi::CString::new("simple-notes-desktop").unwrap();
                                let raw: *mut gtk::gdk::ffi::GdkWindow = gdk_win.to_glib_none().0;
                                unsafe {
                                    gdk_wayland_window_set_application_id(
                                        raw as *mut std::ffi::c_void,
                                        app_id.as_ptr(),
                                    );
                                }
                            } else {
                                gtk_window.connect_realize(|w| {
                                    use glib::translate::ToGlibPtr;
                                    if let Some(gdk_win) = w.window() {
                                        let app_id =
                                            std::ffi::CString::new("simple-notes-desktop").unwrap();
                                        let raw: *mut gtk::gdk::ffi::GdkWindow =
                                            gdk_win.to_glib_none().0;
                                        unsafe {
                                            gdk_wayland_window_set_application_id(
                                                raw as *mut std::ffi::c_void,
                                                app_id.as_ptr(),
                                            );
                                        }
                                    }
                                });
                            }
                        }
                    }
                }

                // ponytail: Sicherheitsnetz, falls das Frontend show_main_window nie aufruft
                // (JS-Fehler o.ä.) — sonst bliebe das Fenster (visible: false) für immer versteckt.
                let window_for_timeout = window.clone();
                tauri::async_runtime::spawn(async move {
                    tokio::time::sleep(std::time::Duration::from_secs(3)).await;
                    if let Ok(false) = window_for_timeout.is_visible() {
                        let w = window_for_timeout.clone();
                        let _ = window_for_timeout.run_on_main_thread(move || show_first_time(&w));
                    }
                });
            }

            Ok(())
        })
        .on_window_event(|window, event| {
            if let tauri::WindowEvent::CloseRequested { api, .. } = event {
                let app = window.app_handle();
                let tray_settings = app.state::<TraySettings>();
                let minimize = *lock_recover(&tray_settings.0);

                api.prevent_close();
                if minimize {
                    // Versteckt endet die App oft erst mit der Sitzung, ohne Autosave wäre dann alles weg
                    let _ = app.emit("save-now", false);
                    let _ = window.hide();
                } else {
                    request_quit(app);
                }
            }
        })
        .invoke_handler(tauri::generate_handler![
            note_saved,
            quit,
            connect,
            disconnect,
            test_connection,
            is_connected,
            list_notes,
            get_note,
            save_note,
            create_note,
            delete_note,
            restore_note,
            delete_note_permanent,
            list_trash,
            empty_trash,
            get_credentials,
            save_credentials,
            clear_credentials,
            get_device_id,
            get_settings,
            save_settings,
            get_app_version,
            get_desktop_environment,
            update_tray_setting,
            pin_notes,
            color_notes,
            archive_notes,
            list_archive,
            get_platform,
            check_for_updates,
            install_update,
            list_folders,
            create_folder,
            rename_folder,
            delete_folder,
            set_folder_color,
            set_folder_local_only,
            move_notes,
            sync,
            get_server_version,
            resolve_conflict,
            count_unsynced,
            migrate_to_new_target,
            replace_with_new_target,
            backfill_markdown,
            e2ee_status,
            join_encryption,
            encrypted_notes_left,
            leave_encryption,
            e2ee_check,
            create_recovery_code,
            start_encryption,
            continue_encryption,
            cancel_encryption,
            turn_off_encryption,
            list_activity_log,
            clear_activity_log,
            show_main_window,
            export_to_calendar,
            attach_image,
            get_image_metadata,
            get_asset_data_url,
            copy_image_to_clipboard,
        ])
        .run(tauri::generate_context!())
        .expect("error while running tauri application");
}

#[cfg(test)]
mod tests {
    use super::{content_time, editor_base_outdated, fit_window_size};
    use crate::models::{self, Note, SyncStatus};

    #[test]
    fn test_fit_window_size() {
        // Passt: nichts ändern
        assert_eq!(fit_window_size((1000, 850), (3440, 1400)), None);
        assert_eq!(fit_window_size((800, 600), (800, 600)), None);
        // AppImage-Katalog 800x600: beide Achsen auf 90 %
        assert_eq!(fit_window_size((1000, 850), (800, 600)), Some((720, 540)));
        // 1366x768 mit Panel: nur die Höhe ist zu groß
        assert_eq!(fit_window_size((1000, 850), (1366, 728)), Some((1000, 655)));
        // Gespeicherte Größe vom großen Monitor auf einem Full-HD-Bildschirm
        assert_eq!(
            fit_window_size((2400, 1300), (1920, 1040)),
            Some((1728, 936))
        );
    }

    fn checklist() -> Note {
        let mut note = Note::new_checklist("List".into(), "tauri-test".into());
        note.updated_at = 1_000;
        note.content_updated_at = Some(1_000);
        note.content = "[ ] a".into();
        note.checklist_items = Some(vec![models::ChecklistItem {
            id: "1".into(),
            text: "a".into(),
            order: 0,
            ..Default::default()
        }]);
        note
    }

    #[test]
    fn content_time_ignores_color_and_checklist_fallback() {
        let stored = checklist();
        let mut edited = stored.clone();
        edited.updated_at = 9_000;
        edited.color = Some("#FF0000".into());
        edited.content = String::new(); // Frontend schickt den Fallback-Text nicht mit
        edited.content_updated_at = Some(9_000); // Frontend-Wert zählt nicht
        assert_eq!(content_time(&edited, Some(&stored)), 1_000);
    }

    #[test]
    fn content_time_moves_on_tick_and_for_new_notes() {
        let stored = checklist();
        let mut ticked = stored.clone();
        ticked.updated_at = 9_000;
        ticked.checklist_items.as_mut().unwrap()[0].is_checked = true;
        assert_eq!(content_time(&ticked, Some(&stored)), 9_000);
        assert_eq!(content_time(&ticked, None), 9_000);
    }

    #[test]
    fn editor_base_outdated_only_for_foreign_synced_content() {
        let mut stored = checklist();
        stored.sync_status = SyncStatus::Synced;
        // Editor setzt auf genau dieser Fassung auf und hakt ab → normales Speichern.
        let mut edit = stored.clone();
        edit.checklist_items.as_mut().unwrap()[0].is_checked = true;
        assert!(!editor_base_outdated(&edit, &stored));
        // Sync hat inzwischen eine fremde Fassung geholt (andere Inhaltszeit) → Konflikt.
        let mut downloaded = stored.clone();
        downloaded.content_updated_at = Some(5_000);
        downloaded.title = "Changed elsewhere".into();
        assert!(editor_base_outdated(&edit, &downloaded));
        // Noch nicht hochgeladen (PENDING) → eigene Änderung, kein Konflikt.
        downloaded.sync_status = SyncStatus::Pending;
        assert!(!editor_base_outdated(&edit, &downloaded));
        // Gleicher Inhalt wie der Download → nichts geht verloren.
        downloaded.sync_status = SyncStatus::Synced;
        let mut same = downloaded.clone();
        same.content_updated_at = Some(1_000);
        assert!(!editor_base_outdated(&same, &downloaded));
        // Frontend ohne Basis → kein Urteil.
        edit.content_updated_at = None;
        assert!(!editor_base_outdated(&edit, &downloaded));
    }

    #[test]
    fn indent_counts_as_content() {
        // Android-Parität (Note.contentDiffers): nur die Ebene geändert, Text und Haken gleich.
        let stored = checklist();
        let mut indented = stored.clone();
        indented.updated_at = 9_000;
        let extra = &mut indented.checklist_items.as_mut().unwrap()[0].extra;
        extra.insert("indentationLevel".into(), 1.into());
        assert_eq!(content_time(&indented, Some(&stored)), 9_000);
        // Fehlendes Feld = Ebene 0: das Frontend ergänzt es beim Bearbeiten.
        let extra = &mut indented.checklist_items.as_mut().unwrap()[0].extra;
        extra.insert("indentationLevel".into(), 0.into());
        assert_eq!(content_time(&indented, Some(&stored)), 1_000);
    }

    #[test]
    fn content_time_falls_back_for_stored_note_without_field() {
        let mut stored = checklist();
        stored.content_updated_at = None;
        let mut moved = stored.clone();
        moved.updated_at = 9_000;
        moved.folder_name = Some("Work".into());
        assert_eq!(content_time(&moved, Some(&stored)), 1_000);
    }
}
