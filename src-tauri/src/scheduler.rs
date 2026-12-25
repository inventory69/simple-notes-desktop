use crate::error::Result;
use crate::store::StoreExt;
use crate::sync_engine::{self, SyncSummary};
use crate::{e2ee_migration, webdav::WebDavClient};
use serde::Serialize;
use std::sync::Arc;
use std::time::Duration;
use tauri::{AppHandle, Manager, Runtime};
use tokio::sync::Notify;

pub struct SyncTrigger(pub Arc<Notify>);

const DEBOUNCE: Duration = Duration::from_secs(5);
const PERIODIC: Duration = Duration::from_secs(300);

/// Von jedem Mutations-Command aufgerufen. Nicht blockierend.
pub fn trigger_sync(app: &AppHandle<impl Runtime>) {
    if let Some(t) = app.try_state::<SyncTrigger>() {
        t.0.notify_one();
    }
}

/// Im setup() einmal gestartet.
pub fn spawn(app: AppHandle, notify: Arc<Notify>) {
    tauri::async_runtime::spawn(async move {
        loop {
            tokio::select! {
                _ = notify.notified() => {
                    // Debounce: kurz warten damit aufeinanderfolgende Edits gebündelt werden
                    tokio::time::sleep(DEBOUNCE).await;
                }
                _ = tokio::time::sleep(PERIODIC) => {}
            }
            run_once(&app).await;
        }
    });
}

/// Im Hintergrund: nach einer Änderung, alle fünf Minuten und nach dem Verbinden.
pub async fn run_once(app: &AppHandle<impl Runtime>) {
    if let Ok(SyncOutcome::Busy) = run(app, false).await {
        // Trigger erneut scharf schalten, damit dieser Lauf nicht verloren geht und nach dem Debounce
        // erneut versucht wird (sonst erst beim nächsten Periodic-Tick). Begrenzt durch die Sync-Dauer.
        trigger_sync(app);
    }
}

/// Wie ein Lauf ausging, wenn er nicht scheiterte.
#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum SyncOutcome {
    Done,
    /// Es läuft schon einer, das Ende meldet er mit `notes-synced`.
    Busy,
    /// Offline-Modus oder nicht verbunden, es ging keine Anfrage hinaus.
    Offline,
}

/// Ein Lauf: erst die Verschlüsselung ein- oder ausschalten, falls das ansteht, dann der normale Sync. Der holt
/// gleich nach, was währenddessen getippt wurde. `replace_leftover` wie in
/// [`crate::e2ee_migration::Confirmed`]. Diese Antwort wartet auf einen laufenden Sync, sonst ginge sie verloren.
pub async fn run(app: &AppHandle<impl Runtime>, replace_leftover: bool) -> Result<SyncOutcome> {
    let lock = app.state::<crate::SyncLockState>();
    let _guard = match lock.0.try_lock() {
        Ok(guard) => guard,
        Err(_) if replace_leftover => lock.0.lock().await,
        Err(_) => return Ok(SyncOutcome::Busy),
    };
    let Some(client) = online_client(app) else {
        return Ok(SyncOutcome::Offline);
    };
    let device_id = crate::get_or_create_device_id(app, &app.state())?;
    e2ee_migration::run_off(app, &client).await;
    if is_offline(app) {
        return Ok(SyncOutcome::Offline);
    }
    let summary = match e2ee_migration::run(app, replace_leftover).await {
        Ok(()) => sync_engine::run_sync(&client, app, &device_id, crate::TRASH_RETENTION_MS).await,
        Err(e) => SyncSummary {
            gate_error: Some(e),
            ..Default::default()
        },
    };
    summary.emit(app);
    // Sonst meldete der Sync-Knopf grün „synchronisiert", obwohl nichts passiert ist.
    let error = summary.gate_error.or(summary.upload_error);
    error.map_or(Ok(SyncOutcome::Done), Err)
}

/// Der verbundene Client, `None` im Offline-Modus: Dann geht nichts an den Server.
pub fn online_client(app: &AppHandle<impl Runtime>) -> Option<WebDavClient> {
    if is_offline(app) {
        return None;
    }
    crate::lock_recover(&app.state::<crate::WebDavState>().0).clone()
}

pub fn is_offline(app: &AppHandle<impl Runtime>) -> bool {
    app.store("settings.json")
        .ok()
        .and_then(|s| s.get("offline_mode"))
        .and_then(|v| v.as_bool())
        .unwrap_or(true) // Default: offline (kein Hintergrund-Sync ohne explizite Einstellung)
}
