use std::collections::{BTreeSet, HashMap, HashSet};

use base64::{engine::general_purpose::STANDARD, Engine};
use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Emitter, Runtime};

use crate::activity_log::{self, Op, Src};
use crate::error::AppError;
use crate::ledger;
use crate::local_store;
use crate::models::{Note, SyncStatus};
use crate::store::{Store, StoreExt};
use crate::sync_queue;
use crate::webdav::{etags_match, Listing, NoteFile, Shared, WebDavClient};

const SYNC_STORE: &str = "sync_state.json";
const KEY_NOTE_CACHE: &str = "note_cache";
const KEY_LAST_SYNC: &str = "last_sync_at";
const KEY_NOTE_ETAGS: &str = "note_etags";
const KEY_NOTE_TEXTS: &str = "note_texts";
const KEY_NOTE_OLD_TEXTS: &str = "note_old_texts";
const KEY_NOTE_UNSENT: &str = "note_unsent";
const KEY_FOLDERS_REST: &str = "folders_rest";
/// Marker-URL der E2EE-Sperre. Bewusst die URL, kein Flag: gesperrt nur, solange sie zur
/// aktuellen Konfiguration passt, ein Server-/Ordnerwechsel hebt die Anzeige ohne Reset-Hook auf.
const KEY_E2EE_BLOCKED_MARKER: &str = "e2ee_blocked_marker";
const KEY_E2EE_BLOCKED_WHY: &str = "e2ee_blocked_why";
const KEY_E2EE_TARGET: &str = "e2ee_target";
const KEY_E2EE_UNDECRYPTABLE: &str = "e2ee_undecryptable";

/// Ein Eintrag im lokalen Notiz-Cache (für Migration aus alter Architektur).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NoteCacheEntry {
    pub note: Note,
    pub last_synced_at: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub etag: Option<String>,
}

/// Ergebnis eines Sync-Laufs (für Logging / späteres Frontend-Feedback).
#[derive(Debug, Default)]
pub struct SyncSummary {
    pub notes_downloaded: usize,
    pub notes_uploaded: usize,
    pub conflicts_detected: usize,
    pub notes_deleted_on_server: usize,
    pub notes_healed: usize,
    /// E2EE-Sperre ([`AppError::e2ee_why`]), Prüffehler oder gescheiterte Auflistung: der Lauf hat
    /// keine Notiz abgeglichen.
    pub gate_error: Option<AppError>,
    /// Eine Notiz, ihr Markdown oder ein Bild kam nicht an (der erste Fehler). Der Rest ist abgeglichen, der
    /// nächste Lauf versucht es wieder.
    pub upload_error: Option<AppError>,
}

impl SyncSummary {
    /// Warum nicht alles auf dem Server ist, `None`: Es ist alles dort.
    pub fn error(&self) -> Option<&AppError> {
        self.gate_error.as_ref().or(self.upload_error.as_ref())
    }

    /// Meldet dem Frontend das Ende des Laufs, mit dem Fehlertext oder `null`.
    pub fn emit(&self, app: &AppHandle<impl Runtime>) {
        let _ = app.emit("notes-synced", self.error().map(ToString::to_string));
    }

    fn upload_failed(&mut self, app: &AppHandle<impl Runtime>, note: &Note, e: AppError) {
        eprintln!("[sync] upload {} fehlgeschlagen: {}", note.id, e);
        activity_log::log(
            app,
            Op::SyncFail,
            Src::Local,
            Some(&note.id),
            Some(&note.title),
            note.folder_name.as_deref(),
            None,
            Some(&e.to_string()),
        );
        self.upload_error.get_or_insert(e);
    }
}

// ── Cache-Zugriff (für Migration) ───────────────────────────────────────────

pub fn load_note_cache(app: &AppHandle<impl Runtime>) -> HashMap<String, NoteCacheEntry> {
    app.store(SYNC_STORE)
        .ok()
        .and_then(|s| s.get(KEY_NOTE_CACHE))
        .and_then(|v| serde_json::from_value(v.clone()).ok())
        .unwrap_or_default()
}

#[allow(dead_code)]
pub fn save_note_cache(app: &AppHandle<impl Runtime>, cache: &HashMap<String, NoteCacheEntry>) {
    if let Ok(store) = app.store(SYNC_STORE) {
        store.set(
            KEY_NOTE_CACHE,
            serde_json::to_value(cache).unwrap_or_default(),
        );
        let _ = store.save();
    }
}

// ── Gemeinsamer Stand je Notiz (Konflikterkennung) ──────────────────────────
//
// Bewusst NICHT `NoteCacheEntry.etag` — das ist der auslaufende Migrations-Cache. Ein Eintrag heißt:
// „so sah die Notiz aus, als dieses Gerät und der Server zuletzt gleich waren". Kein Eintrag heißt:
// „keine Aussage" — und führt beim normalen Sync nie zu einem Konflikt.

/// Je `note_id`. Alle werden immer zusammen gespeichert, damit sie denselben Stand beschreiben.
#[derive(Debug, Default)]
pub struct Bases {
    /// Server-ETag der Fassung, auf der die lokale Notiz aufsetzt. Pendant zu `etag_json_<id>`.
    pub etags: HashMap<String, String>,
    /// [`Note::text_hash`] dieser Fassung, Pendant zu `content_hash_base_<id>`. Sagt beim Abgleich mit
    /// einem neuen Ziel (Verschlüsselung ein oder aus), welche Seite den Text geändert hat.
    pub texts: HashMap<String, String>,
    /// [`Note::text_hash`] überholter Dateien, die ein Umzug liegen ließ. Dieses Gerät hat sie gesehen, also
    /// halten sie das endgültige Löschen nicht auf (Android `getLeftovers`).
    old_texts: HashMap<String, BTreeSet<String>>,
    /// Begonnene Uploads, deren Ende dieses Gerät nicht kennt.
    unsent: HashMap<String, Unsent>,
}

/// Reißt ein Upload ab, liegt auf dem Server ein Teil davon mit neuem ETag, oder alles, und nur die Antwort
/// fehlt. Das ist keine fremde Fassung. Beweisen lässt es sich nur mit den gesendeten Bytes: Verschlüsselt
/// hieße „unlesbar" auch falscher Schlüssel oder neueres Format (gleiche Regel wie Android).
#[derive(Debug, Default, Serialize, Deserialize)]
struct Unsent {
    /// Die gesendeten Bytes, Base64.
    body: String,
    /// ETags der Dateien, für die es bewiesen ist. Nach einem Verschieben können es mehrere sein.
    etags: BTreeSet<String>,
}

impl Bases {
    /// Liegt in der Datei mit diesem ETag nichts, was dieses Gerät nicht kennt?
    pub fn owns(&self, id: &str, etag: Option<&str>) -> bool {
        etags_match(self.etags.get(id).map(String::as_str), etag) || self.is_unsent(id, etag)
    }

    /// Ist sie der Rest eines eigenen abgebrochenen Uploads?
    fn is_unsent(&self, id: &str, etag: Option<&str>) -> bool {
        let unsent = self.unsent.get(id);
        unsent.is_some_and(|u| u.etags.iter().any(|e| etags_match(Some(e), etag)))
    }

    /// `note` steht jetzt auf beiden Seiten gleich. Ohne ETag lieber keiner als ein veralteter.
    pub fn set(&mut self, note: &Note, etag: Option<String>) {
        self.texts.insert(note.id.clone(), note.text_hash());
        match etag {
            Some(e) => self.etags.insert(note.id.clone(), e),
            None => self.etags.remove(&note.id),
        };
        self.unsent.remove(&note.id);
    }

    pub fn forget(&mut self, id: &str) {
        self.etags.remove(id);
        self.texts.remove(id);
        self.old_texts.remove(id);
        self.unsent.remove(id);
    }

    fn retain(&mut self, keep: impl Fn(&str) -> bool) {
        self.etags.retain(|id, _| keep(id));
        self.texts.retain(|id, _| keep(id));
        self.old_texts.retain(|id, _| keep(id));
        self.unsent.retain(|id, _| keep(id));
    }

    /// Gibt es einen gemeinsamen Stand? Nicht bei neuen Notizen und nach „Meine behalten".
    pub fn knows(&self, id: &str) -> bool {
        self.etags.contains_key(id) || self.texts.contains_key(id)
    }

