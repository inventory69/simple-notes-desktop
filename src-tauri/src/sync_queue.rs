use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Runtime};

use crate::folders::FolderMeta;
use crate::local_store;
use crate::models::SyncStatus;
use crate::store::StoreExt;
use crate::sync_engine::{mark_upload_conflict, SyncSummary};
use crate::webdav::{etags_match, NoteFile, WebDavClient};

const STORE_FILE: &str = "sync_state.json";
const KEY_DELETIONS: &str = "pending_deletions";
const KEY_TOMBSTONES: &str = "pending_folder_tombstones";

/// Eine in der Offline-Queue gespeicherte Löschoperation.
/// `folder` ist der Server-Ordner-Pfad zum Zeitpunkt der Einreihung —
/// wird beim Drain verwendet, ohne ihn neu aufzulösen.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PendingDeletion {
    pub id: String,
    pub folder: Option<String>,
    /// true → nur alte Datei löschen, NICHT ins Lösch-Ledger schreiben (Move-Cleanup).
    #[serde(default)]
    pub is_move: bool,
    /// Beim Aufräumen: die Fassung, die der Upload am neuen Platz ersetzt hat. Steht dort inzwischen
    /// eine andere, hat ein anderes Gerät sie geändert. `None` = unbekannt, dann gilt keine Prüfung.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub etag: Option<String>,
}

// ── Interne Lade-/Speicherfunktionen ────────────────────────────────────────

fn load_deletions(app: &AppHandle<impl Runtime>) -> Vec<PendingDeletion> {
    app.store(STORE_FILE)
        .ok()
        .and_then(|s| s.get(KEY_DELETIONS))
        .and_then(|v| serde_json::from_value(v.clone()).ok())
        .unwrap_or_default()
}

fn save_deletions(app: &AppHandle<impl Runtime>, items: &[PendingDeletion]) {
    if let Ok(store) = app.store(STORE_FILE) {
        store.set(
            KEY_DELETIONS,
            serde_json::to_value(items).unwrap_or_default(),
        );
        let _ = store.save();
    }
}

fn load_tombstones(app: &AppHandle<impl Runtime>) -> Vec<String> {
    app.store(STORE_FILE)
        .ok()
        .and_then(|s| s.get(KEY_TOMBSTONES))
        .and_then(|v| serde_json::from_value(v.clone()).ok())
        .unwrap_or_default()
}

fn save_tombstones(app: &AppHandle<impl Runtime>, names: &[String]) {
    if let Ok(store) = app.store(STORE_FILE) {
        store.set(
            KEY_TOMBSTONES,
            serde_json::to_value(names).unwrap_or_default(),
        );
        let _ = store.save();
    }
}

// ── Öffentliche API ──────────────────────────────────────────────────────────

/// Hängt Notiz-IDs (mit Ordner-Zuordnung) in die Offline-Lösch-Queue ein.
pub fn enqueue_deletions(app: &AppHandle<impl Runtime>, items: &[(String, Option<String>)]) {
    enqueue(app, items.iter().map(entry), false);
}

/// Hängt Move-Cleanup-Einträge in die Queue ein (löscht alte Server-Datei, kein Ledger-Eintrag).
pub fn enqueue_move_deletions(app: &AppHandle<impl Runtime>, items: &[(String, Option<String>)]) {
    enqueue(app, items.iter().map(entry), true);
}

/// Dateien einer Notiz an anderen Plätzen, deren Fassung überholt ist. Gelöscht wird nur genau sie.
pub fn enqueue_outdated_files(app: &AppHandle<impl Runtime>, files: &[NoteFile]) {
    enqueue(app, files.iter().cloned(), true);
}

fn entry((id, folder): &(String, Option<String>)) -> NoteFile {
    NoteFile {
        id: id.clone(),
        folder: folder.clone(),
        etag: None,
    }
}

/// Ein Eintrag je Server-Pfad (Android `PendingServerDeletions.add`): verschoben und dann endgültig
/// gelöscht liegt die Notiz noch an beiden. Die Art gilt für die ganze Notiz, eine echte Löschung
/// gewinnt, sonst käme die Kopie am anderen Pfad mit dem nächsten Sync zurück.
fn enqueue(
    app: &AppHandle<impl Runtime>,
    items: impl ExactSizeIterator<Item = NoteFile>,
    is_move: bool,
) {
    if items.len() == 0 {
        return;
    }
    let mut queue = load_deletions(app);
    for NoteFile { id, folder, etag } in items {
        let is_move = is_move && !queue.iter().any(|d| d.id == id && !d.is_move);
        if !is_move {
            queue
                .iter_mut()
                .filter(|d| d.id == id)
                .for_each(|d| d.is_move = false);
        }
        match queue.iter_mut().find(|d| d.id == id && d.folder == folder) {
            Some(d) => d.etag = etag.or(d.etag.take()),
            None => queue.push(PendingDeletion {
                id,
                folder,
                is_move,
                etag,
            }),
        }
    }
    save_deletions(app, &queue);
}

