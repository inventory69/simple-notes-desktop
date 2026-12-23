//! E2EE-Zustand des Sync-Ziels: gespeicherter Masterkey plus Marker auf dem Server. Dazu der Wechsel:
//! einem verschlüsselten Ordner beitreten und zurück auf Klartext, wenn anderswo ausgeschaltet wurde.
//! Gegenstück zu Androids `E2eeKeyStore`, `E2eeState`, `E2eeGate.state` und `E2eeSwitch`. Das Format
//! selbst steht in `crypto.rs`, das Ein- und Ausschalten in `e2ee_migration.rs`.

use crate::crypto::{CryptoError, Marker};
use crate::e2ee_migration::Progress;
use crate::error::{AppError, Result};
use crate::folders::same_name;
use crate::models::{DeletionLedger, DeletionRecord, Note, SyncStatus};
use crate::store::{remove_if_present, replace_file};
use crate::webdav::{etags_match, NoteFile, WebDavClient};
use crate::{e2ee_migration, local_store, sync_engine, sync_queue};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::io::ErrorKind;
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
/// Eine unlesbare Datei ist ein Fehler, nicht „kein Schlüssel".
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

pub fn save_key(app: &AppHandle<impl Runtime>, target: &str, key: &[u8]) -> Result<()> {
    let json = serde_json::to_vec(&StoredKey {
        target: target.to_string(),
        key: hex::encode(key),
    })
    .map_err(storage)?;
    replace_file(&key_path(app)?, &json, true).map_err(storage)
}

/// Schlüssel für `target` löschen, der eines anderen Ziels bleibt. Die `.tmp` eines abgebrochenen
/// Schreibens liest niemand, sie geht immer, auch ohne Schlüsseldatei. Zuerst: scheitert es, bleibt der
/// Schlüssel und mit ihm die Sperre, und der Nutzer versucht es erneut.
fn delete_key(app: &AppHandle<impl Runtime>, target: &str) -> Result<()> {
    let path = key_path(app)?;
    let mut files = vec![path.with_extension("tmp")];
    if !matches!(load_key(app, target), Ok(None)) {
        files.push(path);
    }
    for file in files {
        remove_if_present(&file).map_err(storage)?;
    }
    Ok(())
}

/// Marker lesen. Beschädigt: wie gesperrt, erst das andere Gerät kann ihn ersetzen.
fn parse_marker(json: &str) -> Result<Marker> {
    Marker::parse(json).map_err(|e| {
        eprintln!("[e2ee] marker refused: {e}");
        match e {
            CryptoError::NewerVersion(_) => AppError::E2eeNewerVersion,
            CryptoError::Invalid(_) => AppError::E2eeBlocked,
        }
    })
}

/// Darf dieses Gerät das Ziel anfassen, und wie? Ein GET auf den Marker, keine Schlüsselableitung.
///
/// Kein Marker und hier nie verschlüsselt: Klartext wie bisher. Marker mit passendem Schlüssel:
/// Client für das verschlüsselte Layout. Sonst ein Fehler mit [`AppError::e2ee_why`], Prüffehler
/// kommen unverändert. Mit offenem Auftrag nie, auch nicht für ein anderes Ziel, und ohne Request.
pub async fn open_target(
    client: &WebDavClient,
    app: &AppHandle<impl Runtime>,
) -> Result<WebDavClient> {
    e2ee_migration::ensure_none(app)?;
    let url = client.e2ee_marker_url();
    // Eine unlesbare Schlüsseldatei heißt: hier wurde verschlüsselt. Mit Marker hilft die Passphrase.
    let (key, had_key) = match load_key(app, &url) {
        Ok(key) => (key.clone(), key.is_some()),
        Err(e) => {
            eprintln!("[e2ee] {e}");
            (None, true)
        }
    };
    let Some(marker) = client.fetch_e2ee_marker().await? else {
        // Nie still zurück auf Klartext, sonst reichte dem Serverbetreiber ein DELETE.
        return if had_key || sync_engine::encrypts(app, &url) {
            Err(AppError::E2eeMarkerGone)
        } else {
            Ok(client.clone())
        };
    };
    let marker = parse_marker(&marker)?;
    let key = key.ok_or(AppError::E2eeBlocked)?;
    // Passt nicht mehr: auf einem anderen Gerät neu eingerichtet.
    marker.verify(&key).map_err(|e| {
        eprintln!("[e2ee] stored key does not open the marker: {e}");
        AppError::E2eeBlocked
    })?;
    Ok(client.with_key(key))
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
        Err(e) if e.e2ee_why().is_some() => Ok(()),
        Err(e) => Err(e),
    }
}