    /// Hatte dieses Gerät den Text dieser Server-Fassung schon?
    pub fn knows_text(&self, note: &Note) -> bool {
        let hash = note.text_hash();
        self.texts.get(&note.id) == Some(&hash)
            || self
                .old_texts
                .get(&note.id)
                .is_some_and(|old| old.contains(&hash))
    }

    fn write(&self, store: &Store) {
        store.set(KEY_NOTE_ETAGS, serde_json::json!(self.etags));
        store.set(KEY_NOTE_TEXTS, serde_json::json!(self.texts));
        store.set(KEY_NOTE_OLD_TEXTS, serde_json::json!(self.old_texts));
        store.set(KEY_NOTE_UNSENT, serde_json::json!(self.unsent));
    }
}

pub fn load_bases(app: &AppHandle<impl Runtime>) -> Bases {
    let store = app.store(SYNC_STORE).ok();
    fn map<T: serde::de::DeserializeOwned + Default>(store: Option<&Store>, key: &str) -> T {
        let value = store.and_then(|s| s.get(key));
        value
            .and_then(|v| serde_json::from_value(v).ok())
            .unwrap_or_default()
    }
    let store = store.as_deref();
    Bases {
        etags: map(store, KEY_NOTE_ETAGS),
        texts: map(store, KEY_NOTE_TEXTS),
        old_texts: map(store, KEY_NOTE_OLD_TEXTS),
        unsent: map(store, KEY_NOTE_UNSENT),
    }
}

pub fn save_bases(app: &AppHandle<impl Runtime>, bases: &Bases) {
    if let Ok(store) = app.store(SYNC_STORE) {
        bases.write(&store);
        let _ = store.save();
    }
}

/// Alles verwerfen — beim Wechsel des Sync-Ziels (Android-Parität `clearServerCaches`). ETags und
/// Texte eines anderen Servers wären sonst falsche Vergleichswerte. Nur für wartende Löschaufträge bleiben
/// die Texte: Oft ist es derselbe Ordner unter neuer Adresse, samt fremden Bearbeitungen.
pub fn clear_bases(app: &AppHandle<impl Runtime>) {
    let mut bases = load_bases(app);
    bases.etags.clear();
    bases.unsent.values_mut().for_each(|u| u.etags.clear());
    let purged = sync_queue::purged(app);
    bases.retain(|id| purged.contains(id));
    save_bases(app, &bases);
}

/// Nach `use_server`: die Fassung, die gerade lokal abgelegt wurde. Ohne das bliebe die alte Basis
/// stehen und der nächste lokale Edit liefe in einen Konflikt, den niemand verursacht hat.
pub fn remember_base(app: &AppHandle<impl Runtime>, note: &Note, etag: Option<String>) {
    let mut bases = load_bases(app);
    bases.set(note, etag);
    save_bases(app, &bases);
}

/// Nach „Meine behalten": der nächste PUT soll ohne Precondition und ohne Konflikt-Halt durchgehen.
pub fn forget_base(app: &AppHandle<impl Runtime>, id: &str) {
    let mut bases = load_bases(app);
    bases.forget(id);
    save_bases(app, &bases);
}

/// note_cache-Key löschen — wird nach der einmaligen Migration aufgerufen.
pub fn clear_note_cache(app: &AppHandle<impl Runtime>) {
    if let Ok(store) = app.store(SYNC_STORE) {
        store.delete(KEY_NOTE_CACHE);
        let _ = store.save();
    }
}

/// Anzahl zusätzlicher Versuche für Asset-Up-/Downloads (Android-Parität: `putWithRetry`/
/// `getWithRetry`). Sequenziell statt parallel — Desktop-Sync läuft selten, Bilder sind klein.
// ponytail: kein Semaphore/paralleler Up-/Download wie Android; Parallelisierung erst wenn
// messbar zu langsam.
const ASSET_RETRIES: u32 = 2;

async fn put_asset_with_retry(
    client: &WebDavClient,
    name: &str,
    bytes: &[u8],
    replaces: Option<&str>,
) -> crate::error::Result<()> {
    let mime = crate::assets::mime_for_ext(name.rsplit('.').next().unwrap_or(""));
    let mut last_err = None;
    for _ in 0..=ASSET_RETRIES {
        match client.put_asset(name, bytes, mime, replaces).await {
            Ok(()) => return Ok(()),
            Err(e) => last_err = Some(e),
        }
    }
    Err(last_err.expect("loop runs at least once"))
}

async fn get_asset_with_retry(client: &WebDavClient, name: &str) -> crate::error::Result<Vec<u8>> {
    let mut last_err = None;
    for _ in 0..=ASSET_RETRIES {
        match client.get_asset(name).await {
            Ok(bytes) => return Ok(bytes),
            Err(e) => last_err = Some(e),
        }
    }
    Err(last_err.expect("loop runs at least once"))
}

// ── E2EE-Zustand ────────────────────────────────────────────────────────────

fn stored_string(app: &AppHandle<impl Runtime>, key: &str) -> Option<String> {
    let value = app.store(SYNC_STORE).ok()?.get(key)?;
    value.as_str().map(str::to_string)
}

/// Verschlüsselt dieses Gerät das Ziel mit dieser Marker-URL? Überlebt den Verlust der
/// Schlüsseldatei, sonst schriebe ein Sync ohne Marker wieder Klartext.
pub fn encrypts(app: &AppHandle<impl Runtime>, marker_url: &str) -> bool {
    stored_string(app, KEY_E2EE_TARGET).as_deref() == Some(marker_url)
}

/// Beitritt und Ausschalten: gemeinsamer Stand und Ziel in einem Schreibvorgang. `encrypts` ist die
/// Marker-URL, `None` = ab jetzt Klartext.
pub fn switch_target(
    app: &AppHandle<impl Runtime>,
    bases: &Bases,
    encrypts: Option<&str>,
) -> crate::error::Result<()> {
    let store = app.store(SYNC_STORE)?;
    bases.write(&store);
    store.delete(KEY_E2EE_UNDECRYPTABLE);
    match encrypts {
        Some(url) => store.set(KEY_E2EE_TARGET, serde_json::json!(url)),
        None => {
            store.delete(KEY_E2EE_TARGET);
        }
    }
    store.save_durable()
}

/// Grund der Sperre für das Ziel mit dieser Marker-URL, siehe [`AppError::e2ee_why`]. Ohne Request.
pub fn blocked_why(app: &AppHandle<impl Runtime>, marker_url: &str) -> Option<String> {
    if stored_string(app, KEY_E2EE_BLOCKED_MARKER).as_deref() != Some(marker_url) {
        return None;
    }
    // Versionen ohne gespeicherten Grund kannten nur diesen.
    Some(stored_string(app, KEY_E2EE_BLOCKED_WHY).unwrap_or_else(|| "e2ee_active".to_string()))
}

/// Zustand nach einer Prüfung, `why` = gesperrt. **Nur** der Sync und ein gelungener Wechsel rufen
/// das: Direktpfade prüfen Konfigurationen, die gleich wieder verworfen werden können. Protokoll nur
/// beim Übergang, auch von einem Grund zum anderen. Weg vom gesperrten Ordner ist nichts aufgehoben.
pub fn record_e2ee_gate(app: &AppHandle<impl Runtime>, marker_url: &str, why: Option<&str>) {
    let before = blocked_why(app, marker_url);
    if before.as_deref() == why
        && (why.is_some() || stored_string(app, KEY_E2EE_BLOCKED_MARKER).is_none())
    {
        return;
    }
    if let Ok(store) = app.store(SYNC_STORE) {
        match why {
            Some(why) => {
                store.set(KEY_E2EE_BLOCKED_MARKER, serde_json::json!(marker_url));
                store.set(KEY_E2EE_BLOCKED_WHY, serde_json::json!(why));
            }
            None => {
                store.delete(KEY_E2EE_BLOCKED_MARKER);
                store.delete(KEY_E2EE_BLOCKED_WHY);
            }
        }
        let _ = store.save();
    }
    let op = match (why, &before) {
        (Some(_), _) => Op::SyncBlocked,
        (None, Some(_)) => Op::SyncUnblocked,
        (None, None) => return,
    };
    let why = why.or(before.as_deref());
    activity_log::log(app, op, Src::Local, None, None, None, why, None);
}

