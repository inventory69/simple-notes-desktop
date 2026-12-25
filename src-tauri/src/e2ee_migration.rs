//! Auftrag „Verschlüsselung einschalten" (Android: `E2eeMigration`). Solange seine Datei da ist, läuft
//! kein normaler Sync, und Server, Ordner und Nutzer bleiben, wie sie sind. Der Weg zurück steht unten
//! ([`turn_off`]), er kommt ohne Auftrag aus.
//!
//! Der Masterkey steht bis zum Abschluss nur hier. Aus `e2ee_key.json` gäbe er in `open_target` den
//! Sync gegen den halb gefüllten Ordner frei, und der hielte fehlende Notizen für gelöscht.
//!
//! [`start`], [`resume`] und [`cancel`] laufen unter `SyncLockState`. Die App ruft [`turn_on`], [`run`] und
//! [`cancel_now`]: Sie nehmen den Lock, halten eine laufende Kopie an und sagen, was zu fragen ist.

use crate::activity_log::{self, Op, Src};
use crate::crypto::{generate_master_key, CryptoError, Marker, KEY_BYTES, MIN_SEALED_BYTES};
use crate::error::{AppError, Result};
use crate::folders::{same_name, validate_folder_name, FolderMeta};
use crate::models::{DeletionLedger, Note, SyncStatus};
use crate::store::{remove_if_present, replace_file};
use crate::sync_queue::{self, PendingDeletion};
use crate::webdav::{etags_match, note_entries, Dir, File, NoteFile, StrictClient, WebDavClient};
use crate::{assets, e2ee, local_store, lock_recover, scheduler, sync_engine, SyncLockState};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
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

/// Ebenso, solange gerade ausgeschaltet wird: Server, Ordner und Nutzer müssen bleiben. Nach einem Halt
/// nicht mehr.
pub fn ensure_idle(app: &AppHandle<impl Runtime>) -> Result<()> {
    ensure_none(app)?;
    if turning_off(app) {
        return Err(AppError::E2eeTurningOff);
    }
    Ok(())
}

/// Das Ziel wechselt, und der Grund für einen Halt beim Ausschalten gehört zum alten.
pub fn leave_target(app: &AppHandle<impl Runtime>) -> Result<()> {
    ensure_idle(app)?;
    if lock_recover(&app.state::<MigrationState>().progress).off {
        forget_progress(app);
    }
    Ok(())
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
        let mut names = assets::extract_shown_asset_names(&n.content).into_iter();
        names.any(|name| !source.images.contains_key(&name) && !assets::is_cached(app, &name))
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
    let mut present: BTreeSet<File> = notes.into_iter().map(|f| File::Note(None, f.id)).collect();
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
            let copied = |id: &str| plan.contains_key(&File::Note(None, id.to_string()));
            return deletions(app, source.deletions, copied);
        }
        open = wrong;
    }
    let error = format!("The encrypted copy is still incomplete after {ROUNDS} attempts");
    Err(AppError::WebDav(error))
}

/// Der Ordner, aus dem kopiert wird, streng gelesen: Klartext beim Einschalten, verschlüsselt beim
/// Ausschalten.
#[derive(PartialEq)]
struct Source {
    notes: Vec<(NoteFile, Note)>,
    folders: Vec<FolderMeta>,
    deletions: DeletionLedger,
    /// Bilder dazu, je Name die Größe auf dem Server.
    images: BTreeMap<String, Option<u64>>,
}

impl Source {
    /// Nennt alle Dateien, die da, aber nicht lesbar sind. `known`: vom letzten Lesen, was denselben ETag
    /// hat, wird nicht noch einmal geholt.
    async fn read(
        app: &AppHandle<impl Runtime>,
        client: &StrictClient,
        known: &[(NoteFile, Note)],
    ) -> Result<Self> {
        for _ in 1..ROUNDS {
            match Self::read_once(app, client, known).await {
                // Ein anderes Gerät hat sie nach dem Auflisten gelöscht oder verschoben.
                Err(AppError::NoteNotFound(_)) => {}
                result => return result,
            }
        }
        Self::read_once(app, client, known).await
    }

