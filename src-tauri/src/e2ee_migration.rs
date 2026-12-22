//! Auftrag „Verschlüsselung einschalten" (Android: `E2eeMigration`). Solange seine Datei da ist, läuft
//! kein normaler Sync, und Server, Ordner und Nutzer bleiben, wie sie sind.
//!
//! Der Masterkey steht bis zum Abschluss nur hier. Aus `e2ee_key.json` gäbe er in `open_target` den
//! Sync gegen den halb gefüllten Ordner frei, und der hielte fehlende Notizen für gelöscht.
//!
//! [`start`], [`resume`] und [`cancel`] laufen unter `SyncLockState`.

use crate::crypto::{generate_master_key, CryptoError, Marker, KEY_BYTES};
use crate::error::{AppError, Result};
use crate::models::{Note, SyncStatus};
use crate::store::{remove_if_present, replace_file};
use crate::webdav::{Dir, NoteFile, StrictClient, WebDavClient};
use crate::{assets, e2ee, local_store, sync_engine};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::io::ErrorKind;
use std::path::PathBuf;
use tauri::{AppHandle, Manager, Runtime};

const JOB_FILE: &str = "e2ee_migration.json";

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
    /// Lesbare Notizdateien in `{sync_folder}/`, aus denen kopiert wird.
    pub sources: Vec<NoteFile>,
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

/// Was der Nutzer nach einer Rückfrage bestätigt hat.
#[derive(Clone, Copy, Default)]
pub struct Confirmed {
    /// Nach [`AppError::E2eeLeftover`]: den alten verschlüsselten Ordner löschen.
    pub replace_leftover: bool,
    /// Nach [`AppError::E2eeImagesMissing`]: ohne diese Bilder weitermachen.
    pub skip_missing_images: bool,
}

/// Verschlüsselung einschalten: prüfen, normal synchronisieren, Auftrag speichern, Ordner und Marker
/// anlegen. Bis zum Auftrag ist bei einem Fehler nichts passiert, danach geht es mit [`resume`] weiter
/// oder mit [`cancel`] zurück.
#[cfg_attr(not(test), expect(dead_code))] // Slice 7, Schritt 6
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
        sources: Vec::new(),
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

    let source = client.strict()?;
    let files = source.list_notes().await?;
    let files = files.ok_or_else(|| AppError::FolderNotFound("sync folder".to_string()))?;
    let mut notes = local_store::list_notes(app);
    notes.retain(|n| {
        n.sync_status != SyncStatus::DeletedOnServer
            && !local_store::is_local_only(app, n.folder_name.as_deref())
    });
    let mut unreadable = Vec::new();
    for file in &files {
        match source.note(file).await {
            Ok(note) => notes.push(note),
            Err(AppError::ParseError(_)) => unreadable.push(file_name(app, file)),
            Err(e) => return Err(e),
        }
    }
    let shared = [
        ("folders.json", source.folders().await.map(drop)),
        ("deletions.json", source.deletions().await.map(drop)),
    ];
    for (name, result) in shared {
        match result {
            Err(AppError::ParseError(_)) => unreadable.push(name.to_string()),
            result => result?,
        }
    }
    if !unreadable.is_empty() {
        return Err(AppError::E2eeSourceUnreadable(quoted(unreadable)));
    }

    if confirmed.skip_missing_images {
        return Ok(());
    }
    let images = source.list(Dir::Assets).await?.unwrap_or_default();
    let on_server: HashSet<String> = images.into_iter().map(|e| e.name).collect();
    notes.retain(|n| {
        let mut names = assets::extract_asset_names(&n.content).into_iter();
        names.any(|name| !on_server.contains(&name) && !assets::is_cached(app, &name))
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
    proceed(app, job, replace_leftover).await
}

/// Den offenen Auftrag fortsetzen, nach jedem Fehler und jedem Neustart. `replace_leftover` wie in
/// [`Confirmed`].
#[cfg_attr(not(test), expect(dead_code))] // Slice 7, Schritt 6
pub async fn resume(app: &AppHandle<impl Runtime>, replace_leftover: bool) -> Result<()> {
    match load(app)? {
        Some(job) => proceed(app, job, replace_leftover).await,
        None => Ok(()),
    }
}

async fn proceed(
    app: &AppHandle<impl Runtime>,
    mut job: Migration,
    replace_leftover: bool,
) -> Result<()> {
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
    Ok(())
}

fn advance(app: &AppHandle<impl Runtime>, job: &mut Migration, phase: Phase) -> Result<()> {
    job.phase = phase;
    save(app, job)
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

// ── Abbrechen ───────────────────────────────────────────────────────────────

/// Zurück zum Klartext, der nie weg war. Löscht auf dem Server nur die eigene, unfertige Kopie, zuletzt
/// den Auftrag. Ist die Kopie nicht nachweislich die eigene, bleibt sie, und nur der Auftrag geht.
///
/// `delete_unproven`: nach [`AppError::E2eeUnproven`] bestätigt.
#[cfg_attr(not(test), expect(dead_code))] // Slice 7, Schritt 6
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
