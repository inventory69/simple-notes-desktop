//! Auftrag „Verschlüsselung einschalten" (Android: `E2eeMigration`). Solange seine Datei da ist, läuft
//! kein normaler Sync, und Server, Ordner und Nutzer bleiben, wie sie sind.
//!
//! Der Masterkey steht bis zum Abschluss nur hier. Aus `e2ee_key.json` gäbe er in `open_target` den
//! Sync gegen den halb gefüllten Ordner frei, und der hielte fehlende Notizen für gelöscht.
//!
//! [`start`], [`resume`] und [`cancel`] laufen unter `SyncLockState`. Die App ruft [`turn_on`], [`run`] und
//! [`cancel_now`]: Sie nehmen den Lock, halten eine laufende Kopie an und sagen, was zu fragen ist.

use crate::activity_log::{self, Op, Src};
use crate::crypto::{generate_master_key, CryptoError, Marker, KEY_BYTES};
use crate::error::{AppError, Result};
use crate::folders::FolderMeta;
use crate::models::{DeletionLedger, Note, SyncStatus};
use crate::store::{remove_if_present, replace_file};
use crate::sync_queue::{self, PendingDeletion};
use crate::webdav::{etags_match, Dir, File, NoteFile, StrictClient, WebDavClient};
use crate::{assets, e2ee, local_store, lock_recover, scheduler, sync_engine, SyncLockState};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::io::ErrorKind;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;
use std::time::Duration;
use tauri::{AppHandle, Emitter, Manager, Runtime};

const JOB_FILE: &str = "e2ee_migration.json";

/// So oft wird nachgebessert, bevor der Auftrag auf den nächsten Versuch wartet.
const ROUNDS: usize = 3;

/// So schnell hält eine laufende Kopie an.
const HALT_CHECK: Duration = Duration::from_millis(200);

/// Namen wie Android (`MigrationPhase`). `SWITCHING` fehlt: Lokal stellt hier erst der Abschluss um.
#[derive(Clone, Copy, Debug, PartialEq, PartialOrd, Serialize, Deserialize)]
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

/// Der offene Auftrag. Eine unlesbare Datei ist ein Fehler, nie „kein Auftrag". Ebenso ein Schlüssel,
/// der nicht zum Marker passt: Was er verschlüsselt, könnte niemand mehr lesen.
pub fn load(app: &AppHandle<impl Runtime>) -> Result<Option<Migration>> {
    let bytes = match std::fs::read(job_path(app)?) {
        Ok(bytes) => bytes,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(storage(e)),
    };
    let job: Migration = serde_json::from_slice(&bytes).map_err(storage)?;
    let marker = Marker::parse(&job.marker).map_err(storage)?;
    marker.verify(&job.key).map_err(storage)?;
    Ok(Some(job))
}

pub fn save(app: &AppHandle<impl Runtime>, job: &Migration) -> Result<()> {
    let json = serde_json::to_vec(job).map_err(storage)?;
    replace_file(&job_path(app)?, &json, true).map_err(storage)
}