/// Notizen auf dem Server, die sich beim letzten Sync nicht entschlüsseln oder lesen ließen.
pub fn undecryptable(app: &AppHandle<impl Runtime>) -> Vec<String> {
    let value = app
        .store(SYNC_STORE)
        .ok()
        .and_then(|s| s.get(KEY_E2EE_UNDECRYPTABLE));
    value
        .and_then(|v| serde_json::from_value(v).ok())
        .unwrap_or_default()
}

/// Je neu betroffener Notiz ein Eintrag im Protokoll, nicht bei jedem Sync.
fn record_undecryptable(app: &AppHandle<impl Runtime>, ids: &[String]) {
    let before = undecryptable(app);
    if before == ids {
        return;
    }
    if let Ok(store) = app.store(SYNC_STORE) {
        store.set(KEY_E2EE_UNDECRYPTABLE, serde_json::json!(ids));
        let _ = store.save();
    }
    for id in ids.iter().filter(|id| !before.contains(id)) {
        let local = local_store::get_note(app, id);
        let title = local.as_ref().map_or(id.as_str(), |n| n.title.as_str());
        let op = Op::DecryptFail;
        activity_log::log(
            app,
            op,
            Src::Remote,
            Some(id),
            Some(title),
            None,
            None,
            None,
        );
    }
}

fn save_last_sync_at(app: &AppHandle<impl Runtime>, ts: i64) {
    if let Ok(store) = app.store(SYNC_STORE) {
        store.set(KEY_LAST_SYNC, serde_json::json!(ts));
        let _ = store.save();
    }
}

// ── Sync-Logik ───────────────────────────────────────────────────────────────

/// Ergebnis von PROPFIND + GET je Notizdatei.
#[derive(Default)]
struct ServerNotes {
    /// **Alle** Dateien aus dem Listing, unabhängig davon, ob der einzelne GET geklappt hat.
    /// Löscherkennung MUSS hiergegen prüfen, nicht gegen `notes`: ein einzelner GET-Timeout darf
    /// eine Notiz nicht als serverseitig gelöscht erscheinen lassen (das war die wahrscheinlichste
    /// Ursache für den Datenverlust in #128 — der Desktop GETtet bei jedem Sync jede Notiz einzeln).
    listing: Listing,
    /// Nur die erfolgreich geladenen, mit ihrem ETag aus dem Listing. Je Notiz die neueste Datei:
    /// Eine verschobene liegt kurz an zwei Plätzen.
    notes: Vec<(Note, Option<String>)>,
    /// Die älteren Dateien solcher Notizen.
    outdated: Vec<(Note, Option<String>)>,
    /// `false`, wenn das Ordner-Listing lückenhaft war oder ein GET am Netz oder Server scheiterte —
    /// in dem Fall bricht `run_sync` die Löscherkennung für diesen Zyklus komplett ab.
    complete: bool,
    /// Dateien, die da sind, sich aber nicht entschlüsseln oder lesen lassen. Das bleibt so, bis
    /// jemand sie ersetzt, deshalb hält es die Löscherkennung nicht auf (Android).
    unreadable: Vec<String>,
}

async fn fetch_server_notes(client: &WebDavClient) -> crate::error::Result<ServerNotes> {
    let listing = client.list_notes_with_folders().await?;
    let mut server = ServerNotes {
        complete: listing.failed.is_empty(),
        ..Default::default()
    };
    let mut place: HashMap<&str, usize> = HashMap::new();
    for file in &listing.files {
        let mut copy = match client.get_note(&file.id, file.folder.as_deref()).await {
            Ok(note) => (note, file.etag.clone()),
            Err(e) => {
                eprintln!("[sync] get_note {} fehlgeschlagen: {}", file.id, e);
                if matches!(e, AppError::Crypto(_) | AppError::ParseError(_)) {
                    server.unreadable.push(file.id.clone());
                } else {
                    server.complete = false;
                }
                continue;
            }
        };
        let Some(&i) = place.get(file.id.as_str()) else {
            place.insert(&file.id, server.notes.len());
            server.notes.push(copy);
            continue;
        };
        if copy.0.updated_at >= server.notes[i].0.updated_at {
            std::mem::swap(&mut copy, &mut server.notes[i]);
        }
        server.outdated.push(copy);
    }
    server.listing = listing;
    Ok(server)
}

/// Prüft vor allem anderen, ob eine Datei mit unbekanntem ETag nur der Rest eines eigenen Uploads ist, und
/// merkt sich das in `bases`. Gibt die Notizen zurück, bei denen es sich gerade nicht klären lässt: Sie
/// warten, sonst überschriebe der nächste Upload den Beweis.
async fn settle_unsent(
    client: &WebDavClient,
    app: &AppHandle<impl Runtime>,
    bases: &mut Bases,
    summary: &mut SyncSummary,
) -> HashSet<String> {
    if bases.unsent.is_empty() {
        return HashSet::new();
    }
    let listed = client.list_notes_with_folders().await;
    let listed = listed.and_then(|listing| match listing.failed.as_slice() {
        [] => Ok(listing),
        [folder, ..] => Err(AppError::WebDav(format!("PROPFIND failed for {folder}"))),
    });
    let listing = match listed {
        Ok(listing) => listing,
        Err(e) => {
            summary.upload_error.get_or_insert(e);
            return bases.unsent.keys().cloned().collect();
        }
    };
    let mut unclear = HashSet::new();
    let mut proven: Vec<(String, String)> = Vec::new();
    for (id, unsent) in &bases.unsent {
        let Ok(sent) = STANDARD.decode(&unsent.body) else {
            continue;
        };
        for file in listing.files_of(id) {
            if bases.owns(id, file.etag.as_deref()) {
                continue;
            }
            match client.etag_if_sent(file, &sent).await {
                Ok(Some(etag)) => proven.push((id.clone(), etag)),
                Ok(None) => {}
                Err(e) => {
                    eprintln!("[sync] abgebrochener Upload {id} nicht geprüft: {e}");
                    summary.upload_error.get_or_insert(e);
                    unclear.insert(id.clone());
                }
            }
        }
    }
    for (id, etag) in proven {
        eprintln!("[sync] {id}: auf dem Server liegt der eigene abgebrochene Upload");
        bases.unsent.entry(id).or_default().etags.insert(etag);
    }
    save_bases(app, bases);
    unclear
}

/// ETag des Rests von `folders.json`, der schon beim letzten Sync dort lag. Jedes Gerät hat alle Ordner auch
/// lokal und darf ihn ersetzen, die anderen tragen nach, was dann noch fehlt. Aber erst jetzt: Beim ersten Mal
/// kann der Upload noch laufen (gleiche Regel wie Android).
pub fn folders_rest(app: &AppHandle<impl Runtime>) -> Option<String> {
    stored_string(app, KEY_FOLDERS_REST)
}

fn save_folders_rest(app: &AppHandle<impl Runtime>, etag: &str) {
    if let Ok(store) = app.store(SYNC_STORE) {
        store.set(KEY_FOLDERS_REST, etag);
        let _ = store.save();
    }
}

/// Ordner-Sync: `folders.json` per LWW mit den lokalen Ordnern mergen, fehlende
/// Server-Verzeichnisse anlegen und nur bei Abweichung zurückschreiben.
async fn sync_folders(client: &WebDavClient, app: &AppHandle<impl Runtime>, write_markdown: bool) {
    let rest = folders_rest(app);
    let found = match client.read_folders_meta().await {
        Ok(found) => found,
        Err(e) => {
            eprintln!(
                "[sync] folders.json nicht lesbar, Ordner-Sync übersprungen: {}",
                e
            );
            return;
        }
    };
    let server_meta = match found {
        Shared::Found(folders) => folders,
        Shared::Missing => Vec::new(),
        Shared::Cut { etag, .. } => {
            if rest.as_ref() != Some(&etag) {
                save_folders_rest(app, &etag);
                eprintln!("[sync] folders.json ist unvollständig, Ordner-Sync wartet");
                return;
            }
            Vec::new()
        }
    };
    let to_write = local_store::merge_server_folders(app, server_meta.clone());

    // Server-Verzeichnisse für aktive lokale Nicht-local-only-Ordner anlegen
    for f in to_write.iter().filter(|f| !f.deleted) {
        client.ensure_folder_dirs(&f.name, write_markdown).await;
    }

    if to_write.iter().all(|f| server_meta.contains(f)) {
        return;
    }
    // write_folders_meta_merged liest den Server unter „Lock" frisch neu — wir mergen unsere
    // Änderungen dort hinein (LWW), statt sie mit einem veralteten Stand zu überschreiben.
    // Sonst gehen Ordner-Änderungen verloren, die ein anderes Gerät zwischen unserem ersten
    // Read (oben) und diesem Write geschrieben hat.
    let _ = client
        .write_folders_meta_merged(rest.as_deref(), move |existing| {
            crate::folders::merge_by_name(to_write.clone(), existing)
        })
        .await;
}