/// Alle ausstehenden Löschoperationen.
pub fn all_deletions(app: &AppHandle<impl Runtime>) -> Vec<PendingDeletion> {
    load_deletions(app)
}

/// Entfernt erledigte Einträge. Inzwischen geänderte bleiben für den nächsten Lauf.
fn remove_deletions(app: &AppHandle<impl Runtime>, done: &[PendingDeletion]) {
    if done.is_empty() {
        return;
    }
    let mut queue = load_deletions(app);
    queue.retain(|d| !done.contains(d));
    save_deletions(app, &queue);
}

/// Hängt einen Ordner-Tombstone in die Offline-Queue ein.
/// Dedupliziert nach Name (case-insensitiv).
pub fn enqueue_folder_tombstone(app: &AppHandle<impl Runtime>, name: &str) {
    let mut names = load_tombstones(app);
    if !names.iter().any(|n| n.eq_ignore_ascii_case(name)) {
        names.push(name.to_string());
    }
    save_tombstones(app, &names);
}

/// Alle ausstehenden Ordner-Tombstones.
pub fn all_folder_tombstones(app: &AppHandle<impl Runtime>) -> Vec<String> {
    load_tombstones(app)
}

/// Entfernt einen Ordner-Tombstone aus der Queue.
pub fn remove_folder_tombstone(app: &AppHandle<impl Runtime>, name: &str) {
    let names = load_tombstones(app);
    let updated: Vec<_> = names
        .into_iter()
        .filter(|n| !n.eq_ignore_ascii_case(name))
        .collect();
    save_tombstones(app, &updated);
}

/// Entfernt alle Queue-Einträge die zu einem bestimmten Ordner gehören.
/// Wird aufgerufen wenn ein Ordner wieder in den Sync aufgenommen wird
/// (Phase 2 / includeFoldersInSync-Parität mit Android).
pub fn cancel_folder_deletions(app: &AppHandle<impl Runtime>, folder_name: &str) {
    let existing = load_deletions(app);
    let updated: Vec<_> = existing
        .into_iter()
        .filter(|d| {
            !d.folder
                .as_deref()
                .map(|f| f.eq_ignore_ascii_case(folder_name))
                .unwrap_or(false)
        })
        .collect();
    save_deletions(app, &updated);
    remove_folder_tombstone(app, folder_name);
}

/// Gesamte Offline-Queue leeren (ausstehende Löschungen + Ordner-Tombstones). Wird beim Replace
/// aufgerufen: die für das alte Ziel eingereihten Operationen sind für das neue Ziel irrelevant
/// und würden dort sonst fälschlich löschen/tombstonen.
pub fn clear_all(app: &AppHandle<impl Runtime>) {
    if let Ok(store) = app.store(STORE_FILE) {
        store.delete(KEY_DELETIONS);
        store.delete(KEY_TOMBSTONES);
        let _ = store.save();
    }
}

// ── Drain ────────────────────────────────────────────────────────────────────

/// Was mit einem Move-Cleanup passiert, solange die Notiz lokal noch existiert.
#[derive(Debug, PartialEq, Eq)]
enum MoveCleanup {
    /// Notiz liegt wieder im alten Ordner (Zurückschieben): der alte Pfad ist der aktuelle,
    /// Eintrag ohne Request verwerfen — sonst löschte er genau die gültige Datei.
    Drop,
    /// Neuer Pfad noch nicht hochgeladen (Fehler, Konflikt): alte Kopie behalten, sonst liegt
    /// die Notiz nirgends mehr auf dem Server.
    Wait,
    /// Alten Pfad löschen.
    Delete,
}