/// Auftrag samt Schlüssel löschen. Zuerst die `.tmp` eines abgebrochenen Schreibens, auch darin kann er
/// stehen: Scheitert das, bleibt der Auftrag und mit ihm die Sperre.
fn discard(app: &AppHandle<impl Runtime>) -> Result<()> {
    let path = job_path(app)?;
    remove_if_present(&path.with_extension("tmp")).map_err(storage)?;
    remove_if_present(&path).map_err(storage)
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

// ── Beginnen ────────────────────────────────────────────────────────────────

/// Was der Nutzer nach einer Rückfrage bestätigt hat, siehe [`Question`].
#[derive(Clone, Copy, Default, Deserialize)]
#[serde(default)]
pub struct Confirmed {
    /// Nach [`AppError::E2eeLeftover`]: den alten verschlüsselten Ordner löschen.
    pub replace_leftover: bool,
    /// Nach [`AppError::E2eeImagesMissing`]: ohne diese Bilder weitermachen.
    pub skip_missing_images: bool,
    /// Nach [`AppError::E2eeUnproven`]: die unfertige Kopie löschen.
    pub delete_unproven: bool,
    /// Der Server ist weg: den Auftrag nur auf diesem Computer verwerfen.
    pub only_here: bool,
}

/// Verschlüsselung einschalten: prüfen, normal synchronisieren, Auftrag speichern, Ordner und Marker
/// anlegen. Kopiert wird erst mit [`resume`]. Bis zum Auftrag ist bei einem Fehler nichts passiert,
/// danach geht es mit [`resume`] weiter oder mit [`cancel`] zurück.
pub async fn start(
    app: &AppHandle<impl Runtime>,
    passphrase: String,
    recovery_code: String,
    confirmed: Confirmed,
) -> Result<()> {
    let (client, username) = crate::saved_account(app)?;
    check(&client, app, confirmed).await?;

    // Leert die Warteschlange und holt, was andere Geräte geschrieben haben. Mit Auftrag geht das
    // nicht mehr.
    let device_id = crate::get_or_create_device_id(app, &app.state())?;
    let retention = crate::TRASH_RETENTION_MS;
    let summary = sync_engine::run_sync(&client, app, &device_id, retention).await;
    summary.emit(app);
    if let Some(e) = summary.gate_error {
        return Err(e);
    }
    ensure_no_conflicts(app)?;

    let key = generate_master_key()?;
    let create = move || Marker::create(&key, &passphrase, &recovery_code);
    let marker = tokio::task::spawn_blocking(create).await;
    let job = Migration {
        target: client.e2ee_marker_url(),
        username,
        phase: Phase::Prepared,
        marker: marker.map_err(storage)??,
        key,
        copied: HashMap::new(),
        deletions: None,
    };
    begin(app, job, confirmed.replace_leftover).await
}

/// Strenge Vorprüfung, liest nur. Nennt alle Notizen, an denen es liegt.
pub async fn check(
    client: &WebDavClient,
    app: &AppHandle<impl Runtime>,
    confirmed: Confirmed,
) -> Result<()> {
    // Zuerst die normale Sperre: Verschlüsselt dieses Gerät den Ordner schon und nur der Marker fehlt,
    // ist `{sync_folder}-e2ee/` kein Rest, sondern der aktuelle Stand.
    let encrypted = e2ee::open_target(client, app).await?.encrypted();
    // Der Schlüssel entsteht erst später, für die Adressen reicht ein leerer.
    let target = client.with_key(Vec::new()).strict()?;
    if encrypted || target.marker().await?.is_some() {
        return Err(AppError::E2eeAlreadyOn);
    }
    if !confirmed.replace_leftover {
        ensure_free(&target).await?;
    }
    ensure_no_conflicts(app)?;

    let source = Source::read(app, &client.strict()?, &[]).await?;
    if confirmed.skip_missing_images {
        return Ok(());
    }
    let mut notes = local_store::list_notes(app);
    notes.retain(|n| {
        n.sync_status != SyncStatus::DeletedOnServer
            && !local_store::is_local_only(app, n.folder_name.as_deref())
    });
    notes.extend(source.notes.into_iter().map(|(_, note)| note));
    notes.retain(|n| {
        let mut names = assets::extract_asset_names(&n.content).into_iter();
        names.any(|name| !source.images.contains(&name) && !assets::is_cached(app, &name))
    });
    if notes.is_empty() {
        return Ok(());
    }
    Err(AppError::E2eeImagesMissing(titles(&notes)))
}

/// Auftrag speichern, erst danach die erste Anfrage dafür.
pub async fn begin(
    app: &AppHandle<impl Runtime>,
    job: Migration,
    replace_leftover: bool,
) -> Result<()> {
    // Ein offener verlöre hier seinen Schlüssel.
    ensure_none(app)?;
    // Die Einstellungen können sich seit der Prüfung geändert haben, erst der Auftrag hält sie fest.
    let ready = save(app, &job).and_then(|()| target_of(app, &job));
    if let Err(e) = ready {
        // Auf dem Server ist noch nichts, also darf hier auch nichts sperren.
        if let Err(e) = discard(app) {
            eprintln!("[e2ee] {e}");
        }
        return Err(e);
    }
    claim(app, job, replace_leftover).await.map(drop)
}

/// Ordner und Marker anlegen, oder nachsehen, ob es noch die eigenen sind. Danach darf kopiert werden.
pub async fn claim(
    app: &AppHandle<impl Runtime>,
    mut job: Migration,
    replace_leftover: bool,
) -> Result<Migration> {
    let target = target_of(app, &job)?.with_key(job.key.to_vec()).strict()?;
    let found = target.marker().await?;
    if job.phase == Phase::Prepared && found.is_none() {
        if replace_leftover {
            // Der Ordner zuletzt: Solange er da ist, kann kein anderes Gerät anfangen.
            target.remove_dir(Dir::Assets).await?;
            target.remove_dir(Dir::Notes).await?;
        }
        ensure_free(&target).await?;
        if let Err(e) = target.create_dir(Dir::Notes).await {
            // Ein anderes Gerät war schneller, oder nur die Antwort ging verloren. Beides sieht gleich aus.
            ensure_free(&target).await?;
            return Err(e);
        }
        advance(app, &mut job, Phase::Claimed)?;
    }
    match found {
        Some(text) if text == job.marker => {}
        // Abgeschnitten, das lässt hacdias/webdav nach einem abgebrochenen PUT liegen. Ist es der Anfang
        // eines fremden, hat das andere Gerät noch nichts kopiert und sieht dann diesen.
        Some(text) if job.phase != Phase::Prepared && job.marker.starts_with(&text) => {
            target.rewrite_marker(&job.marker).await?;
        }
        Some(text) => return Err(replaced_by(app, &text)),
        None if job.phase == Phase::Claimed => {
            let empty = target.list(Dir::Notes).await?.is_some_and(|e| e.is_empty());
            if !empty || target.list(Dir::Assets).await?.is_some() {
                return Err(AppError::E2eeTargetGone);
            }
            target.create_marker(&job.marker).await?;
        }
        None => return Err(AppError::E2eeTargetGone),
    }
    if job.phase < Phase::Source {
        advance(app, &mut job, Phase::Source)?;
    }
    Ok(job)
}

fn advance(app: &AppHandle<impl Runtime>, job: &mut Migration, phase: Phase) -> Result<()> {
    job.phase = phase;
    save(app, job)?;
    update(app, |p| {
        (p.phase, p.done, p.total) = (Some(phase), 0, 0);
    });
    Ok(())
}

/// Auf dem Server steht ein anderer Marker. Ist es wirklich einer, gehört der Ordner einem anderen
/// Gerät: Der Auftrag ist hinfällig, und es gilt die normale Sperre. Eine Anmeldeseite mit 200 ist
/// keiner, mit dem Auftrag ginge sonst der einzige Schlüssel verloren.
fn replaced_by(app: &AppHandle<impl Runtime>, marker: &str) -> AppError {
    if let Err(e @ CryptoError::Invalid(_)) = Marker::parse(marker) {
        return e.into();
    }
    match discard(app) {
        Ok(()) => AppError::E2eeBlocked,
        Err(e) => e,
    }
}

/// Der eigene Marker steht noch da, seit [`claim`] hat ihn niemand entfernt oder ersetzt.
async fn ensure_ours(
    app: &AppHandle<impl Runtime>,
    target: &StrictClient,
    job: &Migration,
) -> Result<()> {
    match target.marker().await? {
        Some(text) if text == job.marker => Ok(()),
        Some(text) => Err(replaced_by(app, &text)),
        None => Err(AppError::E2eeTargetGone),
    }
}

// ── Kopieren ────────────────────────────────────────────────────────────────

/// Den offenen Auftrag bis zum Ende ausführen, auch nach jedem Fehler und jedem Neustart. Der lokale
/// Bestand und `{sync_folder}/` bleiben bis zum Abschluss, wie sie sind. `replace_leftover` wie in
/// [`Confirmed`].
pub async fn resume(app: &AppHandle<impl Runtime>, replace_leftover: bool) -> Result<()> {
    let Some(job) = load(app)? else {
        return Ok(());
    };
    let mut job = claim(app, job, replace_leftover).await?;
    let client = target_of(app, &job)?;
    let target = client.with_key(job.key.to_vec()).strict()?;

    let ledger = match target.deletions().await {
        // Schon veröffentlicht, vielleicht vor Monaten: Der Auftrag kann aus einer zurückgespielten
        // Sicherung stammen. Andere Geräte schreiben dort längst, also nur noch beitreten.
        Ok(Some(ledger)) => ledger,
        Ok(None) => publish(app, &mut job, &client.strict()?, &target).await?,
        // Der eigene Versuch kam nur halb an. Vor PUBLISH ist sie nie von hier.
        Err(AppError::Crypto(_) | AppError::ParseError(_)) if job.phase == Phase::Publish => {
            publish(app, &mut job, &client.strict()?, &target).await?
        }
        Err(e) => return Err(e),
    };
    e2ee::enter_own(&client, app, &job.key, ledger, job.copied).await?;
    discard(app)?;
    let op = Op::EncryptionOn;
    activity_log::log(app, op, Src::Local, None, None, None, None, None);
    Ok(())
}

/// Alles kopieren und prüfen, dann die Löschliste: Ab ihr dürfen andere Geräte beitreten.
async fn publish(
    app: &AppHandle<impl Runtime>,
    job: &mut Migration,
    from: &StrictClient,
    target: &StrictClient,
) -> Result<DeletionLedger> {
    if job.phase != Phase::Publish {
        let ledger = copy(app, job, from, target).await?;
        ensure_ours(app, target, job).await?;
        job.deletions = Some(serde_json::to_string_pretty(&ledger).map_err(storage)?);
        // Vor dem PUT: Daran erkennt `cancel`, dass es zu spät ist.
        advance(app, job, Phase::Publish)?;
    }
    let text = job.deletions.clone();
    let text = text.ok_or_else(|| storage("the deletion list is missing"))?;
    target.write(&File::Deletions, text.into_bytes()).await?;
    ensure_ours(app, target, job).await?;
    let ledger = target.deletions().await?;
    ledger.ok_or_else(|| AppError::FolderNotFound("deletions.json".to_string()))
}

/// Kopieren, bis alles lesbar im neuen Ordner steht und sich der alte nicht mehr ändert. Gibt die
/// Löschliste für den neuen zurück.
async fn copy(
    app: &AppHandle<impl Runtime>,
    job: &mut Migration,
    from: &StrictClient,
    target: &StrictClient,
) -> Result<DeletionLedger> {
    let mut source = Source::read(app, from, &[]).await?;
    let mut plan = make_plan(app, job, &source)?;
    // Von einem früheren Versuch. Ob es noch stimmt, sagt die Prüfung.
    let notes = target.list_notes().await?.ok_or(AppError::E2eeTargetGone)?;
    let mut present: BTreeSet<File> = notes.into_iter().map(|f| File::Note(f.id)).collect();
    // Inzwischen gelöscht oder verschoben. Halb angekommen hielte so eine Datei den Abschluss an.
    let mut stale: Vec<File> = present.iter().cloned().collect();
    stale.retain(|file| !plan.contains_key(file));
    let images = target.list(Dir::Assets).await?;
    let mut images_dir = images.is_some();
    present.extend(images.into_iter().flatten().map(|e| File::Asset(e.name)));

    let mut open: BTreeSet<File> = plan.keys().cloned().collect();
    for _ in 0..ROUNDS {
        ensure_ours(app, target, job).await?;
        // Vor dem ersten Schreiben gespeichert, damit `copied` nie weniger weiß als der Server.
        advance(app, job, Phase::Copy)?;
        if !images_dir {
            target.create_dir(Dir::Assets).await?;
            images_dir = true;
        }
        for file in &stale {
            target.remove(file).await?;
        }
        let due: Vec<&File> = open.iter().filter(|f| !present.contains(f)).collect();
        for (i, file) in due.iter().enumerate() {
            count(app, plan.len(), due.len() - i);
            let content = match file {
                File::Asset(name) => image(app, from, name).await?,
                _ => plan[file].clone(),
            };
            target.write(file, content).await?;
        }
        count(app, plan.len(), 0);
        present.clear();
        advance(app, job, Phase::Verify)?;

        let mut wrong = BTreeSet::new();
        let unchecked = open.len();
        for (i, file) in open.into_iter().enumerate() {
            count(app, plan.len(), unchecked - i);
            let complete = match target.read(&file).await {
                // Ein Bild, das sich entschlüsseln lässt, ist vollständig.
                Ok(Some(found)) => matches!(file, File::Asset(_)) || found == plan[&file],
                Ok(None) | Err(AppError::Crypto(_)) => false,
                Err(e) => return Err(e),
            };
            if !complete {
                wrong.insert(file);
            }
        }
        count(app, plan.len(), 0);
        // Ein Handy, das beim Marker mitten im Sync war, kann noch geschrieben haben. Was hier inzwischen
        // getippt wurde, zählt dagegen nicht, das lädt der erste Sync danach hoch.
        stale.clear();
        let now = Source::read(app, from, &source.notes).await?;
        if now != source {
            let next = make_plan(app, job, &now)?;
            let changed = next
                .iter()
                .filter(|(file, text)| plan.get(file) != Some(text));
            wrong.extend(changed.map(|(file, _)| file.clone()));
            wrong.retain(|file| next.contains_key(file));
            stale.extend(plan.into_keys().filter(|file| !next.contains_key(file)));
            (source, plan) = (now, next);
        }
        if wrong.is_empty() && stale.is_empty() {
            return deletions(app, source.deletions, &plan);
        }
        open = wrong;
    }
    let error = format!("The encrypted copy is still incomplete after {ROUNDS} attempts");
    Err(AppError::WebDav(error))
}

/// `{sync_folder}/`, streng gelesen.
#[derive(PartialEq)]
struct Source {
    notes: Vec<(NoteFile, Note)>,
    folders: Vec<FolderMeta>,
    deletions: DeletionLedger,
    /// Namen in `{sync_folder}-assets/`.
    images: BTreeSet<String>,
}

impl Source {
    /// Nennt alle Dateien, die da, aber nicht lesbar sind. `known`: vom letzten Lesen, was denselben ETag
    /// hat, wird nicht noch einmal geholt.
    async fn read(
        app: &AppHandle<impl Runtime>,
        client: &StrictClient,
        known: &[(NoteFile, Note)],
    ) -> Result<Self> {
        let files = client.list_notes().await?;
        let files = files.ok_or_else(|| AppError::FolderNotFound("sync folder".to_string()))?;
        let mut unreadable = Vec::new();
        let mut notes = Vec::new();
        for file in files {
            // ponytail: O(n²), aber ohne Request je Notiz. Ab einigen tausend Notizen eine HashMap.
            let same = known.iter().find(|(f, _)| f.etag.is_some() && *f == file);
            if let Some(same) = same {
                notes.push(same.clone());
                continue;
            }
            let note = client.note(&file).await.map(Some);
            let name = || file_name(app, &file);
            if let Some(note) = readable(note, name, &mut unreadable)? {
                notes.push((file, note));
            }
        }
        let folders = client.folders().await;
        let folders = readable(folders, || "folders.json".to_string(), &mut unreadable)?;
        let deletions = client.deletions().await;
        let deletions = readable(deletions, || "deletions.json".to_string(), &mut unreadable)?;
        if !unreadable.is_empty() {
            return Err(AppError::E2eeSourceUnreadable(quoted(unreadable)));
        }
        let images = client.list(Dir::Assets).await?.unwrap_or_default();
        Ok(Self {
            notes,
            folders: folders.unwrap_or_default(),
            deletions: deletions.unwrap_or_default(),
            images: images.into_iter().map(|e| e.name).collect(),
        })
    }
}

/// Eine Datei, die da, aber nicht zu verstehen ist, kommt mit Namen in `unreadable`.
fn readable<T>(
    result: Result<Option<T>>,
    name: impl FnOnce() -> String,
    unreadable: &mut Vec<String>,
) -> Result<Option<T>> {
    match result {
        Err(AppError::ParseError(_)) => {
            unreadable.push(name());
            Ok(None)
        }
        result => result,
    }
}

/// Was im neuen Ordner stehen soll. Bilder ohne Inhalt, den holt erst [`image`]. Merkt in `copied`, welche
/// Texte aus dem lokalen Stand kommen.
fn make_plan(
    app: &AppHandle<impl Runtime>,
    job: &mut Migration,
    source: &Source,
) -> Result<BTreeMap<File, Vec<u8>>> {
    let bases = sync_engine::load_bases(app);
    let queue = sync_queue::all_deletions(app);
    let purged = sync_queue::purged(app);
    let private = |n: &Note| local_store::is_local_only(app, n.folder_name.as_deref());
    let local: HashMap<String, Note> = local_store::list_notes(app)
        .into_iter()
        .filter(|n| !purged.contains(&n.id))
        .map(|n| (n.id.clone(), n))
        .collect();

    let mut notes: BTreeMap<&str, &Note> = BTreeMap::new();
    let mut etags = HashMap::new();
    for (file, note) in &source.notes {
        let same_folder =
            |d: &PendingDeletion| e2ee::same_folder(d.folder.as_deref(), file.folder.as_deref());
        // Gerade erst in einen nur lokalen Ordner geschoben: Diese Datei räumt die Warteschlange weg.
        let leaving = local.get(&note.id).is_some_and(&private)
            && queue.iter().any(|d| d.id == note.id && same_folder(d));
        // Hier endgültig gelöscht, dort aber inzwischen bearbeitet: Dann kommt sie mit, und der erste Sync
        // danach verschont sie wie sonst auch.
        let gone = purged.contains(&note.id)
            && (!bases.knows(&note.id)
                || sync_queue::is_own_version(&bases, &queue, file)
                || bases.knows_text(note));
        // Halb verschoben liegt sie an zwei Plätzen, dann gilt die neuere.
        let older = notes.get(note.id.as_str());
        let older = older.is_some_and(|n| n.updated_at > note.updated_at);
        if !gone && !leaving && !older {
            notes.insert(&note.id, note);
            etags.insert(&note.id, file.etag.as_deref());
        }
    }
    job.copied.retain(|id, _| !notes.contains_key(id.as_str()));
    for (id, mine) in &local {
        // Im Konflikt entscheidet der Nutzer, bis dahin gilt die Fassung vom Server.
        let stays = matches!(
            mine.sync_status,
            SyncStatus::Conflict | SyncStatus::DeletedOnServer
        );
        if stays || private(mine) {
            continue;
        }
        let from_here = match notes.get(id.as_str()) {
            // Sonst hat sie dort seit dem letzten Sync jemand geändert. Den Abgleich macht der Abschluss.
            Some(theirs) => {
                let unchanged = match etags[id] {
                    Some(etag) => etags_match(Some(etag), bases.etags.get(id).map(String::as_str)),
                    // Server ohne ETags: Dann zählen Text und Zeit.
                    None => {
                        bases.texts.get(id) == Some(&theirs.text_hash())
                            && theirs.updated_at <= mine.updated_at
                    }
                };
                unchanged || e2ee::same_note(mine, theirs)
            }
            // Dort gerade endgültig gelöscht, das entfernt sie wie sonst auch hier.
            None => {
                let mut records = source.deletions.deleted_notes.iter();
                let deleted = records.any(|r| r.id == *id && r.deleted_at >= mine.updated_at);
                mine.sync_status != SyncStatus::Synced || !deleted
            }
        };
        if from_here {
            job.copied.insert(id.clone(), mine.text_hash());
            notes.insert(id, mine);
        }
    }

    let mut files = BTreeMap::new();
    for (id, note) in notes {
        for name in assets::extract_asset_names(&note.content) {
            let here = !private(note) && assets::is_cached(app, &name);
            if here || source.images.contains(&name) {
                files.insert(File::Asset(name), Vec::new());
            } else {
                // Schon vorher verloren. Hat es ein anderes Gerät noch, lädt es das nach dem Beitritt hoch.
                eprintln!("[e2ee] image {name} is missing, continuing without it");
            }
        }
        let text = serde_json::to_vec_pretty(&e2ee::with_status(note, SyncStatus::Synced));
        files.insert(File::Note(id.to_string()), text.map_err(storage)?);
    }
    let folders = local_store::folders_for_new_target(app, source.folders.clone());
    let folders = serde_json::to_vec_pretty(&folders).map_err(storage)?;
    files.insert(File::Folders, folders);
    Ok(files)
}

/// Inhalt eines Bildes, von hier oder aus `{sync_folder}-assets/`.
async fn image(app: &AppHandle<impl Runtime>, from: &StrictClient, name: &str) -> Result<Vec<u8>> {
    if assets::is_cached(app, name) {
        let bytes = std::fs::read(assets::asset_path(app, name)?);
        return bytes.map_err(|e| AppError::Io(e.to_string()));
    }
    let bytes = from.read(&File::Asset(name.to_string())).await?;
    bytes.ok_or_else(|| AppError::WebDav(format!("{name} was removed while copying")))
}

/// Löschliste für den neuen Ordner. Androids strenger Leser lehnt sie ohne Version und mit leeren Feldern
/// ab. Was dort liegt, ist nicht gelöscht.
fn deletions(
    app: &AppHandle<impl Runtime>,
    mut ledger: DeletionLedger,
    plan: &BTreeMap<File, Vec<u8>>,
) -> Result<DeletionLedger> {
    let device_id = crate::get_or_create_device_id(app, &app.state())?;
    ledger.version = 1;
    ledger
        .deleted_notes
        .retain(|r| !r.id.trim().is_empty() && !plan.contains_key(&File::Note(r.id.clone())));
    for record in &mut ledger.deleted_notes {
        record.deleted_at = record.deleted_at.max(0);
        if record.device_id.trim().is_empty() {
            record.device_id = device_id.clone();
        }
    }
    Ok(ledger)
}

// ── Abbrechen ───────────────────────────────────────────────────────────────

/// Zurück zum Klartext, der nie weg war. Löscht auf dem Server nur die eigene, unfertige Kopie, zuletzt
/// den Auftrag. Ist die Kopie nicht nachweislich die eigene, bleibt sie, und nur der Auftrag geht.
///
/// `delete_unproven`: nach [`AppError::E2eeUnproven`] bestätigt.
pub async fn cancel(app: &AppHandle<impl Runtime>, delete_unproven: bool) -> Result<()> {
    let job = match load(app) {
        Ok(None) => return Ok(()),
        // Noch kein Anspruch auf irgendetwas dort.
        Ok(Some(job)) if job.phase == Phase::Prepared => return discard(app),
        Ok(job) => job,
        Err(e) => {
            eprintln!("[e2ee] {e}");
            None
        }
    };
    let client = match &job {
        Some(job) => target_of(app, job)?,
        None => match crate::saved_account(app) {
            // Auch die Einstellungen sind weg: Es gibt keinen Server, auf dem etwas aufzuräumen wäre.
            Err(AppError::NotConnected) => return discard(app),
            account => account?.0,
        },
    };
    // Die Adressen brauchen den Schlüssel nicht, nur das Layout.
    let target = client.with_key(Vec::new()).strict()?;
    let found = target.marker().await?;
    let entries = target.list(Dir::Notes).await?;
    // 404 auf alles schickt auch ein Proxy, hinter dem der Server gerade fehlt. Danach wäre der Schlüssel
    // weg, der Marker aber noch da, und kein Gerät käme mehr hinein.
    if entries.is_none() && client.strict()?.list(Dir::Notes).await?.is_none() {
        return Err(AppError::FolderNotFound("sync folder".to_string()));
    }
    // Mit der Löschliste können andere Geräte beitreten.
    let published = entries.iter().flatten().any(|e| e.name == "deletions.json");
    let remove = match (&job, &found) {
        // Auch abgeschnitten, sonst sperrte er die anderen Geräte für immer.
        (Some(job), Some(text)) if job.marker.starts_with(text.as_str()) => {
            if published || job.phase == Phase::Publish {
                return Err(AppError::E2eeCancelTooLate);
            }
            true
        }
        // Zweiter Versuch, der Ordner ist schon weg. Ohne ihn benutzt niemand die Bilder.
        (Some(job), None) => entries.is_none() && job.phase > Phase::Claimed,
        (None, Some(_)) if !published && !delete_unproven => return Err(AppError::E2eeUnproven),
        (None, Some(_)) => !published,
        _ => false,
    };
    if remove {
        target.remove_dir(Dir::Notes).await?;
        target.remove_dir(Dir::Assets).await?;
    }
    discard(app)
}

// ── In der App ──────────────────────────────────────────────────────────────

/// Neben dem Auftrag auf der Platte. Nach einem Neustart zählt der nächste Lauf neu.
#[derive(Default)]
pub struct MigrationState {
    progress: Mutex<Progress>,
    /// „Cancel" wartet auf den Lock, der laufende Auftrag soll ihn hergeben.
    cancelling: AtomicBool,
}

/// Stand des offenen Auftrags für die Oberfläche.
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct Progress {
    pub running: bool,
    /// `None`: Der Auftrag ist unlesbar, weiter geht es nur mit „Cancel".
    pub phase: Option<Phase>,
    /// Dateien, Bilder eingeschlossen: in `COPY` hochgeladen, in `VERIFY` geprüft.
    pub done: usize,
    pub total: usize,
    /// Woran der letzte Lauf scheiterte. Offline angehalten ist kein Fehler.
    pub error: Option<String>,
    /// Die Frage dazu, siehe [`Question::ask`].
    pub ask: Option<&'static str>,
}

/// Rückfrage statt eines Fehlers. Nach dem Ja derselbe Befehl noch einmal.
#[derive(Debug, PartialEq, Serialize)]
pub struct Question {
    /// Feld in [`Confirmed`], das dann `true` ist.
    pub ask: &'static str,
    /// Was der Grund ist.
    pub text: String,
}

impl Question {
    fn about(e: &AppError) -> Option<Self> {
        let ask = match e {
            AppError::E2eeLeftover => "replace_leftover",
            AppError::E2eeImagesMissing(_) => "skip_missing_images",
            AppError::E2eeUnproven => "delete_unproven",
            _ => return None,
        };
        let text = e.to_string();
        Some(Self { ask, text })
    }
}

/// `None`: kein Auftrag. Ohne Request.
pub fn progress(app: &AppHandle<impl Runtime>) -> Option<Progress> {
    let phase = match load(app) {
        Ok(None) => return None,
        Ok(Some(job)) => Some(job.phase),
        Err(_) => None,
    };
    let known = lock_recover(&app.state::<MigrationState>().progress).clone();
    Some(Progress { phase, ..known })
}

fn update(app: &AppHandle<impl Runtime>, change: impl FnOnce(&mut Progress)) {
    let state = app.state::<MigrationState>();
    let now = {
        let mut progress = lock_recover(&state.progress);
        change(&mut progress);
        progress.clone()
    };
    let _ = app.emit("e2ee-progress", now);
}

fn count(app: &AppHandle<impl Runtime>, total: usize, left: usize) {
    update(app, |p| (p.done, p.total) = (total - left, total));
}

/// Der Auftrag ist weg, fertig oder verworfen.
fn forget_progress(app: &AppHandle<impl Runtime>) {
    *lock_recover(&app.state::<MigrationState>().progress) = Progress::default();
    let _ = app.emit("e2ee-progress", None::<Progress>);
}

/// „Turn on". `None`: Der Auftrag steht, alles Weitere macht [`run`].
pub async fn turn_on(
    app: &AppHandle<impl Runtime>,
    passphrase: String,
    recovery_code: String,
    confirmed: Confirmed,
) -> Result<Option<Question>> {
    let lock = app.state::<SyncLockState>();
    let _guard = lock.0.lock().await;
    if scheduler::online_client(app).is_none() {
        return Err(AppError::NotConnected);
    }
    // Ein offener hat eine andere Passphrase. Steht nachher einer, ist es dieser.
    ensure_none(app)?;
    match start(app, passphrase, recovery_code, confirmed).await {
        Err(e) if ensure_none(app).is_ok() => Question::about(&e).map(Some).ok_or(e),
        // Woran es danach noch hing, merkt der erste Lauf auch, und er fragt dann.
        _ => Ok(None),
    }
}

/// Vor jedem normalen Sync: einen offenen Auftrag fortsetzen, bis er fertig ist, scheitert oder
/// angehalten wird. `Ok`: Es gibt keinen mehr. Der Aufrufer hält den `SyncLockState`.
pub async fn run(app: &AppHandle<impl Runtime>, replace_leftover: bool) -> Result<()> {
    let phase = match load(app) {
        Ok(None) => return Ok(()),
        Ok(Some(job)) => Some(job.phase),
        Err(e) => {
            eprintln!("[e2ee] {e}");
            return Err(AppError::E2eeMigrating);
        }
    };
    update(app, |p| {
        *p = Progress {
            running: true,
            phase,
            ..Default::default()
        };
    });
    // Abgebrochen wird mitten in einer Anfrage, wie bei einem Absturz.
    let result = tokio::select! {
        biased;
        () = halted(app) => Err(AppError::E2eeMigrating),
        result = resume(app, replace_leftover) => result,
    };
    match result {
        // Auch bei einem fremden Marker ist er weg. Dann meldet der Sync danach die normale Sperre.
        Err(e) if !matches!(load(app), Ok(None)) => {
            let failed = !matches!(e, AppError::E2eeMigrating);
            let error = failed.then(|| e.to_string());
            if let Some(error) = &error {
                let op = Op::SyncFail;
                activity_log::log(app, op, Src::Local, None, None, None, None, Some(error));
            }
            update(app, |p| {
                p.running = false;
                p.error = error;
                p.ask = Question::about(&e).map(|q| q.ask);
            });
            Err(e)
        }
        _ => {
            forget_progress(app);
            Ok(())
        }
    }
}

/// Endet, sobald der Nutzer abbricht oder offline geht.
async fn halted(app: &AppHandle<impl Runtime>) {
    let state = app.state::<MigrationState>();
    while !state.cancelling.load(Ordering::Relaxed) && scheduler::online_client(app).is_some() {
        tokio::time::sleep(HALT_CHECK).await;
    }
}

/// „Cancel", auch mitten im Kopieren. `None`: Der Auftrag ist weg.
///
/// Ist der Server für immer weg, führt nur `only_here` heraus. Davor wird es immer erst mit ihm versucht:
/// Ein liegen gebliebener Marker sperrt alle anderen Geräte. Lokal geht dabei in keiner Phase etwas
/// verloren. Kommt der Server zurück, gilt die normale Sperre, und falls andere Geräte schon beitreten
/// konnten, hilft die Passphrase.
pub async fn cancel_now(
    app: &AppHandle<impl Runtime>,
    confirmed: Confirmed,
) -> Result<Option<Question>> {
    if scheduler::is_offline(app) {
        return Err(AppError::NotConnected);
    }
    let state = app.state::<MigrationState>();
    state.cancelling.store(true, Ordering::Relaxed);
    let lock = app.state::<SyncLockState>();
    let _guard = lock.0.lock().await;
    state.cancelling.store(false, Ordering::Relaxed);
    // Während des Wartens fertig geworden.
    let encrypts = |c: &WebDavClient| sync_engine::encrypts(app, &c.e2ee_marker_url());
    if ensure_none(app).is_ok() && crate::saved_account(app).is_ok_and(|(c, _)| encrypts(&c)) {
        return Err(AppError::E2eeCancelTooLate);
    }

    match cancel(app, confirmed.delete_unproven).await {
        Ok(()) => {}
        // Der Server hat geantwortet, oder hier lässt sich nichts löschen.
        Err(
            e @ (AppError::E2eeCancelTooLate | AppError::E2eeUnproven | AppError::StorageError(_)),
        ) => return Question::about(&e).map(Some).ok_or(e),
        Err(e) if confirmed.only_here => {
            eprintln!("[e2ee] cancelled only on this computer: {e}");
            discard(app)?;
        }
        Err(e) => {
            return Ok(Some(Question {
                ask: "only_here",
                text: e.to_string(),
            }))
        }
    }
    forget_progress(app);
    Ok(None)
}

// ── Gemeinsames ─────────────────────────────────────────────────────────────

/// Client für das Ziel des Auftrags, mit den Zugangsdaten von jetzt: Das Passwort darf sich ändern.
fn target_of(app: &AppHandle<impl Runtime>, job: &Migration) -> Result<WebDavClient> {
    let (client, username) = crate::saved_account(app)?;
    if client.e2ee_marker_url() != job.target || username != job.username {
        return Err(AppError::E2eeOtherTarget);
    }
    Ok(client)
}

async fn ensure_free(target: &StrictClient) -> Result<()> {
    for dir in [Dir::Notes, Dir::Assets] {
        if target.list(dir).await?.is_some() {
            return Err(AppError::E2eeLeftover);
        }
    }
    Ok(())
}

fn ensure_no_conflicts(app: &AppHandle<impl Runtime>) -> Result<()> {
    let mut notes = local_store::list_notes(app);
    notes.retain(|n| n.sync_status == SyncStatus::Conflict);
    if notes.is_empty() {
        return Ok(());
    }
    Err(AppError::E2eeConflicts(titles(&notes)))
}

/// Titel der Notizen, jede einmal. Ohne Titel die ID.
fn titles(notes: &[Note]) -> String {
    let title = |n: &Note| match n.title.trim() {
        "" => n.id.clone(),
        title => title.to_string(),
    };
    let by_id: BTreeMap<&str, String> = notes.iter().map(|n| (n.id.as_str(), title(n))).collect();
    quoted(by_id.into_values().collect())
}

/// Platz im Sync-Ordner, davor der Titel, falls die Notiz hier bekannt ist.
fn file_name(app: &AppHandle<impl Runtime>, file: &NoteFile) -> String {
    let folder = file.folder.as_ref().map(|f| format!("{f}/"));
    let path = format!("{}{}.json", folder.unwrap_or_default(), file.id);
    match local_store::get_note(app, &file.id) {
        Some(note) if !note.title.trim().is_empty() => format!("{} ({path})", note.title),
        _ => path,
    }
}

fn quoted(names: Vec<String>) -> String {
    let names: Vec<String> = names.iter().map(|n| format!("\"{n}\"")).collect();
    names.join(", ")
}