// ── Wechsel zwischen Klartext und Verschlüsselung ───────────────────────────
//
// Erst nur lesen, dann nur lokal schreiben, der Schlüssel zuletzt: er ist der Schalter. Bricht es
// vorher ab, bleibt das Gerät gesperrt, und ein neuer Versuch kommt zum selben Ergebnis. Läuft unter
// `SyncLockState`.

/// Ein verschlüsseltes Ziel, zu dem die Eingabe passt. Auf dem Gerät steht davon noch nichts.
pub struct Unlocked {
    target: WebDavClient,
    key: Vec<u8>,
    ledger: DeletionLedger,
}

/// Per Passphrase oder Recovery-Code entsperren, ohne etwas zu schreiben. `None`: Inzwischen ist die
/// Verschlüsselung aus.
pub async fn unlock(client: &WebDavClient, secret: String) -> Result<Option<Unlocked>> {
    let Some(marker) = client.fetch_e2ee_marker().await? else {
        return Ok(None);
    };
    let marker = parse_marker(&marker)?;
    let key = tokio::task::spawn_blocking(move || marker.unlock_with(&secret))
        .await
        .map_err(storage)?
        .map_err(|_| AppError::E2eeWrongSecret)?;

    let target = client.with_key(key.clone());
    let ledger = target.read_deletions_strict().await?;
    let ledger = ledger.ok_or(AppError::E2eeNotReady)?;
    Ok(Some(Unlocked {
        target,
        key,
        ledger,
    }))
}

impl Unlocked {
    /// Ab jetzt verschlüsselt, `bases` ist der gemeinsame Stand mit dem Ziel. Der Schlüssel zuletzt.
    pub fn adopt(self, app: &AppHandle<impl Runtime>, bases: &sync_engine::Bases) -> Result<()> {
        let url = self.target.e2ee_marker_url();
        sync_engine::switch_target(app, bases, Some(&url))?;
        save_key(app, &url, &self.key)?;
        sync_engine::record_e2ee_gate(app, &url, None);
        Ok(())
    }
}

/// Einem verschlüsselten Ordner beitreten (Android `E2eeSwitch.join`): entsperren und je Notiz
/// abgleichen. Alles hochzuladen überschriebe das andere Gerät. Danach ein normaler Sync. Auch nach
/// einem neuen Schlüssel oder verlorener Schlüsseldatei.
pub async fn join(
    client: &WebDavClient,
    app: &AppHandle<impl Runtime>,
    secret: String,
) -> Result<()> {
    e2ee_migration::ensure_none(app)?;
    let Some(unlocked) = unlock(client, secret).await? else {
        return Ok(()); // Der nächste Sync sieht es selbst.
    };
    enter(client, app, unlocked, HashMap::new()).await
}

/// Abschluss des Einschaltens: dem eigenen Ordner beitreten, mit dem Schlüssel aus dem Auftrag.
/// `copied`: je Notiz der Hash des Textes, den dieses Gerät dorthin kopiert hat.
pub async fn enter_own(
    client: &WebDavClient,
    app: &AppHandle<impl Runtime>,
    key: &[u8],
    ledger: DeletionLedger,
    copied: HashMap<String, String>,
) -> Result<()> {
    let unlocked = Unlocked {
        target: client.with_key(key.to_vec()),
        key: key.to_vec(),
        ledger,
    };
    enter(client, app, unlocked, copied).await
}

async fn enter(
    client: &WebDavClient,
    app: &AppHandle<impl Runtime>,
    unlocked: Unlocked,
    copied: HashMap<String, String>,
) -> Result<()> {
    let copies = read_all(&unlocked.target).await?;
    if !copies.unreadable.is_empty() {
        let mut ids: Vec<String> = copies.unreadable.into_iter().collect();
        ids.sort_unstable();
        return Err(AppError::E2eeUnreadable(ids.join(", ")));
    }
    let mut bases = shared_bases(app, Some(client), &copies).await?;
    // Jünger als der letzte Sync, sonst wäre eine Änderung nach dem Kopieren ein Konflikt mit sich selbst.
    // Beim zweiten Versuch nach `switch_target` ist es umgekehrt.
    if !sync_engine::encrypts(app, &client.e2ee_marker_url()) {
        bases.texts.extend(copied);
    }

    let (bases, _) = reconcile(app, bases, &copies, &unlocked.ledger, false)?;
    unlocked.adopt(app, &bases)
}

