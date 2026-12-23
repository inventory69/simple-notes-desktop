//! Schreiben der gemeinsamen Löschliste (`deletions.json`), ohne Einträge anderer Geräte zu verlieren.
//!
//! Reißt ein Upload ab, lässt hacdias/webdav bis v6.0.0 nur einen Anfang der Datei liegen. Anders als bei den
//! Ordnern hat dann kein anderes Gerät alle Einträge. Deshalb merkt sich jedes, was es geschickt hat, bis der
//! Server es bestätigt (gleiche Regel wie Android):
//!
//! - Liegt dort ein Anfang davon, geht dasselbe noch einmal hoch.
//! - Ist die Liste lesbar, kommen Einträge dazu, die ihr fehlen. Im Klartext fangen die Listen aller Geräte
//!   gleich an, ein anderes kann den Rest also für seinen gehalten und ersetzt haben. Nur wessen Datei wieder auf
//!   dem Server liegt, der ist nicht mehr gelöscht.
//! - Jeder andere Rest bleibt liegen, bis das Gerät wiederkommt, von dem er stammt. Nach der Aufbewahrungsfrist
//!   ist darin alles abgelaufen, dann beginnt die Liste neu. Sonst könnte nach dem Verlust des Geräts nie mehr
//!   jemand einem verschlüsselten Ordner beitreten.

use std::collections::HashSet;
use std::sync::LazyLock;

use base64::{engine::general_purpose::STANDARD, Engine};
use regex::Regex;
use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Runtime};

use crate::error::{AppError, Result};
use crate::models::DeletionLedger;
use crate::store::StoreExt;
use crate::webdav::{incomplete, merge_deletion, parse_deletions, File, Shared, WebDavClient};

const STORE_FILE: &str = "sync_state.json";
const KEY_SENT: &str = "deletions_sent";

/// Was zuletzt an den Server ging und noch nicht bestätigt ist.
#[derive(Serialize, Deserialize)]
struct Sent {
    url: String,
    /// Genau die Bytes, Base64. Verschlüsselt ist jeder Upload anders.
    body: String,
}

/// Das Gemerkte für dieses Ziel. Passt der Schlüssel nicht mehr, gehört es zu einem früheren Ordner dort.
fn sent(client: &WebDavClient, app: &AppHandle<impl Runtime>) -> Option<(Vec<u8>, DeletionLedger)> {
    let value = app.store(STORE_FILE).ok()?.get(KEY_SENT)?;
    let sent: Sent = serde_json::from_value(value).ok()?;
    if sent.url != client.deletions_file_url() {
        return None;
    }
    let body = STANDARD.decode(sent.body).ok()?;
    let ledger = client.open_deletions(body.clone()).ok()?;
    Some((body, ledger))
}

/// Vor dem PUT auf die Platte, die App kann mittendrin enden. Scheitert das, darf es kein PUT geben.
fn remember(client: &WebDavClient, app: &AppHandle<impl Runtime>, body: &[u8]) -> Result<()> {
    let store = app.store(STORE_FILE)?;
    let sent = Sent {
        url: client.deletions_file_url(),
        body: STANDARD.encode(body),
    };
    store.set(KEY_SENT, serde_json::json!(sent));
    store.save()
}

fn forget(app: &AppHandle<impl Runtime>) {
    if let Ok(store) = app.store(STORE_FILE) {
        if store.get(KEY_SENT).is_some() {
            store.delete(KEY_SENT);
            let _ = store.save();
        }
    }
}

/// Steht im Rest einer Klartext-Liste noch, dass sie ein neueres Format hat? Die ersetzt niemand.
fn names_newer_version(rest: &[u8]) -> bool {
    static VERSION: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r#""version"\s*:\s*([2-9]|1\d)"#).expect("version pattern is valid")
    });
    VERSION.is_match(&String::from_utf8_lossy(rest))
}