/// Sicherheitswächter: Löscherkennung darf nur auf einem vollständigen Server-Listing laufen.
/// `listing_complete=false` (Ordner-PROPFIND oder GET fehlgeschlagen) muss dieselbe Abbruch-
/// Reaktion auslösen wie der alte "0 Notizen bei gefülltem Store"-Fall — sonst wird ein einzelner
/// Timeout wieder zur Fehl-Löschung (#128).
fn should_abort_deletion(
    listing_complete: bool,
    server_notes_empty: bool,
    local_synced_nonempty: bool,
) -> bool {
    !listing_complete || (server_notes_empty && local_synced_nonempty)
}

/// C3: Server-Fassung übernehmen, obwohl ihr `updated_at` **nicht** neuer ist?
///
/// Nur wenn lokal nichts Ungesichertes liegt (`SYNCED`), die Zeitstempel auseinanderlaufen und
/// der Server-ETag von der Basis abweicht. Bei `PENDING`/`CONFLICT` gilt weiter der Halt aus der
/// Download-Schleife — sonst überschriebe der Sync eine ungesicherte lokale Änderung.
fn should_adopt_server(
    local: &Note,
    server_updated_at: i64,
    server_etag: Option<&str>,
    cached_etag: Option<&str>,
) -> bool {
    local.sync_status == SyncStatus::Synced
        && server_updated_at != local.updated_at
        && !etags_match(server_etag, cached_etag)
}

/// Der Server direkt vor dem Hochladen (Android-Parität `ServerSnapshot`).
///
/// Der eigentliche Schutz gegen „wer als Zweiter synct, gewinnt" — und zwar serverunabhängig:
/// `If-Match` wertet der empfohlene Server (hacdias/webdav) beim PUT gar nicht aus. Der
/// Vergleich muss deshalb hier passieren, mit Daten, die jeder WebDAV-Server liefert.
struct ServerSnapshot {
    listing: Listing,
    /// ETags überholter Dateien, siehe [`ServerNotes::outdated`].
    outdated: Vec<String>,
    /// ETags eigener abgebrochener Uploads, siehe [`Unsent`].
    unsent: Vec<String>,
}

impl ServerSnapshot {
    /// Steht auf dem Server eine Fassung, die diese Änderung nicht kennt? Auch in einem anderen Ordner:
    /// Dort liegt sie, wenn eine Seite verschoben hat. Eine überholte Datei zählt nicht, sie ist der
    /// Rest eines Verschiebens.
    ///
    /// Nur dann `true`, wenn das sicher entscheidbar ist. Jeder Zweifelsfall lässt den Upload laufen
    /// wie bisher — ein blockierter Upload wäre schlimmer als der fehlende Schutz.
    /// **Diese Richtung nicht umdrehen.**
    fn has_foreign_edit(&self, id: &str, cached_etag: Option<&str>) -> bool {
        // Ohne ETag-Basis gibt es keinen Bezugspunkt: neue Notiz, oder die Basis wurde verworfen.
        let Some(cached) = cached_etag.filter(|e| !e.trim().is_empty()) else {
            return false;
        };
        self.listing
            .files_of(id)
            .filter_map(|f| f.etag.as_deref())
            .any(|etag| {
                !etags_match(Some(etag), Some(cached))
                    && !self
                        .outdated
                        .iter()
                        .chain(&self.unsent)
                        .any(|o| etags_match(Some(o), Some(etag)))
            })
    }

    fn is_unsent(&self, file: &NoteFile) -> bool {
        let mut unsent = self.unsent.iter();
        unsent.any(|e| etags_match(Some(e), file.etag.as_deref()))
    }

    /// Worauf der Upload nach `dir` aufsetzt: die gemerkte Fassung, oder der Rest des eigenen Uploads.
    fn if_match(&self, id: &str, dir: Option<&str>, cached_etag: Option<&str>) -> Option<String> {
        // Datei fehlt am Zielpfad (verschoben, Ordner umbenannt): den alten ETag als If-Match
        // lehnen Apache und sabre/dav (Nextcloud) mit 412 ab (Android-Parität).
        let cached = cached_etag.filter(|_| !self.listing.lacks(id, dir))?;
        let mut there = self.listing.files_of(id);
        let rest = there.find(|f| f.folder.as_deref() == dir && self.is_unsent(f));
        Some(rest.and_then(|f| f.etag.clone()).unwrap_or(cached.into()))
    }

    /// Die übrigen Dateien der Notiz, die der Upload nach `dir` ersetzt: die eigene alte nach dem
    /// Verschieben, oder ohne Basis („Meine behalten") alle.
    fn replaced_files(
        &self,
        id: &str,
        dir: Option<&str>,
        cached_etag: Option<&str>,
    ) -> Vec<NoteFile> {
        self.listing
            .files_of(id)
            .filter(|f| f.folder.as_deref() != dir && f.etag.is_some())
            .filter(|f| {
                cached_etag.is_none()
                    || etags_match(f.etag.as_deref(), cached_etag)
                    || self.is_unsent(f)
            })
            .cloned()
            .collect()
    }
}

/// Lokale Fassung behalten und als Konflikt markieren — der Nutzer entscheidet
/// (`resolve_conflict`). Es wird **nichts** hochgeladen.
pub fn mark_upload_conflict(
    app: &AppHandle<impl Runtime>,
    note: &Note,
    summary: &mut SyncSummary,
    why: &str,
) {
    // Frisch gelesen: Seit dem Start des Laufs kann der Nutzer weitergeschrieben haben.
    let mut c = local_store::get_note(app, &note.id).unwrap_or_else(|| note.clone());
    c.sync_status = SyncStatus::Conflict;
    local_store::put_note(app, &c);
    summary.conflicts_detected += 1;
    eprintln!("[sync] Upload-Konflikt ({}) für {}", why, note.id);
    activity_log::log(
        app,
        Op::Conflict,
        Src::Remote,
        Some(&note.id),
        Some(&note.title),
        note.folder_name.as_deref(),
        Some(why),
        None,
    );
}

/// Der Lauf endet am E2EE-Gate: gesperrt, oder der Marker ließ sich nicht prüfen.
fn stop_at_gate(
    app: &AppHandle<impl Runtime>,
    marker_url: &str,
    e: AppError,
    mut summary: SyncSummary,
) -> SyncSummary {
    eprintln!("[sync] e2ee gate: {}", e);
    if e.e2ee_why().is_some() {
        record_e2ee_gate(app, marker_url, e.e2ee_why());
    } else {
        activity_log::log(
            app,
            Op::SyncFail,
            Src::Local,
            None,
            None,
            None,
            None,
            Some(&e.to_string()),
        );
    }
    summary.gate_error = Some(e);
    summary
}