/// Android-Parität (`processPendingServerDeletions`). Ordnervergleich ohne Groß-/Kleinschreibung
/// wie in `move_notes`. `awaiting_upload` = die Notiz soll noch zum neuen Pfad hoch.
fn move_cleanup(
    entry_folder: Option<&str>,
    note_folder: Option<&str>,
    awaiting_upload: bool,
) -> MoveCleanup {
    let same = match (entry_folder, note_folder) {
        (Some(a), Some(b)) => a.eq_ignore_ascii_case(b),
        (a, b) => a == b,
    };
    if same {
        MoveCleanup::Drop
    } else if awaiting_upload {
        MoveCleanup::Wait
    } else {
        MoveCleanup::Delete
    }
}

/// Liegen im Server-Ordner nur Notizen in der Fassung, die dieses Gerät zuletzt gesehen hat?
/// Das DELETE trifft den ganzen Ordner, also auch Neues und Geändertes von anderen Geräten.
/// Im Zweifel `false`: ein übrig gebliebener Ordner ist harmlos.
async fn only_known_notes(
    client: &WebDavClient,
    app: &AppHandle<impl Runtime>,
    folder: &str,
) -> bool {
    let known = crate::sync_engine::load_bases(app).etags;
    match client.list_note_etags(Some(folder)).await {
        Ok(listed) => listed
            .iter()
            .all(|(id, etag)| etags_match(known.get(id).map(String::as_str), Some(etag))),
        Err(_) => false,
    }
}

/// Führt ausstehende Löschungen aus und schreibt erfolgreich gelöschte IDs ins Lösch-Ledger. Läuft am
/// Anfang des Syncs (sonst käme Gelöschtes wieder herunter) und nach dem Hochladen, damit die alte
/// Datei einer verschobenen Notiz nicht bis zum nächsten Sync liegen bleibt: Ein anderes Gerät schriebe
/// seine Änderung noch hinein.
/// Port von Android's `processPendingServerDeletions`.
pub async fn drain_deletions(
    client: &WebDavClient,
    app: &AppHandle<impl Runtime>,
    device_id: &str,
    retention_ms: i64,
    summary: &mut SyncSummary,
) {
    let deletions = all_deletions(app);
    if !deletions.is_empty() {
        let now = chrono::Utc::now().timestamp_millis();
        let mut purged: Vec<PendingDeletion> = Vec::new(); // echte Löschungen → ins Ledger
        let mut done: Vec<PendingDeletion> = Vec::new(); // nur ein Pfad aufgeräumt → kein Ledger

        for d in deletions {
            let local = local_store::get_note(app, &d.id);
            // Local-only-Ordner laden nie hoch — dort darf die alte Kopie sofort weg.
            let local_only = local
                .as_ref()
                .is_some_and(|n| local_store::is_local_only(app, n.folder_name.as_deref()));
            if d.is_move {
                // Lokal vorhanden, aber unlesbar: nicht gelöscht, also auch auf dem Server lassen.
                if local.is_none() && local_store::has_note(app, &d.id) {
                    continue;
                }
                if let Some(local) = &local {
                    // Verschlüsselt liegt die Notiz vor und nach dem Verschieben in derselben Datei:
                    // ein DELETE träfe die gültige Fassung (E2EE-Plan, Gefahr 5).
                    if client.encrypted() && !local_only {
                        done.push(d);
                        continue;
                    }
                    let awaiting_upload = local.sync_status != SyncStatus::Synced && !local_only;
                    match move_cleanup(
                        d.folder.as_deref(),
                        local.folder_name.as_deref(),
                        awaiting_upload,
                    ) {
                        MoveCleanup::Drop => {
                            done.push(d);
                            continue;
                        }
                        MoveCleanup::Wait => continue,
                        MoveCleanup::Delete => {}
                    }
                    // In einem nur-lokalen Ordner gibt es keine Fassung, mit der sie kollidieren kann:
                    // andere Geräte legen ihre in den Papierkorb.
                    if let Some(known) = d.etag.as_deref().filter(|_| !local_only) {
                        // ponytail: zwischen Nachsehen und DELETE bleiben Millisekunden, `If-Match`
                        // schlösse sie nur auf Servern, die es dort auswerten.
                        match client.note_etag(&d.id, d.folder.as_deref()).await {
                            Ok(Some(now)) if etags_match(Some(&now), Some(known)) => {}
                            Ok(Some(_)) => {
                                mark_upload_conflict(app, local, summary, "moved_and_edited");
                                continue;
                            }
                            Ok(None) => {
                                done.push(d);
                                continue;
                            }
                            Err(e) => {
                                eprintln!("[drain_deletions] {} nicht geprüft: {}", d.id, e);
                                continue;
                            }
                        }
                    }
                }
            }
            match client
                .delete_note_by_id_folder(&d.id, d.folder.as_deref())
                .await
            {
                // Lebt die Notiz hier in einem nur-lokalen Ordner weiter, ist sie nicht gelöscht: im
                // Ledger tilgten andere Geräte sie endgültig, so kommt sie dort in den Papierkorb.
                Ok(()) if d.is_move || local_only => done.push(d),
                Ok(()) => purged.push(d),
                Err(e) => eprintln!(
                    "[drain_deletions] delete {} fehlgeschlagen, bleibt in Queue: {}",
                    d.id, e
                ),
            }
        }

        if !purged.is_empty() {
            let ids: Vec<String> = purged.iter().map(|d| d.id.clone()).collect();
            if let Err(e) = client
                .append_deletions(&ids, device_id, now, retention_ms)
                .await
            {
                // Ohne Ledger-Eintrag wüssten andere Geräte nicht, dass gelöscht werden sollte.
                // In der Queue lassen, das DELETE darf beim nächsten Lauf ins Leere gehen.
                eprintln!("[drain_deletions] Ledger nicht geschrieben: {}", e);
                purged.clear();
            }
        }
        done.append(&mut purged);
        remove_deletions(app, &done);
    }
}