/// Zurück auf Klartext, nachdem der Nutzer bestätigt hat, dass anderswo ausgeschaltet wurde. Derselbe
/// Abgleich gegen `{sync_folder}/`: ein gewöhnlicher Sync hielte alten Klartext für die gültige
/// Fassung, falls nur jemand `e2ee.json` gelöscht hat. Den Markdown-Spiegel trägt der nächste Sync nach.
pub async fn leave(
    client: &WebDavClient,
    app: &AppHandle<impl Runtime>,
    write_markdown: bool,
) -> Result<()> {
    e2ee_migration::ensure_none(app)?;
    if client.fetch_e2ee_marker().await?.is_some() {
        return Err(AppError::E2eeStillOn);
    }
    // Ausschalten schreibt den Klartext neu und löscht den verschlüsselten Ordner. Gibt es den noch, ist
    // nur der Marker weg, und in `{sync_folder}/` liegt der Stand von vor der Verschlüsselung.
    let outdated = client.encrypted_notes_left().await?;
    client.ensure_directories(write_markdown).await?;
    let mut ledger = client.read_deletions_strict().await?.unwrap_or_default();
    let mut copies = read_all(client).await?;
    let bases = shared_bases(app, None, &copies).await?;
    // Verschlüsselt endgültig Gelöschtes zählt nicht als Fassung im Ziel.
    let mut purged = Vec::new();
    if outdated {
        for record in purged_while_encrypted(client, app, &copies).await? {
            purged.push((record.id.clone(), copies.notes.remove(&record.id)));
            ledger.deleted_notes.push(record);
        }
    }

    let (mut bases, moved) = reconcile(app, bases, &copies, &ledger, outdated)?;
    // Genau diese Fassungen sind der alte Klartext. Schreibt dort noch jemand, bleibt es.
    for (note, etag) in purged.iter().filter_map(|(_, copy)| copy.as_ref()) {
        bases.set(note, etag.clone());
    }
    let orders: Vec<(String, Option<String>)> = purged
        .into_iter()
        .map(|(id, copy)| (id, copy.and_then(|(n, _)| n.folder_name)))
        .collect();
    // Anders als verschlüsselt ist ein anderer Ordner hier eine andere Datei.
    sync_queue::enqueue_move_deletions(app, &moved);
    // Der nächste Sync löscht den alten Klartext und trägt die Notizen in die Löschliste ein.
    sync_queue::enqueue_deletions(app, &orders);
    sync_engine::switch_target(app, &bases, None)?;
    // Mit einer lebenden Notiz gälte der Auftrag als überholt.
    for (id, _) in &orders {
        if local_store::get_note(app, id).is_some_and(|n| n.sync_status == SyncStatus::Synced) {
            local_store::remove_note(app, id);
        }
    }
    let url = client.e2ee_marker_url();
    delete_key(app, &url)?;
    if write_markdown {
        local_store::queue_upload(app, |status| status == SyncStatus::Synced)?;
    }
    sync_engine::record_e2ee_gate(app, &url, None);
    Ok(())
}