    async fn read_once(
        app: &AppHandle<impl Runtime>,
        client: &StrictClient,
        known: &[(NoteFile, Note)],
    ) -> Result<Self> {
        let files = client.list_notes().await?;
        let files = files.ok_or_else(|| AppError::FolderNotFound("sync folder".to_string()))?;
        let mut unreadable = Vec::new();
        let mut undecryptable = Vec::new();
        let mut notes = Vec::new();
        for file in files {
            // ponytail: O(n²), aber ohne Request je Notiz. Ab einigen tausend Notizen eine HashMap.
            let same = known.iter().find(|(f, _)| f.etag.is_some() && *f == file);
            if let Some(same) = same {
                notes.push(same.clone());
                continue;
            }
            let note = client.note(&file).await.map(Some);
            if matches!(note, Err(AppError::Crypto(_))) {
                undecryptable.push(file.id);
                continue;
            }
            let name = || file_name(app, &file);
            if let Some(note) = readable(note, name, &mut unreadable)? {
                notes.push((file, note));
            }
        }
        let folders = client.folders().await;
        let folders = readable(folders, || "folders.json".to_string(), &mut unreadable)?;
        let deletions = client.deletions().await;
        let deletions = readable(deletions, || "deletions.json".to_string(), &mut unreadable)?;
        if !undecryptable.is_empty() {
            return Err(AppError::E2eeUnreadable(titles_of(app, &undecryptable)));
        }
        if !unreadable.is_empty() {
            return Err(AppError::E2eeSourceUnreadable(quoted(unreadable)));
        }
        let images = client.list(Dir::Assets).await?.unwrap_or_default();
        Ok(Self {
            notes,
            folders: folders.unwrap_or_default(),
            deletions: deletions.unwrap_or_default(),
            images: images.into_iter().map(|e| (e.name, e.size)).collect(),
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
        Err(AppError::ParseError(_) | AppError::Crypto(_)) => {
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
            if here || source.images.contains_key(&name) {
                files.insert(File::Asset(name), Vec::new());
            } else {
                // Schon vorher verloren. Hat es ein anderes Gerät noch, lädt es das nach dem Beitritt hoch.
                eprintln!("[e2ee] image {name} is missing, continuing without it");
            }
        }
        let text = serde_json::to_vec_pretty(&e2ee::with_status(note, SyncStatus::Synced));
        files.insert(File::Note(None, id.to_string()), text.map_err(storage)?);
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
/// ab. Was dort liegt (`copied`), ist nicht gelöscht.
fn deletions(
    app: &AppHandle<impl Runtime>,
    mut ledger: DeletionLedger,
    copied: impl Fn(&str) -> bool,
) -> Result<DeletionLedger> {
    let device_id = crate::get_or_create_device_id(app, &app.state())?;
    ledger.version = 1;
    ledger
        .deleted_notes
        .retain(|r| !r.id.trim().is_empty() && !copied(&r.id));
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
    /// Es geht zurück auf Klartext, siehe [`turn_off`]. Dafür gibt es keinen Auftrag auf der Platte.
    pub off: bool,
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

/// `None`: kein Auftrag, und es wird auch nicht ausgeschaltet. Ohne Request.
pub fn progress(app: &AppHandle<impl Runtime>) -> Option<Progress> {
    let known = lock_recover(&app.state::<MigrationState>().progress).clone();
    let phase = match load(app) {
        Ok(None) => return known.off.then_some(known),
        Ok(Some(job)) => Some(job.phase),
        Err(_) => None,
    };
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
    let state = app.state::<MigrationState>();
    // Das Ausschalten hat auf dem Server nichts, was aufzuräumen wäre, und „Cancel" schließt auch nur den
    // Grund nach einem Halt.
    if lock_recover(&state.progress).off {
        state.cancelling.store(true, Ordering::Relaxed);
        let lock = app.state::<SyncLockState>();
        let _guard = lock.0.lock().await;
        state.cancelling.store(false, Ordering::Relaxed);
        if lock_recover(&state.progress).off {
            forget_progress(app);
        }
        return Ok(None);
    }
    if scheduler::is_offline(app) {
        return Err(AppError::NotConnected);
    }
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

// ── Ausschalten ─────────────────────────────────────────────────────────────

// Android: `E2eeSwitch.disable`. Einen Auftrag auf der Platte gibt es dafür nicht: Bis zum DELETE gilt der
// verschlüsselte Ordner, und ein neuer Versuch vergleicht, was schon lesbar daliegt. Endet die App
// zwischen dem DELETE und [`e2ee::leave`], fehlt beim nächsten Start der Marker, und es kommt die Frage,
// die auch die anderen Geräte stellen.

fn turning_off(app: &AppHandle<impl Runtime>) -> bool {
    let state = app.state::<MigrationState>();
    let progress = lock_recover(&state.progress);
    progress.off && progress.running
}

/// „Turn off" und „Try again": normal synchronisieren und prüfen. `Ok`: Den Rest macht [`run_off`].
pub async fn turn_off(app: &AppHandle<impl Runtime>) -> Result<()> {
    let lock = app.state::<SyncLockState>();
    let _guard = lock.0.lock().await;
    let again = lock_recover(&app.state::<MigrationState>().progress).off;
    let begin = || {
        update(app, |p| {
            *p = Progress {
                off: true,
                running: true,
                phase: Some(Phase::Source),
                ..Default::default()
            };
        });
    };
    if again {
        begin();
    }
    let checked = ready_to_turn_off(app).await;
    match &checked {
        Ok(()) => begin(),
        Err(e) if again => stopped(app, e),
        Err(_) => {}
    }
    checked
}

/// Alles hochgeladen, nichts zu entscheiden, alles lesbar.
async fn ready_to_turn_off(app: &AppHandle<impl Runtime>) -> Result<()> {
    let client = scheduler::online_client(app).ok_or(AppError::NotConnected)?;
    let device_id = crate::get_or_create_device_id(app, &app.state())?;
    let retention = crate::TRASH_RETENTION_MS;
    let summary = sync_engine::run_sync(&client, app, &device_id, retention).await;
    summary.emit(app);
    if let Some(e) = summary.gate_error {
        return Err(e);
    }
    ensure_no_conflicts(app)?;
    let mut open = local_store::list_notes(app);
    open.retain(|n| {
        matches!(n.sync_status, SyncStatus::Pending | SyncStatus::LocalOnly)
            && !local_store::is_local_only(app, n.folder_name.as_deref())
    });
    if !open.is_empty() {
        return Err(AppError::E2eeNotUploaded(titles(&open)));
    }
    let unreadable = sync_engine::undecryptable(app);
    if !unreadable.is_empty() {
        return Err(AppError::E2eeUnreadable(titles_of(app, &unreadable)));
    }
    Ok(())
}

/// Nach [`turn_off`], vor dem normalen Sync: alles lesbar zurückschreiben, den verschlüsselten Ordner löschen
/// und hier umstellen. Der Aufrufer hält den `SyncLockState`. Scheitert es, geht es verschlüsselt weiter, und
/// einen neuen Versuch gibt es nur auf Wunsch.
pub async fn run_off(app: &AppHandle<impl Runtime>, client: &WebDavClient) {
    if !turning_off(app) {
        return;
    }
    let restored = tokio::select! {
        biased;
        () = halted(app) => return forget_progress(app),
        restored = restore(app, client) => restored,
    };
    // Ab hier hält nichts mehr an, der Klartext ist vollständig.
    let result = match restored {
        Ok(Some(from)) => finish_off(app, client, &from).await,
        Ok(None) => Ok(()),
        Err(e) => Err(e),
    };
    let Err(e) = result else {
        return forget_progress(app);
    };
    let (op, error) = (Op::SyncFail, e.to_string());
    activity_log::log(app, op, Src::Local, None, None, None, None, Some(&error));
    stopped(app, &e);
}

/// Angehalten. Ist es eine Sperre, zeigt sie sich nach dem nächsten Sync selbst.
fn stopped(app: &AppHandle<impl Runtime>, e: &AppError) {
    if e.e2ee_why().is_some() {
        return forget_progress(app);
    }
    update(app, |p| {
        p.running = false;
        p.error = Some(e.to_string());
    });
}

/// Schreibt alles lesbar zurück, bis es nachweislich dort steht und sich der verschlüsselte Ordner nicht mehr
/// ändert. Danach darf er weg. `None`: Hier ist schon nichts mehr verschlüsselt.
///
/// Es zählt nur, was auf dem Server liegt. Nichts davon kommt aus dem lokalen Bestand, dort steht auch, was in
/// nur lokalen Ordnern bleiben soll.
async fn restore(
    app: &AppHandle<impl Runtime>,
    client: &WebDavClient,
) -> Result<Option<StrictClient>> {
    let encrypted = e2ee::open_target(client, app).await?;
    if !encrypted.encrypted() {
        return Ok(None);
    }
    let from = encrypted.strict()?;
    let to = client.strict_plain()?;
    // Fehlt er im Listing, ist auch der Rest davon nichts wert.
    let root = from.list(Dir::Notes).await?.unwrap_or_default();
    let marker = root.into_iter().find(|e| e.name == "e2ee.json");
    let since = marker.ok_or(AppError::E2eeMarkerGone)?.modified;

    let mut source = Source::read(app, &from, &[]).await?;
    let mut plan = BTreeMap::new();
    let mut right = BTreeSet::new();
    for _ in 0..ROUNDS {
        let next = plain_copy(app, &source, &to).await?;
        right.retain(|file| next.get(file) == plan.get(file));
        plan = next;
        write_plain(app, &from, &to, &source, &plan, &mut right).await?;
        remove_stale(&to, &source, &plan, since).await?;
        let now = Source::read(app, &from, &source.notes).await?;
        if now == source && right.len() == plan.len() {
            e2ee::open_target(client, app).await?;
            return Ok(Some(from));
        }
        source = now;
    }
    if right.len() == plan.len() {
        return Err(AppError::E2eeBusy);
    }
    let error = format!("The readable copy is still incomplete after {ROUNDS} attempts");
    Err(AppError::WebDav(error))
}

/// Was im Klartext-Layout stehen soll. Bilder ohne Inhalt, den holt erst [`saved_image`].
async fn plain_copy(
    app: &AppHandle<impl Runtime>,
    source: &Source,
    to: &StrictClient,
) -> Result<BTreeMap<File, Vec<u8>>> {
    let mut files = BTreeMap::new();
    for name in source.images.keys() {
        files.insert(File::Asset(name.clone()), Vec::new());
    }
    for (file, note) in &source.notes {
        let place = File::Note(note.folder_name.clone(), file.id.clone());
        let text = serde_json::to_vec_pretty(&e2ee::with_status(note, SyncStatus::Synced));
        files.insert(place, text.map_err(storage)?);
    }
    let folders = serde_json::to_vec_pretty(&source.folders).map_err(storage)?;
    files.insert(File::Folders, folders);

    // Je Notiz der neueste Eintrag aus beiden Listen.
    let mut ledger = source.deletions.clone();
    let before = match to.deletions().await {
        // Von einem abgebrochenen Versuch halb geschrieben.
        Err(AppError::ParseError(_)) => None,
        before => before?,
    };
    for record in before.unwrap_or_default().deleted_notes {
        match ledger.deleted_notes.iter_mut().find(|r| r.id == record.id) {
            Some(known) if known.deleted_at >= record.deleted_at => {}
            Some(known) => *known = record,
            None => ledger.deleted_notes.push(record),
        }
    }
    let live: HashSet<&str> = source.notes.iter().map(|(f, _)| f.id.as_str()).collect();
    let ledger = deletions(app, ledger, |id| live.contains(id))?;
    let ledger = serde_json::to_vec_pretty(&ledger).map_err(storage)?;
    files.insert(File::Deletions, ledger);
    Ok(files)
}

/// Schreibt aus `plan`, was noch nicht in `right` steht und auch nicht schon so daliegt, und liest es zurück.
/// In `right` kommt, was stimmt, und Bilder, die es nicht mehr gibt.
async fn write_plain(
    app: &AppHandle<impl Runtime>,
    from: &StrictClient,
    to: &StrictClient,
    source: &Source,
    plan: &BTreeMap<File, Vec<u8>>,
    right: &mut BTreeSet<File>,
) -> Result<()> {
    let folders = to.list_folders().await?;
    if folders.is_none() {
        to.create_dir(Dir::Notes).await?;
    }
    let folders = folders.unwrap_or_default();
    for folder in folders_of(source, plan) {
        if !folders.iter().any(|(f, _)| f.as_deref() == Some(folder)) {
            to.create_folder(folder).await?;
        }
    }
    let images = to.list(Dir::Assets).await?;
    if images.is_none() && !source.images.is_empty() {
        to.create_dir(Dir::Assets).await?;
    }
    let images = images.into_iter().flatten();
    let images: HashMap<String, Option<u64>> = images.map(|e| (e.name, e.size)).collect();
    let mut present = BTreeSet::from([File::Folders, File::Deletions]);
    present.extend(images.keys().cloned().map(File::Asset));
    for (folder, entries) in &folders {
        let notes = note_entries(entries, folder.as_deref()).into_iter();
        present.extend(notes.map(|(f, _)| File::Note(f.folder, f.id)));
    }

    step(app, Phase::Copy, plan.len());
    let mut open: Vec<&File> = plan.keys().collect();
    open.retain(|file| !right.contains(file));
    let mut written = Vec::new();
    for (i, file) in open.iter().enumerate() {
        count(app, plan.len(), open.len() - i);
        let content = match file {
            File::Asset(name) => {
                // Der Name steht für den Inhalt: Stimmt auch die Größe, ist es dieses Bild, und zwar ganz.
                let size = images.get(name).copied().flatten();
                let sealed = size.map(|n| n + MIN_SEALED_BYTES as u64);
                let complete = sealed.is_some() && sealed == source.images[name];
                match saved_image(app, from, name, complete).await? {
                    Some(bytes) => bytes,
                    None => {
                        right.insert((*file).clone());
                        continue;
                    }
                }
            }
            _ => plan[*file].clone(),
        };
        if present.contains(file) && same_content(file, to.read(file).await?.as_deref(), &content) {
            right.insert((*file).clone());
            continue;
        }
        written.push((*file, Sha256::digest(&content)));
        to.write(file, content).await?;
    }
    count(app, plan.len(), 0);

    step(app, Phase::Verify, plan.len());
    for (i, (file, expected)) in written.iter().enumerate() {
        count(app, plan.len(), written.len() - i);
        let found = to.read(file).await?;
        if found.is_some_and(|found| Sha256::digest(&found) == *expected) {
            right.insert((*file).clone());
        } else if matches!(file, File::Asset(_)) {
            // Bei Bildern zählt in der nächsten Runde nur die Größe, ein falsches gälte dann als fertig.
            to.remove(file).await?;
        }
    }
    count(app, plan.len(), 0);
    Ok(())
}

/// Schon so vorhanden. Bei einer Notiz zählen weder Formatierung noch Status, die schreibt jedes Gerät anders.
fn same_content(file: &File, found: Option<&[u8]>, content: &[u8]) -> bool {
    let note = |bytes| serde_json::from_slice::<Note>(bytes).ok();
    match (file, found) {
        (_, None) => false,
        (File::Note(..), Some(found)) => note(found)
            .zip(note(content))
            .is_some_and(|(found, wanted)| e2ee::same_note(&found, &wanted)),
        (_, Some(found)) => found == content,
    }
}

/// Bild von hier oder entschlüsselt vom Server. `None`: Es liegt schon da (`complete`), oder es ist nicht zu
/// retten. Daran darf das Ausschalten nicht scheitern, verschlüsselt käme es auch nicht wieder.
async fn saved_image(
    app: &AppHandle<impl Runtime>,
    from: &StrictClient,
    name: &str,
    complete: bool,
) -> Result<Option<Vec<u8>>> {
    if complete {
        return Ok(None);
    }
    if assets::is_cached(app, name) {
        return image(app, from, name).await.map(Some);
    }
    match from.read(&File::Asset(name.to_string())).await {
        Ok(None) | Err(AppError::Crypto(_)) => {
            eprintln!("[e2ee] image {name} is lost, continuing without it");
            Ok(None)
        }
        found => found,
    }
}

/// Unterordner, die es im Klartext geben soll.
fn folders_of<'a>(source: &'a Source, plan: &'a BTreeMap<File, Vec<u8>>) -> BTreeSet<&'a str> {
    let used = plan.keys().filter_map(|file| match file {
        File::Note(folder, _) => folder.as_deref(),
        _ => None,
    });
    let active = source.folders.iter().filter(|f| !f.deleted);
    let active = active.map(|f| f.name.as_str());
    used.chain(active.filter(|name| validate_folder_name(name)))
        .collect()
}

/// Entfernt Klartext, der überholt ist: Notizen, die inzwischen woanders liegen oder endgültig gelöscht
/// sind, und Ordner, in denen dann nichts mehr ist.
///
/// Was hier niemand kennt und jünger ist als der Marker, bleibt (`since`): Das hat ein Gerät geschrieben, das die
/// Verschlüsselung nicht mitbekam, und es kommt wieder dazu.
async fn remove_stale(
    to: &StrictClient,
    source: &Source,
    plan: &BTreeMap<File, Vec<u8>>,
    since: Option<i64>,
) -> Result<()> {
    let folders = to.list_folders().await?.unwrap_or_default();
    let listed = folders.iter();
    let listed: Vec<_> = listed
        .flat_map(|(folder, entries)| note_entries(entries, folder.as_deref()))
        .map(|(file, entry)| {
            let place = File::Note(file.folder.clone(), file.id.clone());
            (file, place, entry.modified)
        })
        .collect();
    let places: HashMap<&str, &File> = plan
        .keys()
        .filter_map(|file| match file {
            File::Note(_, id) => Some((id.as_str(), file)),
            _ => None,
        })
        .collect();
    for (file, place, modified) in &listed {
        let stale = match places.get(file.id.as_str()) {
            // Nur wenn auch der richtige Platz im Listing steht. Wo „Work" und „work" derselbe Ordner sind, wäre
            // es sonst die gerade geschriebene Datei.
            Some(right) => *right != place && listed.iter().any(|(_, p, _)| p == *right),
            None => {
                let older = modified.zip(since).is_some_and(|(m, since)| m <= since);
                older || purged(to, source, file).await?
            }
        };
        if stale {
            to.remove(place).await?;
        }
    }
    let wanted = folders_of(source, plan);
    for folder in folders.iter().filter_map(|(folder, _)| folder.as_deref()) {
        if !wanted.iter().any(|name| same_name(name, folder)) {
            to.remove_empty_folder(folder).await?;
        }
    }
    Ok(())
}

/// Verschlüsselt endgültig gelöscht: Dann stammt die Datei aus einem früheren Versuch und käme sonst zurück.
// ponytail: Die Löschliste reicht 30 Tage zurück. Liegt der frühere Versuch länger zurück, kommt die Notiz
// wieder, verloren geht nichts. Sonst müsste sich jeder Versuch merken, was er geschrieben hat.
async fn purged(to: &StrictClient, source: &Source, file: &NoteFile) -> Result<bool> {
    let mut records = source.deletions.deleted_notes.iter();
    let Some(record) = records.find(|r| r.id == file.id) else {
        return Ok(false);
    };
    match to.note(file).await {
        Ok(note) => Ok(record.deleted_at >= note.updated_at),
        Err(AppError::ParseError(_)) => Ok(true),
        Err(AppError::NoteNotFound(_)) => Ok(false),
        Err(e) => Err(e),
    }
}

/// Der verschlüsselte Ordner geht samt Marker in einem DELETE, erst danach die Bilder und die lokale Hälfte.
async fn finish_off(
    app: &AppHandle<impl Runtime>,
    client: &WebDavClient,
    from: &StrictClient,
) -> Result<()> {
    step(app, Phase::Publish, 0);
    remove_encrypted_notes(from).await?;
    if let Err(e) = from.remove_dir(Dir::Assets).await {
        // Ohne Notizen liest sie niemand mehr. Beim nächsten Einschalten kommt die Frage nach dem Rest.
        eprintln!("[e2ee] encrypted images are left on the server: {e}");
    }
    let write_markdown = crate::markdown_export_enabled(app);
    if let Err(e) = e2ee::leave(client, app, write_markdown).await {
        // Auf dem Server ist es aus. Hier fragt der nächste Sync noch einmal nach.
        eprintln!("[e2ee] turned off, but not on this computer yet: {e}");
        return Err(AppError::E2eeMarkerGone);
    }
    let op = Op::EncryptionOff;
    activity_log::log(app, op, Src::Local, None, None, None, None, None);
    Ok(())
}

async fn remove_encrypted_notes(from: &StrictClient) -> Result<()> {
    let Err(e) = from.remove_dir(Dir::Notes).await else {
        return Ok(());
    };
    // Ging nur die Antwort verloren, ist er jetzt weg.
    if from.remove_dir(Dir::Notes).await.is_ok() {
        return Ok(());
    }
    // Vielleicht fehlt schon ein Teil, und jedes Gerät hielte diese Notizen für gelöscht. Ohne Marker halten
    // alle an, und der Klartext ist vollständig.
    from.remove_marker().await.map_err(|_| e)
}

/// Neuer Abschnitt, für den es keinen Auftrag zu speichern gibt.
fn step(app: &AppHandle<impl Runtime>, phase: Phase, total: usize) {
    update(app, |p| {
        (p.phase, p.done, p.total) = (Some(phase), 0, total);
    });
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

/// Titel zu diesen IDs, soweit sie hier bekannt sind.
fn titles_of(app: &AppHandle<impl Runtime>, ids: &[String]) -> String {
    let title = |id: &String| match local_store::get_note(app, id) {
        Some(note) if !note.title.trim().is_empty() => note.title,
        _ => id.clone(),
    };
    quoted(ids.iter().map(title).collect())
}

fn quoted(names: Vec<String>) -> String {
    let names: Vec<String> = names.iter().map(|n| format!("\"{n}\"")).collect();
    names.join(", ")
}