/// Server-Sync: local_store ↔ Server reconcilen.
///
/// Port von Android's `WebDavSyncService.syncNotes()`.
/// Sicherheitswächter verhindern Massen-Löschungen durch leere PROPFIND-Antworten.
pub async fn run_sync(
    client: &WebDavClient,
    app: &AppHandle<impl Runtime>,
    device_id: &str,
    retention_ms: i64,
) -> SyncSummary {
    let mut summary = SyncSummary::default();
    let now = chrono::Utc::now().timestamp_millis();
    // Einmal pro Lauf gelesen (nicht auf dem Client gecacht), damit ein Toggle in den
    // Einstellungen ohne Reconnect beim nächsten Sync greift.
    let write_markdown = crate::markdown_export_enabled(app);

    // 0. E2EE-Gate: allererster Server-Zugriff, vor Queue, MKCOL, PROPFIND und PUT. Ohne passenden
    // Schlüssel wird ein verschlüsselter Ordner nicht angefasst; ein Prüffehler beendet nur diesen
    // Lauf. Ab hier gilt nur noch der Client aus `open_target`, er kennt das Layout.
    let marker_url = client.e2ee_marker_url();
    let client = &match crate::e2ee::open_target(client, app).await {
        Ok(opened) => {
            record_e2ee_gate(app, &marker_url, None);
            opened
        }
        Err(e) => return stop_at_gate(app, &marker_url, e, summary),
    };

    // 1. Offline-Queue abarbeiten (ausstehende Löschungen + Move-Cleanups + Ordner-Tombstones). Vorher
    // klären, was von abgebrochenen Uploads übrig ist, sonst hinge ein Löschauftrag daran fest.
    let mut known = load_bases(app);
    let unclear = settle_unsent(client, app, &mut known, &mut summary).await;
    ledger::settle(client, app, retention_ms).await;
    sync_queue::drain_deletions(client, app, &known, device_id, retention_ms, &mut summary).await;
    sync_queue::drain_folder_tombstones(client, app).await;

    // 2. Ordner-Sync
    sync_folders(client, app, write_markdown).await;

    // 3. Server-Notizen abrufen
    let ServerNotes {
        listing,
        notes: server_notes,
        outdated,
        complete: listing_complete,
        unreadable,
    } = match fetch_server_notes(client).await {
        Ok(v) => v,
        Err(e) => {
            eprintln!("[sync] fetch fehlgeschlagen: {}", e);
            activity_log::log(
                app,
                Op::SyncFail,
                Src::Local,
                None,
                None,
                None,
                None,
                Some(&e.to_string()),
            );
            summary.gate_error = Some(e);
            return summary;
        }
    };

    let server_ids: HashSet<String> = listing.files.iter().map(|f| f.id.clone()).collect();

    if client.encrypted() {
        // Der Rest eines eigenen Uploads ist kein Schlüsselproblem.
        let mut foreign = unreadable.clone();
        foreign.retain(|id| {
            let mut files = listing.files_of(id);
            !files.any(|f| known.is_unsent(id, f.etag.as_deref()))
        });
        record_undecryptable(app, &foreign);
    }

    // Gemeinsamer Stand dieses Laufs; am Ende einmal zurückgeschrieben.
    let mut bases = load_bases(app);

    // Local-only-Ordner einmal vorberechnen
    let local_only_set: HashSet<String> = local_store::active_folders(app)
        .into_iter()
        .filter(|f| f.local_only)
        .map(|f| f.name.to_lowercase())
        .collect();

    // Nicht lesbar → leer: verschwundene Notizen landen dann im Papierkorb statt ganz weg zu sein.
    let ledger = client.read_deletions_strict().await.unwrap_or_else(|e| {
        eprintln!("[sync] deletions.json nicht lesbar: {}", e);
        None
    });
    let ledger = ledger.unwrap_or_default();
    let deletion_map: HashMap<String, i64> = ledger
        .deleted_notes
        .iter()
        .map(|r| (r.id.clone(), r.deleted_at))
        .collect();

    // Noch einmal das Gate: Das Lesen aller Notizen dauert, und inzwischen kann ein anderes Gerät
    // ausgeschaltet und aufgeräumt haben. Der Rest des Laufs legte das Bilder-Verzeichnis neu an und
    // lüde alle Bilder wieder hoch. Hier ist noch nichts zusammengeführt, und bis zu den Bildern folgt
    // kein Request mehr.
    // ponytail: zwischen Prüfung und MKCOL bleibt ein kleines Fenster.
    if client.encrypted() {
        if let Err(e) = crate::e2ee::open_target(client, app).await {
            return stop_at_gate(app, &marker_url, e, summary);
        }
    }

    // Sicherheitswächter 1: leerer Server-Scan bei gefülltem Store → keine Löscherkennung
    let local_synced: Vec<Note> = local_store::list_notes(app)
        .into_iter()
        .filter(|n| {
            n.sync_status == SyncStatus::Synced
                && n.trashed_at.is_none()
                && !n
                    .folder_name
                    .as_deref()
                    .map(|f| local_only_set.contains(&f.to_lowercase()))
                    .unwrap_or(false)
        })
        .collect();
    let abort_deletion = should_abort_deletion(
        listing_complete,
        server_notes.is_empty(),
        !local_synced.is_empty(),
    );
    if abort_deletion {
        if !listing_complete {
            eprintln!(
                "[sync] Sicherheitswächter: Server-Listing unvollständig (Ordner-PROPFIND oder GET fehlgeschlagen) — Löscherkennung übersprungen"
            );
            activity_log::log(
                app,
                Op::DeletionSkipped,
                Src::Local,
                None,
                None,
                None,
                Some("listing_incomplete"),
                None,
            );
        } else {
            eprintln!(
                "[sync] Sicherheitswächter: Server lieferte 0 Notizen, {} lokale SYNCED — Löscherkennung übersprungen",
                local_synced.len()
            );
        }
    }

    // 4. Download / LWW-Merge → in local_store schreiben
    for (sn, server_etag) in &server_notes {
        if sn
            .folder_name
            .as_deref()
            .map(|f| local_only_set.contains(&f.to_lowercase()))
            .unwrap_or(false)
        {
            continue;
        }
        // Hier endgültig gelöscht, und der Auftrag wartet oder kam gerade erst. Heruntergeladen gälte eine
        // fremde Fassung als gesehen, und er löschte sie.
        if sync_queue::purged(app).contains(&sn.id) {
            continue;
        }
        let server_etag = server_etag.as_deref();
        let cached_etag = bases.etags.get(&sn.id).map(String::as_str);
        match local_store::get_note(app, &sn.id) {
            None => {
                let mut n = sn.clone();
                n.sync_status = SyncStatus::Synced;
                local_store::put_note(app, &n);
                summary.notes_downloaded += 1;
                activity_log::log(
                    app,
                    Op::Download,
                    Src::Remote,
                    Some(&sn.id),
                    Some(&sn.title),
                    sn.folder_name.as_deref(),
                    None,
                    None,
                );
            }
            Some(local) => {
                if sn.updated_at > local.updated_at {
                    if matches!(
                        local.sync_status,
                        SyncStatus::Pending | SyncStatus::Conflict
                    ) {
                        // Beide Seiten editiert → Konflikt
                        let mut c = local.clone();
                        c.sync_status = SyncStatus::Conflict;
                        local_store::put_note(app, &c);
                        summary.conflicts_detected += 1;
                        eprintln!("[sync] Konflikt erkannt für {}", sn.id);
                        activity_log::log(
                            app,
                            Op::Conflict,
                            Src::Remote,
                            Some(&sn.id),
                            Some(&sn.title),
                            sn.folder_name.as_deref(),
                            None,
                            None,
                        );
                    } else {
                        // Server neuer → überschreiben
                        let mut n = sn.clone();
                        n.sync_status = SyncStatus::Synced;
                        local_store::put_note(app, &n);
                        summary.notes_downloaded += 1;
                        activity_log::log(
                            app,
                            Op::Download,
                            Src::Remote,
                            Some(&sn.id),
                            Some(&sn.title),
                            sn.folder_name.as_deref(),
                            None,
                            None,
                        );
                    }
                } else if local.sync_status == SyncStatus::DeletedOnServer {
                    // Self-Heal: die Notiz ist (noch/wieder) auf dem Server vorhanden, also war
                    // die frühere Löscherkennung ein Fehlalarm (unvollständiges Listing/GET).
                    // Getrashte Notizen haben nie DELETED_ON_SERVER, das setzt ausschließlich
                    // Abschnitt 5 unten — ein echter Papierkorb-Eintrag kann so nicht zurückgeholt
                    // werden.
                    let mut healed = local.clone();
                    healed.sync_status = SyncStatus::Synced;
                    healed.folder_name = sn.folder_name.clone();
                    healed.trashed_at = None;
                    local_store::put_note(app, &healed);
                    summary.notes_healed += 1;
                    activity_log::log(
                        app,
                        Op::Restore,
                        Src::Remote,
                        Some(&sn.id),
                        Some(&sn.title),
                        sn.folder_name.as_deref(),
                        Some("self_heal_present_on_server"),
                        None,
                    );
                } else if should_adopt_server(&local, sn.updated_at, server_etag, cached_etag) {
                    // Der Server hat sich bewegt, ohne dabei einen neueren Zeitstempel zu
                    // bekommen (z.B. „Meine behalten" auf einem anderen Gerät). Ohne diesen
                    // Zweig liefe der Client dauerhaft still auseinander — der Download greift
                    // nie, der Upload auch nicht (Status ist SYNCED).
                    let mut n = sn.clone();
                    n.sync_status = SyncStatus::Synced;
                    local_store::put_note(app, &n);
                    summary.notes_downloaded += 1;
                    eprintln!("[sync] {} konvergiert über ETag (Server älter)", sn.id);
                    activity_log::log(
                        app,
                        Op::Download,
                        Src::Remote,
                        Some(&sn.id),
                        Some(&sn.title),
                        sn.folder_name.as_deref(),
                        Some("server_etag_changed"),
                        None,
                    );
                }
                // sonst: lokal neuer/gleich → wird ggf. in Upload-Phase behandelt
            }
        }

        // Gemeinsamen Stand fortschreiben — aber nur, wenn lokal jetzt der Server-Stand steht.
        // Bei PENDING/CONFLICT muss der alte Wert stehen bleiben: er ist die Basis, gegen die
        // der Pre-Upload-Guard vergleicht.
        if let Some(local) = local_store::get_note(app, &sn.id) {
            if local.sync_status == SyncStatus::Synced {
                let etag = server_etag.map(str::to_string);
                bases.set(&local, etag.or_else(|| bases.etags.get(&sn.id).cloned()));
            }
        }
    }

    // Ab jetzt gesehen, siehe `Bases::old_texts`. Für wartende Löschaufträge nicht.
    for (old, _) in &outdated {
        if local_store::has_note(app, &old.id) {
            let seen = bases.old_texts.entry(old.id.clone()).or_default();
            seen.insert(old.text_hash());
        }
    }

    // 5. Löscherkennung: SYNCED-Notizen, die nicht (mehr) am Server sind
    if !abort_deletion {
        // Hier im Papierkorb, anderswo endgültig gelöscht. Nur mit Eintrag im Ledger: fehlt bloß die
        // Datei, bleibt die Notiz im Papierkorb, sie ist dann die letzte Kopie.
        for n in local_store::list_notes(app) {
            if n.trashed_at.is_some()
                && n.sync_status == SyncStatus::Synced
                && !server_ids.contains(&n.id)
                && deletion_map.get(&n.id).is_some_and(|&d| d >= n.updated_at)
            {
                local_store::remove_note(app, &n.id);
                summary.notes_deleted_on_server += 1;
            }
        }
        let missing: Vec<&Note> = local_synced
            .iter()
            .filter(|n| !server_ids.contains(&n.id))
            .collect();

        let too_many = !local_synced.is_empty()
            && missing.len() >= 10
            && missing.len() * 10 >= local_synced.len() * 8;
        if too_many {
            eprintln!(
                "[sync] Sicherheitswächter: {}/{} SYNCED fehlen — Löscherkennung abgebrochen",
                missing.len(),
                local_synced.len()
            );
        } else {
            for n in missing {
                let intentional = deletion_map.get(&n.id).is_some_and(|&d| d >= n.updated_at);
                if intentional {
                    local_store::remove_note(app, &n.id);
                } else {
                    let mut z = n.clone();
                    z.sync_status = SyncStatus::DeletedOnServer;
                    z.trashed_at = Some(now);
                    local_store::put_note(app, &z);
                    eprintln!(
                        "[sync] {} auf Server verschwunden → DELETED_ON_SERVER",
                        n.id
                    );
                    activity_log::log(
                        app,
                        Op::Trash,
                        Src::Remote,
                        Some(&n.id),
                        Some(&n.title),
                        n.folder_name.as_deref(),
                        Some("server_deletion_detected"),
                        None,
                    );
                }
                summary.notes_deleted_on_server += 1;
            }
        }
    }

    // 5.5 Asset-Upload (assets-first, Android-Parität E1): referenzierte, lokal vorhandene,
    // serverseitig fehlende Assets hochladen — bevor Notizen mit neuen `.assets/`-Links
    // gesynct werden, sonst zeigt ein zweites Gerät kurzzeitig ein kaputtes Bild.
    let _ = client.ensure_directories(write_markdown).await; // legt auch das Asset-Verzeichnis an
    let (server_assets, server_sizes) = client.list_server_assets().await.unwrap_or_default();
    let server_asset_names: HashSet<String> =
        server_assets.iter().map(|(n, _)| n.clone()).collect();
    // Inkl. Trash/Archiv, eine getrashte Notiz behält ihr Bild. Ohne Notizen, die nur noch hier
    // liegen: aus local-only-Ordnern und auf dem Server gelöschte. Beim lokalen Aufräumen
    // (Schritt 7) zählen sie weiter mit.
    let is_local_only = |n: &Note| {
        n.folder_name
            .as_deref()
            .is_some_and(|f| local_only_set.contains(&f.to_lowercase()))
    };
    let mut synced_notes = local_store::list_notes(app);
    synced_notes.retain(|n| !is_local_only(n) && n.sync_status != SyncStatus::DeletedOnServer);
    let referenced = crate::assets::extract_all_referenced(&synced_notes);
    let local_asset_names: HashSet<String> = crate::assets::list_local(app)
        .unwrap_or_default()
        .into_iter()
        .map(|(n, _)| n)
        .collect();

    // Hier nur halb angekommen und auf dem Server größer: Schritt 7 holt sie neu.
    let mut damaged: HashSet<&String> = HashSet::new();
    for name in referenced.iter().filter(|n| local_asset_names.contains(*n)) {
        let Ok(path) = crate::assets::asset_path(app, name) else {
            continue;
        };
        let on_server = server_asset_names.contains(name);
        let there = server_sizes.get(name).copied();
        let here = std::fs::metadata(&path).map(|m| client.sealed_len(m.len() as usize));
        // Gleich groß heißt fertig, dann bleibt es beim Blick auf die Größe.
        if on_server && (there.is_none() || there == here.ok()) {
            continue;
        }
        let Ok(bytes) = std::fs::read(&path) else {
            continue;
        };
        let mut replaces = None;
        if on_server {
            let shorter = there < Some(client.sealed_len(bytes.len()));
            match crate::images::matches_name(name, &bytes) {
                Some(true) if shorter => {}
                Some(false) if !shorter => {
                    damaged.insert(name);
                    continue;
                }
                _ => continue,
            }
            // Dort liegt weniger: ein abgebrochener Upload, von wem auch immer. Der Inhalt ist derselbe.
            match client.etag_if_cut_asset(name, &bytes).await {
                Ok(Some(etag)) => replaces = Some(etag),
                Ok(None) => continue,
                Err(e) => {
                    eprintln!("[assets] {} nicht geprüft: {}", name, e);
                    summary.upload_error.get_or_insert(e);
                    continue;
                }
            }
        }
        if let Err(e) = put_asset_with_retry(client, name, &bytes, replaces.as_deref()).await {
            eprintln!("[assets] Upload {} fehlgeschlagen: {}", name, e);
            summary.upload_error.get_or_insert(e);
        }
    }

    // 6. Upload: PENDING (nicht local-only-Ordner) → Server, dann SYNCED
    let to_upload: Vec<Note> = local_store::list_notes(app)
        .into_iter()
        .filter(|n| {
            !is_local_only(n)
                && matches!(n.sync_status, SyncStatus::Pending | SyncStatus::LocalOnly)
        })
        .collect();
    // Seit dem Listing oben sind alle Notizen gelesen, das dauert: noch einmal nachsehen. Ein
    // Leerlauf-Sync und lauter neue Notizen brauchen das nicht. Ist es lückenhaft, gilt das erste.
    let fresh = if to_upload.iter().any(|n| bases.etags.contains_key(&n.id)) {
        let listed = client.list_notes_with_folders().await;
        listed
            .inspect_err(|e| eprintln!("[sync] Listing vor dem Upload fehlgeschlagen: {}", e))
            .ok()
            .filter(|l| l.failed.is_empty())
    } else {
        None
    };
    let snapshot = ServerSnapshot {
        listing: fresh.unwrap_or(listing),
        outdated: outdated
            .iter()
            .filter_map(|(_, etag)| etag.clone())
            .collect(),
        unsent: bases
            .unsent
            .values()
            .flat_map(|u| u.etags.iter().cloned())
            .collect(),
    };

    let mut uploaded_ids: Vec<String> = Vec::new();
    let mut without_put_etag: Vec<(String, Option<String>)> = Vec::new();
    for n in to_upload.into_iter().filter(|n| !unclear.contains(&n.id)) {
        let cached_etag = bases.etags.get(&n.id).cloned();
        let cached_etag = cached_etag.as_deref();
        if snapshot.has_foreign_edit(&n.id, cached_etag) {
            mark_upload_conflict(app, &n, &mut summary, "server_etag_changed");
            continue;
        }
        let dir = client.server_folder(n.folder_name.as_deref());
        let if_match = snapshot.if_match(&n.id, dir, cached_etag);
        let body = match client.note_body(&n) {
            Ok(body) => body,
            Err(e) => {
                summary.upload_failed(app, &n, e);
                continue;
            }
        };
        // Vor dem PUT auf die Platte, die App kann mittendrin enden. Ohne Basis gibt es keinen Konflikt,
        // den es zu klären gäbe.
        // ponytail: schreibt je Upload die ganze `sync_state.json`. Eigene Dateien, falls das bremst.
        if cached_etag.is_some() {
            bases.unsent.entry(n.id.clone()).or_default().body = STANDARD.encode(&body);
            save_bases(app, &bases);
        }
        let saved = client.save_note(&n, body, write_markdown, if_match.as_deref());
        match saved.await {
            Ok((put_etag, mirror)) => {
                // Vor dem Status: Die Notiz liegt jetzt an zwei Plätzen, bis Schritt 6.5 aufräumt.
                let replaced = snapshot.replaced_files(&n.id, dir, cached_etag);
                sync_queue::enqueue_outdated_files(app, &replaced);
                // Ohne Spiegel bleibt sie offen, der nächste Lauf holt ihn nach. Die Notiz selbst kam an.
                let mirrored = mirror.is_ok();
                match mirror {
                    Ok(()) => local_store::mark_synced_if_unchanged(app, &n.id, n.updated_at),
                    Err(e) => summary.upload_failed(app, &n, e),
                }
                // Kein ETag in der PUT-Antwort: das Listing nach der Schleife holt ihn nach.
                if put_etag.is_none() {
                    without_put_etag.push((n.id.clone(), dir.map(str::to_string)));
                }
                bases.set(&n, put_etag);
                uploaded_ids.push(n.id.clone());
                if !mirrored {
                    continue;
                }
                summary.notes_uploaded += 1;
                // Trash-Zustand wird schon lokal geloggt (Op::Trash bei delete_note) — hier nur
                // echte Content-Uploads, sonst doppelt geloggt (Android-Parität NoteUploader).
                if n.trashed_at.is_none() {
                    activity_log::log(
                        app,
                        Op::Upload,
                        Src::Local,
                        Some(&n.id),
                        Some(&n.title),
                        n.folder_name.as_deref(),
                        None,
                        None,
                    );
                }
            }
            // Der Server hat `If-Match` ausgewertet und abgelehnt: dort steht eine Fassung,
            // die diese Änderung nicht kennt. Kein Retry — der nächste Versuch bekäme dieselbe
            // Antwort.
            Err(crate::error::AppError::PreconditionFailed) => {
                mark_upload_conflict(app, &n, &mut summary, "if_match_412");
            }
            Err(e) => summary.upload_failed(app, &n, e),
        }
    }
    // PUT-Antwort ohne ETag (Apache): die Basis sofort per Listing nachholen wie Androids
    // `NoteUploader`, sonst läuft der nächste Upload bis zum nächsten Sync ungeprüft durch.
    let refetch_folders: HashSet<Option<String>> =
        without_put_etag.iter().map(|(_, f)| f.clone()).collect();
    for folder in refetch_folders {
        match client.list_note_etags(folder.as_deref()).await {
            Ok(listed) => {
                for (id, _) in without_put_etag.iter().filter(|(_, f)| *f == folder) {
                    if let Some(e) = listed.get(id) {
                        bases.etags.insert(id.clone(), e.clone());
                    }
                }
            }
            Err(e) => eprintln!(
                "[sync] ETag-Listing nach Upload für Ordner {:?} fehlgeschlagen: {}",
                folder, e
            ),
        }
    }
    // Frisch (wieder-)hochgeladene Notizen aus dem Server-Lösch-Ledger streichen,
    // damit ein alter Tombstone sie nicht beim nächsten Sync wieder „löscht".
    if !uploaded_ids.is_empty() {
        ledger::remove(client, app, &uploaded_ids, retention_ms).await;
    }

    // 6.5 Die alten Dateien verschobener Notizen, sobald die neuen oben sind.
    sync_queue::drain_deletions(client, app, &bases, device_id, retention_ms, &mut summary).await;

    // 7. Asset-Download + GC: fehlende referenzierte Assets nachladen (Referenzmenge aus dem
    // frisch gemergten Korpus), dann unreferenzierte Assets lokal + (guarded) remote aufräumen.
    let final_notes = local_store::list_notes(app);
    let referenced_final = crate::assets::extract_all_referenced(&final_notes);
    let local_names_after: HashSet<String> = crate::assets::list_local(app)
        .unwrap_or_default()
        .into_iter()
        .map(|(n, _)| n)
        .collect();

    let mut asset_download_had_errors = false;
    for name in referenced_final
        .iter()
        .filter(|n| !local_names_after.contains(*n) || damaged.contains(n))
        .filter(|n| server_asset_names.contains(*n))
    {
        match get_asset_with_retry(client, name).await {
            // Auf dem Server nur halb angekommen. Gespeichert gälte es hier für immer als fertig.
            Ok(bytes) if crate::images::matches_name(name, &bytes) == Some(false) => {
                eprintln!("[assets] {} ist auf dem Server unvollständig", name);
                asset_download_had_errors = true;
            }
            Ok(bytes) => {
                if let Err(e) = crate::assets::save_asset(app, name, &bytes) {
                    eprintln!("[assets] Speichern von {} fehlgeschlagen: {}", name, e);
                    asset_download_had_errors = true;
                }
            }
            Err(e) => {
                eprintln!("[assets] Download {} fehlgeschlagen: {}", name, e);
                asset_download_had_errors = true;
            }
        }
    }

    // Guard (Android-Parität allowRemoteSweep): kein Remote-Sweep bei leerem Notizbestand oder
    // wenn die Download-Phase Fehler hatte — sonst löscht ein kaputter Zyklus fremde Assets. Auch
    // nicht, wenn eine Notiz ungelesen blieb: sie kann auf ein Bild zeigen, das hier niemand kennt.
    // Und nicht, wenn das Listing lückenhaft oder verdächtig leer war (Sicherheitswächter 1).
    let allow_remote_sweep = !abort_deletion
        && unreadable.is_empty()
        && !final_notes.is_empty()
        && !asset_download_had_errors;
    // Was nur die Server-Fassung zeigt, ist auch in Gebrauch: Notizen in einem hier nur-lokalen
    // Ordner und die andere Seite eines offenen Konflikts.
    let on_server: Vec<Note> = server_notes
        .into_iter()
        .chain(outdated)
        .map(|(n, _)| n)
        .collect();
    let mut in_use = crate::assets::extract_all_referenced(&on_server);
    // Auf dem Server braucht es kein Bild, das nur Notizen aus local-only-Ordnern zeigen. Hier liegt
    // es sicher: Fehlte es oben und scheiterte der Download, ist `allow_remote_sweep` aus.
    let mut needed_on_server = in_use.clone();
    for n in final_notes.iter().filter(|n| !is_local_only(n)) {
        needed_on_server.extend(crate::assets::extract_asset_names(&n.content));
    }
    in_use.extend(referenced_final);
    let local_mtimes_final = crate::assets::list_local(app).unwrap_or_default();
    let grace_ms = crate::assets::GRACE_MS;
    let (local_to_delete, _) =
        crate::assets::compute_gc_targets(&in_use, &local_mtimes_final, &[], now, false, grace_ms);
    let (_, remote_to_delete) = crate::assets::compute_gc_targets(
        &needed_on_server,
        &[],
        &server_assets,
        now,
        allow_remote_sweep,
        grace_ms,
    );
    for name in &local_to_delete {
        crate::assets::delete_local(app, name);
    }
    for name in &remote_to_delete {
        if let Err(e) = client.delete_asset(name).await {
            eprintln!("[assets] Remote-Löschung {} fehlgeschlagen: {}", name, e);
        }
    }

    // Gemeinsamen Stand sichern; Einträge zu verschwundenen Notizen würden sonst unbegrenzt wachsen. Ein
    // wartender Löschauftrag braucht seinen noch.
    let present: HashSet<&str> = final_notes.iter().map(|n| n.id.as_str()).collect();
    let purged = sync_queue::purged(app);
    bases.retain(|id| present.contains(id) || purged.contains(id));
    save_bases(app, &bases);

    save_last_sync_at(app, now);
    eprintln!(
        "[sync] Abgeschlossen: {} heruntergeladen, {} hochgeladen, {} Konflikte, {} auf Server gelöscht, {} wiederhergestellt",
        summary.notes_downloaded,
        summary.notes_uploaded,
        summary.conflicts_detected,
        summary.notes_deleted_on_server,
        summary.notes_healed
    );
    // Nur protokollieren, wenn der Sync tatsächlich etwas bewegt hat (Android-Parität):
    // ein Leerlauf-Sync soll das Protokoll nicht mit "Sync abgeschlossen" zutapezieren.
    if summary.notes_downloaded + summary.notes_uploaded > 0 {
        activity_log::log(
            app,
            Op::SyncOk,
            Src::Local,
            None,
            None,
            None,
            Some(&format!(
                "downloaded={} uploaded={} conflicts={} deleted={} healed={}",
                summary.notes_downloaded,
                summary.notes_uploaded,
                summary.conflicts_detected,
                summary.notes_deleted_on_server,
                summary.notes_healed
            )),
            None,
        );
    }
    summary
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_note_cache_entry_serde() {
        let now = 1700000000000i64;
        let note = Note::new("Test".to_string(), "tauri-abc".to_string());
        let entry = NoteCacheEntry {
            note: note.clone(),
            last_synced_at: now,
            etag: Some("etag-123".to_string()),
        };

        let json = serde_json::to_string(&entry).unwrap();
        let restored: NoteCacheEntry = serde_json::from_str(&json).unwrap();

        assert_eq!(restored.note.id, note.id);
        assert_eq!(restored.last_synced_at, now);
        assert_eq!(restored.etag.as_deref(), Some("etag-123"));
    }

    #[test]
    fn test_note_cache_entry_no_etag() {
        let entry = NoteCacheEntry {
            note: Note::new("X".to_string(), "tauri-x".to_string()),
            last_synced_at: 0,
            etag: None,
        };
        let json = serde_json::to_string(&entry).unwrap();
        assert!(
            !json.contains("\"etag\""),
            "etag-Feld darf bei None nicht serialisiert werden"
        );
    }

    // ── Konflikt-Parität (Android v2.16.0) ──────────────────────────────────────────────────

    fn note_with(status: SyncStatus, folder: Option<&str>) -> Note {
        let mut n = Note::new("T".to_string(), "tauri-test".to_string());
        n.sync_status = status;
        n.folder_name = folder.map(str::to_owned);
        n
    }

    /// `(Ordner, ETag)` je Datei der Notiz `n`.
    fn snapshot_with(files: &[(Option<&str>, &str)]) -> ServerSnapshot {
        let files = files.iter().map(|(folder, etag)| NoteFile {
            id: "n".to_string(),
            folder: folder.map(str::to_string),
            etag: Some(etag.to_string()),
        });
        ServerSnapshot {
            listing: Listing {
                files: files.collect(),
                failed: Vec::new(),
            },
            outdated: Vec::new(),
            unsent: Vec::new(),
        }
    }

    #[test]
    fn test_foreign_edit_needs_a_base() {
        // Neue Notiz oder verworfene Basis → kein Bezugspunkt, Upload läuft.
        let snap = snapshot_with(&[(None, "\"server\"")]);
        assert!(!snap.has_foreign_edit("n", None));
        assert!(!snap.has_foreign_edit("n", Some("  ")));
        // Auf dem Server nicht vorhanden → es gibt nichts zu überschreiben.
        assert!(!snap.has_foreign_edit("other", Some("\"old\"")));
    }

    #[test]
    fn test_foreign_edit_compares_etags() {
        // Formattoleranz: PUT-Header vs. PROPFIND-getetag darf keinen Phantom-Konflikt geben.
        let snap = snapshot_with(&[(None, "W/\"abc\"")]);
        assert!(!snap.has_foreign_edit("n", Some("\"abc\"")));
        assert!(snap.has_foreign_edit("n", Some("\"old\"")));
    }

    #[test]
    fn test_foreign_edit_in_another_folder() {
        let mut snap = snapshot_with(&[(None, "\"base\""), (Some("Work"), "\"x\"")]);
        assert!(snap.has_foreign_edit("n", Some("\"base\"")));
        // Überholt: der Rest eines Verschiebens.
        snap.outdated.push("\"x\"".to_string());
        assert!(!snap.has_foreign_edit("n", Some("\"base\"")));
    }

    #[test]
    fn test_replaced_files_after_a_move() {
        let snap = snapshot_with(&[(Some("Old"), "\"base\""), (Some("Other"), "\"x\"")]);
        // Am Zielpfad fehlt die Datei → kein If-Match, die alte wird aufgeräumt, eine fremde nicht.
        assert!(snap.listing.lacks("n", Some("New")));
        let folders = |cached| {
            let files = snap.replaced_files("n", Some("New"), cached);
            files
                .into_iter()
                .filter_map(|f| f.folder)
                .collect::<Vec<_>>()
        };
        assert_eq!(folders(Some("\"base\"")), ["Old"]);
        // „Meine behalten" verwirft die Basis und ersetzt alle.
        assert_eq!(folders(None), ["Old", "Other"]);
    }

    #[test]
    fn test_unlisted_folder_is_no_statement() {
        let mut snap = snapshot_with(&[]);
        snap.listing.failed.push("Work".to_string());
        assert!(!snap.listing.lacks("n", Some("Work")));
        assert!(!snap.has_foreign_edit("n", Some("\"old\"")));
    }

    #[test]
    fn test_adopt_server_when_etag_changed_and_local_synced() {
        // Befund B: Server-Fassung mit älterem updated_at (fremdes „Meine behalten").
        let mut local = note_with(SyncStatus::Synced, None);
        local.updated_at = 2_000;
        assert!(should_adopt_server(
            &local,
            1_000,
            Some("\"new\""),
            Some("\"old\"")
        ));
    }

    #[test]
    fn test_adopt_server_never_overwrites_unsaved_local_edit() {
        for status in [
            SyncStatus::Pending,
            SyncStatus::Conflict,
            SyncStatus::LocalOnly,
        ] {
            let mut local = note_with(status, None);
            local.updated_at = 2_000;
            assert!(
                !should_adopt_server(&local, 1_000, Some("\"new\""), Some("\"old\"")),
                "{:?} darf nicht überschrieben werden",
                local.sync_status
            );
        }
    }

    #[test]
    fn test_adopt_server_not_when_etag_unchanged() {
        let mut local = note_with(SyncStatus::Synced, None);
        local.updated_at = 2_000;
        assert!(!should_adopt_server(
            &local,
            1_000,
            Some("W/\"same\""),
            Some("\"same\"")
        ));
    }

    #[test]
    fn test_adopt_server_not_when_timestamps_equal() {
        // Gleicher Zeitstempel = derselbe Stand; ein abweichender ETag ist dann nur eine
        // veraltete Basis und darf kein Re-Download auslösen.
        let mut local = note_with(SyncStatus::Synced, None);
        local.updated_at = 1_000;
        assert!(!should_adopt_server(&local, 1_000, Some("\"new\""), None));
    }

    // ── #128 Regression: unvollständiges Listing darf nie zur Löscherkennung führen ──────────

    #[test]
    fn test_abort_deletion_on_incomplete_listing_even_with_notes() {
        // Ordner-PROPFIND oder ein einzelner GET ist fehlgeschlagen, aber der Rest der Notizen
        // kam durch — genau der Fall, der #128 auslöste. Muss trotzdem abbrechen.
        assert!(should_abort_deletion(false, false, true));
        assert!(should_abort_deletion(false, false, false));
    }

    #[test]
    fn test_abort_deletion_on_empty_server_with_local_notes() {
        // Alter Wächter: 0 Notizen bei gefülltem lokalem Store bleibt abgedeckt.
        assert!(should_abort_deletion(true, true, true));
    }

    #[test]
    fn test_no_abort_on_complete_listing() {
        assert!(!should_abort_deletion(true, false, true));
        assert!(!should_abort_deletion(true, true, false));
    }
}