/// Verschlüsselt endgültig gelöscht, aber hier oder im alten Klartext noch da. Das weiß nur die
/// verschlüsselte Löschliste, lesbar, solange der Schlüssel noch da ist. Sonst käme es zurück
/// (Android übernimmt sie beim Ausschalten ebenso, `restorePlain`). Danach geändert gilt nicht.
async fn purged_while_encrypted(
    client: &WebDavClient,
    app: &AppHandle<impl Runtime>,
    copies: &Copies,
) -> Result<Vec<DeletionRecord>> {
    let Ok(Some(key)) = load_key(app, &client.e2ee_marker_url()) else {
        return Ok(Vec::new());
    };
    let encrypted = client.with_key(key);
    let ledger = match encrypted.read_deletions_strict().await {
        Ok(ledger) => ledger.unwrap_or_default(),
        // Ein kaputtes Ledger darf das Zurück auf Klartext nicht für immer sperren.
        Err(e @ (AppError::Crypto(_) | AppError::ParseError(_))) => {
            eprintln!("[e2ee] encrypted deletions.json: {e}");
            return Ok(Vec::new());
        }
        Err(e) => return Err(e),
    };
    // Android lässt den Eintrag stehen, wenn es eine gelöschte Notiz wieder hochlädt. Liegt ihre
    // verschlüsselte Datei noch da, lebt sie.
    let files = list_all(&encrypted).await?;
    let alive: HashSet<String> = files.into_iter().map(|f| f.id).collect();
    let purged = ledger.deleted_notes.into_iter().filter(|r| {
        let local = local_store::get_note(app, &r.id);
        let copy = copies.notes.get(&r.id).map(|(n, _)| n);
        let kept = local
            .as_ref()
            .is_some_and(|n| n.sync_status != SyncStatus::Synced || n.updated_at > r.deleted_at)
            || copy.is_some_and(|n| n.updated_at > r.deleted_at);
        (local.is_some() || copy.is_some()) && !kept && !alive.contains(&r.id)
    });
    Ok(purged.collect())
}

/// Alle Notizen im Ziel.
struct Copies {
    /// ID → Notiz und ETag.
    notes: HashMap<String, (Note, Option<String>)>,
    /// Da, aber nicht zu entschlüsseln oder kein gültiges JSON.
    unreadable: HashSet<String>,
}

/// Jeder Netz- oder Serverfehler bricht ab, bevor etwas geschrieben ist.
async fn read_all(target: &WebDavClient) -> Result<Copies> {
    let mut copies = Copies {
        notes: HashMap::new(),
        unreadable: HashSet::new(),
    };
    for NoteFile { id, folder, .. } in list_all(target).await? {
        match target.get_note_with_etag(&id, folder.as_deref()).await {
            // Halb verschoben liegt sie an zwei Plätzen, dann gilt die neuere.
            Ok((note, etag)) => {
                let known = copies.notes.get(&id);
                if known.is_none_or(|(n, _)| n.updated_at <= note.updated_at) {
                    copies.notes.insert(id, (note, etag));
                }
            }
            Err(AppError::Crypto(_) | AppError::ParseError(_)) => {
                copies.unreadable.insert(id);
            }
            Err(e) => return Err(e),
        }
    }
    Ok(copies)
}

async fn list_all(target: &WebDavClient) -> Result<Vec<NoteFile>> {
    let listing = target.list_notes_with_folders().await?;
    if !listing.failed.is_empty() {
        return Err(AppError::WebDav("Folder listing is incomplete".to_string()));
    }
    Ok(listing.files)
}

/// Gemeinsamer Stand, ergänzt um Texte, die er noch nicht kennt, weil der Desktop beim Update auf diese
/// Version schon gesperrt war. Eine Notiz ohne offene Änderung ist selbst der gemeinsame Stand.
/// Für eine geänderte zählt beim Beitritt die alte Klartextdatei aus `plain`, wenn sie noch die ist,
/// auf der die Änderung aufsetzt: Die Migration auf Android lässt sie liegen.
async fn shared_bases(
    app: &AppHandle<impl Runtime>,
    plain: Option<&WebDavClient>,
    copies: &Copies,
) -> Result<sync_engine::Bases> {
    let mut bases = sync_engine::load_bases(app);
    let mut wanted = HashMap::new();
    for note in local_store::list_notes(app) {
        if bases.texts.contains_key(&note.id) || !copies.notes.contains_key(&note.id) {
            continue;
        }
        if note.sync_status == SyncStatus::Synced {
            bases.texts.insert(note.id.clone(), note.text_hash());
        } else if let Some(etag) = bases.etags.get(&note.id) {
            wanted.insert(note.id, etag.clone());
        }
    }
    let Some(plain) = plain.filter(|_| !wanted.is_empty()) else {
        return Ok(bases);
    };
    let places = match list_all(plain).await {
        Err(AppError::FolderNotFound(_)) => return Ok(bases),
        places => places?,
    };
    for NoteFile { id, folder, .. } in places {
        let Some(etag) = wanted.get(&id) else {
            continue;
        };
        match plain.get_note_with_etag(&id, folder.as_deref()).await {
            Ok((note, found)) if etags_match(found.as_deref(), Some(etag)) => {
                bases.texts.insert(id, note.text_hash());
            }
            Ok(_) | Err(AppError::NoteNotFound(_) | AppError::ParseError(_)) => {}
            Err(e) => return Err(e),
        }
    }
    Ok(bases)
}