/// Liste lesen, `change` anwenden, zurückschreiben.
async fn update(
    client: &WebDavClient,
    app: &AppHandle<impl Runtime>,
    retention_ms: i64,
    change: impl Fn(&mut DeletionLedger),
) -> Result<()> {
    // Nur einmal gelesen: Was der Server gleich mit 412 ablehnt, kam nie an und zählt nicht dazu.
    let sent = sent(client, app);
    // Das DELETE läuft immer vor dem Eintrag. Liegt die Datei trotzdem da, hat sie jemand neu hochgeladen.
    let alive: HashSet<String> = match &sent {
        Some(_) => {
            let listing = client.list_notes_with_folders().await?;
            if !listing.failed.is_empty() {
                let failed = &listing.failed;
                return Err(AppError::WebDav(format!("Ordner fehlen: {failed:?}")));
            }
            listing.files.into_iter().map(|f| f.id).collect()
        }
        None => HashSet::new(),
    };
    // Höchstens zwei Runden: erst den eigenen Rest ersetzen, dann ändern. Dasselbe noch einmal zu schicken
    // hält den Beweis gültig, auch wenn es wieder abreißt.
    for _ in 0..2 {
        let mut repeated = false;
        let write = client.update_shared(&File::Deletions, parse_deletions, |found| {
            let now = chrono::Utc::now().timestamp_millis();
            repeated = false;
            let before = match found {
                Shared::Found(ledger) => Some(ledger),
                Shared::Missing => None,
                Shared::Cut { body, modified, .. } => match &sent {
                    Some((whole, _)) if whole.starts_with(&body) => {
                        repeated = true;
                        return Ok(Some(whole.clone()));
                    }
                    _ if modified.is_some_and(|at| now - at > retention_ms)
                        && !names_newer_version(&body) =>
                    {
                        None
                    }
                    _ => return Err(incomplete("deletions.json")),
                },
            };
            let mut ledger = before.clone().unwrap_or_default();
            for r in sent.iter().flat_map(|(_, sent)| &sent.deleted_notes) {
                if alive.contains(&r.id) {
                    ledger.deleted_notes.retain(|known| known.id != r.id);
                } else {
                    ledger = merge_deletion(ledger, &r.id, &r.device_id, r.deleted_at, i64::MAX);
                }
            }
            change(&mut ledger);
            ledger
                .deleted_notes
                .retain(|r| now - r.deleted_at <= retention_ms);
            // Android liest die Datei streng und bricht bei einer anderen Version ab. Ältere Desktops
            // haben 0 geschrieben, wenn es noch keine Datei gab.
            ledger.version = 1;
            if before.as_ref() == Some(&ledger) {
                return Ok(None);
            }
            let body = client.deletions_body(&ledger)?;
            remember(client, app, &body)?;
            Ok(Some(body))
        });
        write.await?;
        if !repeated {
            forget(app);
            return Ok(());
        }
        eprintln!("[ledger] deletions.json war nur halb angekommen, noch einmal geschickt");
    }
    Err(incomplete("deletions.json"))
}

/// Vor allem anderen klären, was von einem abgebrochenen Upload übrig ist: Die anderen Geräte warten darauf,
/// auch wenn hier nichts mehr zu löschen ist.
pub async fn settle(client: &WebDavClient, app: &AppHandle<impl Runtime>, retention_ms: i64) {
    if sent(client, app).is_none() {
        return;
    }
    if let Err(e) = update(client, app, retention_ms, |_| {}).await {
        eprintln!("[ledger] abgebrochener Upload nicht geklärt: {e}");
    }
}

/// Endgültig gelöschte Notizen eintragen, alle in einem Durchgang.
pub async fn append(
    client: &WebDavClient,
    app: &AppHandle<impl Runtime>,
    ids: &[String],
    device_id: &str,
    now: i64,
    retention_ms: i64,
) -> Result<()> {
    update(client, app, retention_ms, |ledger| {
        for id in ids {
            let before = std::mem::take(ledger);
            *ledger = merge_deletion(before, id, device_id, now, retention_ms);
        }
    })
    .await
}

/// Wieder hochgeladene Notizen austragen, damit sie nicht als gelöscht gelten. Best-effort.
pub async fn remove(
    client: &WebDavClient,
    app: &AppHandle<impl Runtime>,
    ids: &[String],
    retention_ms: i64,
) {
    let remove = |ledger: &mut DeletionLedger| {
        ledger.deleted_notes.retain(|r| !ids.contains(&r.id));
    };
    if let Err(e) = update(client, app, retention_ms, remove).await {
        eprintln!("[ledger] Einträge nicht entfernt: {e}");
    }
}