/// Führt ausstehende Ordner-Tombstones aus.
pub async fn drain_folder_tombstones(client: &WebDavClient, app: &AppHandle<impl Runtime>) {
    for name in all_folder_tombstones(app) {
        let now = chrono::Utc::now().timestamp_millis();
        let name_c = name.clone();
        match client
            .write_folders_meta_merged(move |mut existing| {
                if let Some(pos) = existing
                    .iter()
                    .position(|m| m.name.eq_ignore_ascii_case(&name_c))
                {
                    existing[pos].deleted = true;
                    existing[pos].updated_at = now;
                } else {
                    existing.push(FolderMeta {
                        name: name_c.clone(),
                        color: None,
                        updated_at: now,
                        deleted: true,
                        local_only: false,
                    });
                }
                existing
            })
            .await
        {
            Ok(_) => {
                remove_folder_tombstone(app, &name);
                if !client.encrypted() && only_known_notes(client, app, &name).await {
                    client.delete_folder_dirs(&name).await;
                }
            }
            Err(e) => eprintln!(
                "[drain_folder_tombstones] tombstone '{}' fehlgeschlagen: {}",
                name, e
            ),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_move_cleanup_decisions() {
        // Zurück im alten Ordner (auch Root, auch andere Schreibweise) → verwerfen.
        assert_eq!(
            move_cleanup(Some("Work"), Some("work"), true),
            MoveCleanup::Drop
        );
        assert_eq!(move_cleanup(None, None, false), MoveCleanup::Drop);
        // Neuer Pfad noch nicht oben → warten.
        assert_eq!(move_cleanup(Some("Work"), None, true), MoveCleanup::Wait);
        assert_eq!(move_cleanup(None, Some("New"), true), MoveCleanup::Wait);
        // Am neuen Pfad gesynct (oder local-only) → alten Pfad löschen.
        assert_eq!(
            move_cleanup(Some("Work"), Some("New"), false),
            MoveCleanup::Delete
        );
    }

    #[test]
    fn test_pending_deletion_serde() {
        let item = PendingDeletion {
            id: "abc-123".to_string(),
            folder: Some("Work".to_string()),
            is_move: false,
            etag: None,
        };
        let json = serde_json::to_string(&item).unwrap();
        let restored: PendingDeletion = serde_json::from_str(&json).unwrap();
        assert_eq!(restored.id, "abc-123");
        assert_eq!(restored.folder.as_deref(), Some("Work"));
        assert!(!restored.is_move);
    }

    #[test]
    fn test_pending_deletion_root_folder() {
        let item = PendingDeletion {
            id: "def-456".to_string(),
            folder: None,
            is_move: false,
            etag: None,
        };
        let json = serde_json::to_string(&item).unwrap();
        let restored: PendingDeletion = serde_json::from_str(&json).unwrap();
        assert_eq!(restored.folder, None);
    }

    #[test]
    fn test_pending_deletion_is_move_default() {
        // Alte JSON-Einträge ohne is_move-Feld müssen als false deserialisiert werden
        let json = r#"{"id":"x","folder":null}"#;
        let item: PendingDeletion = serde_json::from_str(json).unwrap();
        assert!(!item.is_move);
    }
}