/// Je lokaler Notiz den Stand gegen ihre Fassung im Ziel bestimmen und in einem Schreibvorgang
/// ablegen. `bases` ist der bisherige gemeinsame Stand. Gibt den neuen zurück, dazu Fassungen, die im
/// Ziel in einem anderen Ordner liegen als hier. `outdated`: Das Ziel ist älter als der bisherige Stand.
#[allow(clippy::type_complexity)]
fn reconcile(
    app: &AppHandle<impl Runtime>,
    mut bases: sync_engine::Bases,
    copies: &Copies,
    ledger: &DeletionLedger,
    outdated: bool,
) -> Result<(sync_engine::Bases, Vec<(String, Option<String>)>)> {
    let mut elsewhere = Vec::new();
    let queue = sync_queue::all_deletions(app);
    let folders = local_store::active_folders(app);
    let local_only = |folder: Option<&str>| {
        folder.is_some_and(|f| {
            folders
                .iter()
                .any(|m| m.local_only && same_name(&m.name, f))
        })
    };
    local_store::update_notes(app, |local| {
        let id = &local.id;
        let folder = local.folder_name.as_deref();
        if local.sync_status == SyncStatus::DeletedOnServer || local_only(folder) {
            return None;
        }
        let open = matches!(
            local.sync_status,
            SyncStatus::Pending | SyncStatus::LocalOnly
        );
        if copies.unreadable.contains(id) {
            return open.then(|| with_status(local, SyncStatus::Conflict));
        }
        let Some((copy, etag)) = copies.notes.get(id) else {
            bases.forget(id);
            // Anderswo endgültig gelöscht: der nächste Sync entfernt sie wie sonst.
            let mut records = ledger.deleted_notes.iter();
            let deleted = records.any(|r| r.id == *id && r.deleted_at >= local.updated_at);
            let upload = local.sync_status == SyncStatus::Synced && !deleted;
            return upload.then(|| with_status(local, SyncStatus::Pending));
        };
        let copy_folder = copy.folder_name.as_deref();
        // Das andere Gerät hat sie in einen Ordner geschoben, den dieses nicht synct.
        if local.sync_status == SyncStatus::Synced && local_only(copy_folder) {
            return None;
        }
        // Wer selbst verschoben hat, behält seinen Platz, sonst gilt der andere. In den Papierkorb
        // folgt eine Bearbeitung nicht (Android `RelocatedNotes`).
        let moved_here = queue
            .iter()
            .any(|d| d.is_move && d.id == *id && !same_folder(d.folder.as_deref(), folder));
        let follow = !moved_here && copy.trashed_at.is_none() && !local_only(copy_folder);
        let base = bases.texts.get(id).cloned();
        // Was dort seitdem doch jemand geändert hat, wird wie sonst abgeglichen.
        let keep_mine = outdated
            && copy.updated_at < local.updated_at
            && copy.edited_at() <= local.edited_at()
            && local.sync_status != SyncStatus::Conflict;
        let next = if keep_mine && !same_note(local, copy) {
            with_status(local, SyncStatus::Pending)
        } else {
            reconciled(local, copy, base.as_deref(), follow)
        };
        if next.sync_status != SyncStatus::Conflict {
            bases.set(copy, etag.clone());
        }
        if !same_folder(next.folder_name.as_deref(), copy_folder) {
            elsewhere.push((id.clone(), copy.folder_name.clone()));
        }
        Some(next)
    })?;
    Ok((bases, elsewhere))
}

/// Neuer Stand von `local` gegen ihre Fassung `copy` im Ziel (Android `joined` und `mergeRelocated`).
/// `base` ist der Text, den beide Seiten zuletzt gemeinsam hatten: Es zählt die Seite, die ihn seitdem
/// geändert hat. Waren es beide, oder ist er unbekannt, entscheidet der Nutzer.
fn reconciled(local: &Note, copy: &Note, base: Option<&str>, follow_folder: bool) -> Note {
    if same_note(local, copy) {
        return with_status(local, SyncStatus::Synced);
    }
    let mine = local.text_hash();
    let theirs = copy.text_hash();
    // Eine fremde Änderung ist jünger als der gemeinsame Stand. Ist sie es nicht, geht eine Uhr
    // falsch, oder es ist Klartext von vor der Verschlüsselung.
    let newer = copy.edited_at() >= local.edited_at();
    match local.sync_status {
        // Offen bleibt offen, auch bei einem zweiten Versuch.
        SyncStatus::Conflict => local.clone(),
        SyncStatus::Synced if mine == theirs && copy.updated_at < local.updated_at => {
            with_status(local, SyncStatus::Pending)
        }
        SyncStatus::Synced if mine == theirs || newer => with_status(copy, SyncStatus::Synced),
        SyncStatus::Synced => with_status(local, SyncStatus::Conflict),
        _ => {
            let mut next = with_status(local, SyncStatus::Pending);
            if mine != theirs && base != Some(&theirs) {
                if base != Some(&mine) || !newer {
                    return with_status(local, SyncStatus::Conflict);
                }
                next.title = copy.title.clone();
                next.content = copy.content.clone();
                next.note_type = copy.note_type;
                next.checklist_items = copy.checklist_items.clone();
                next.checklist_sort_option = copy.checklist_sort_option.clone();
                next.content_updated_at = Some(copy.edited_at());
            }
            if follow_folder {
                next.folder_name = copy.folder_name.clone();
            }
            // Jünger als beide: sonst meldete der erste Sync einen Konflikt, und der offene Editor
            // lüde einen übernommenen Text nicht nach.
            next.updated_at = next.updated_at.max(copy.updated_at) + 1;
            next
        }
    }
}

pub(crate) fn with_status(note: &Note, sync_status: SyncStatus) -> Note {
    Note {
        sync_status,
        ..note.clone()
    }
}

/// Alles gleich außer dem Status, der nur auf dem Gerät etwas bedeutet.
pub(crate) fn same_note(a: &Note, b: &Note) -> bool {
    let json = |n| serde_json::to_value(with_status(n, SyncStatus::Synced)).ok();
    json(a) == json(b)
}

pub(crate) fn same_folder(a: Option<&str>, b: Option<&str>) -> bool {
    match (a, b) {
        (Some(a), Some(b)) => same_name(a, b),
        (a, b) => a == b,
    }
}

// ── Anzeige ─────────────────────────────────────────────────────────────────

/// Zustand für Banner und Einstellungen, vom letzten Sync. Ohne Request, also auch offline. Mit offenem
/// Auftrag ist `blocked` immer `e2ee_migrating`.
#[derive(Debug, Default, PartialEq, Serialize)]
pub struct Status {
    /// [`AppError::e2ee_why`], `None` = der Sync läuft.
    pub blocked: Option<String>,
    /// Dieses Gerät verschlüsselt den Ordner.
    pub encrypted: bool,
    /// Notizen auf dem Server, die sich nicht entschlüsseln ließen.
    pub undecryptable: usize,
    /// Dieses Gerät schaltet die Verschlüsselung gerade ein oder aus.
    pub migration: Option<Progress>,
}

/// `client`: das gespeicherte Ziel, falls es eins gibt.
pub fn status(app: &AppHandle<impl Runtime>, client: Option<&WebDavClient>) -> Status {
    let mut status = Status::default();
    if let Some(url) = client.map(WebDavClient::e2ee_marker_url) {
        status.blocked = sync_engine::blocked_why(app, &url);
        status.encrypted = sync_engine::encrypts(app, &url);
        if status.encrypted {
            status.undecryptable = sync_engine::undecryptable(app).len();
        }
    }
    // Der Halt beim Ausschalten gilt nur für dieses Ziel, und eine Sperre ist wichtiger.
    let halted = |p: &Progress| !p.off || (status.encrypted && status.blocked.is_none());
    status.migration = e2ee_migration::progress(app).filter(halted);
    if status.migration.as_ref().is_some_and(|p| !p.off) {
        status.blocked = AppError::E2eeMigrating.e2ee_why().map(str::to_string);
    }
    status
}
