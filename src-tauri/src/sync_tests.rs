//! Ganze Sync-Zyklen: der echte `run_sync` und die echten Tauri-Commands gegen einen WebDAV im
//! Speicher. Gegenstück zu Androids `SyncHarness.kt`/`FakeWebDav`, die Szenarien sind von dort.

use crate::activity_log::{self, Op};
use crate::e2ee_migration::{self, Confirmed, Migration, Phase};
use crate::error::AppError;
use crate::models::{Note, SyncStatus};
use crate::store::StoreExt;
use crate::sync_engine::{load_bases, run_sync, save_bases, SyncSummary};
use crate::webdav::{Dir, WebDavClient};
use crate::{
    assets, crypto, e2ee, local_store, DeviceIdState, SyncLockState, WebDavState,
    TRASH_RETENTION_MS,
};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard};
use tauri::test::{mock_builder, mock_context, noop_assets, MockRuntime};
use tauri::{App, AppHandle, Manager};
use wiremock::{matchers, Mock, MockServer, Request, Respond, ResponseTemplate};

// ── WebDAV im Speicher ───────────────────────────────────────────────────────

/// Bekommt den Server, der ist währenddessen gesperrt.
type Hook = Box<dyn FnOnce(&mut Dav) + Send>;

/// GET/PUT/DELETE/MKCOL/PROPFIND wie Apache und Nextcloud: 404 für Fehlendes, 409 ohne
/// Elternordner, 412 bei falschem `If-Match` oder `If-None-Match: *` auf Vorhandenes. Pfade sind die kodierten Request-Pfade, Ordner enden
/// auf `/`.
#[derive(Default)]
struct Dav {
    files: BTreeMap<String, (Vec<u8>, String)>,
    dirs: BTreeSet<String>,
    /// Erzwungene Fehler je `"METHOD /pfad"`.
    forced: HashMap<String, u16>,
    /// Umleitungen je `"METHOD /pfad"`: Code und neuer Pfad.
    moved: HashMap<String, (u16, String)>,
    /// Läuft einmalig, während das nächste PUT einer Notiz unterwegs ist.
    during_put: Option<Hook>,
    /// Ebenso beim nächsten GET einer Notiz.
    during_get: Option<Hook>,
    /// Ebenso bei der nächsten Anfrage `"METHOD /pfad"`, bevor sie wirkt.
    during: HashMap<String, Hook>,
    /// Je `"METHOD /pfad"`: Die Anfrage wirkt, aber die Verbindung bricht vor der Antwort ab. Mit
    /// Länge kommen von einem PUT nur so viele Bytes an, wie hacdias/webdav sie liegen lässt.
    lost: HashMap<String, Option<usize>>,
    requests: Vec<String>,
    etag_counter: u32,
}

fn parent_of(path: &str) -> String {
    let p = path.trim_end_matches('/');
    // Die Wurzel hat keinen Elternordner.
    p.rfind('/').map_or(String::new(), |i| p[..=i].to_string())
}

impl Dav {
    fn put(&mut self, path: &str, body: Vec<u8>) -> String {
        self.etag_counter += 1;
        let etag = format!("\"e{}\"", self.etag_counter);
        self.files.insert(path.to_string(), (body, etag.clone()));
        etag
    }

    fn propfind(&self, path: &str) -> ResponseTemplate {
        if !self.dirs.contains(path) && !self.files.contains_key(path) {
            return ResponseTemplate::new(404);
        }
        let mut xml =
            String::from(r#"<?xml version="1.0" encoding="utf-8"?><d:multistatus xmlns:d="DAV:">"#);
        let children = self.dirs.iter().chain(self.files.keys());
        for p in children.filter(|p| *p == path || parent_of(p) == path) {
            let props = match self.files.get(p) {
                // Alt genug für die Bild-Aufräumung (72 h).
                Some((_, etag)) => format!(
                    "<d:resourcetype/><d:getetag>{etag}</d:getetag>\
                     <d:getlastmodified>Mon, 01 Jan 2024 00:00:00 GMT</d:getlastmodified>",
                    // Wie Nextcloud: hier als Entität, in der PUT-Antwort roh.
                    etag = etag.replace('"', "&quot;")
                ),
                None => "<d:resourcetype><d:collection/></d:resourcetype>".to_string(),
            };
            // Wie Apache und hacdias/webdav: `&` bleibt im Pfad stehen.
            let href = p.replace("%26", "&amp;");
            xml += &format!(
                "<d:response><d:href>{href}</d:href><d:propstat><d:prop>{props}</d:prop>\
                 <d:status>HTTP/1.1 200 OK</d:status></d:propstat></d:response>"
            );
        }
        ResponseTemplate::new(207).set_body_string(xml + "</d:multistatus>")
    }
}

fn request_key(req: &Request) -> String {
    format!("{} {}", req.method, req.url.path())
}

#[derive(Clone)]
struct FakeDav(Arc<Mutex<Dav>>);

impl Respond for FakeDav {
    fn respond(&self, req: &Request) -> ResponseTemplate {
        let path = req.url.path();
        let key = request_key(req);
        let mut dav = self.0.lock().unwrap();
        dav.requests.push(key.clone());
        if let Some(hook) = dav.during.remove(&key) {
            hook(&mut dav);
        }
        if let Some(code) = dav.forced.get(&key) {
            return ResponseTemplate::new(*code);
        }
        if let Some((code, to)) = dav.moved.get(&key) {
            return ResponseTemplate::new(*code).insert_header("Location", to.as_str());
        }
        match req.method.as_str() {
            "GET" => {
                if is_note_path(path) {
                    if let Some(hook) = dav.during_get.take() {
                        hook(&mut dav);
                    }
                }
                match dav.files.get(path) {
                    Some((body, etag)) => ResponseTemplate::new(200)
                        .set_body_bytes(body.clone())
                        .insert_header("ETag", etag.as_str()),
                    None => ResponseTemplate::new(404),
                }
            }
            "PUT" => {
                if is_note_path(path) {
                    if let Some(hook) = dav.during_put.take() {
                        hook(&mut dav);
                    }
                }
                let current = dav.files.get(path).map(|(_, etag)| etag.as_str());
                if let Some(want) = req.headers.get("If-Match") {
                    if current != want.to_str().ok() {
                        return ResponseTemplate::new(412);
                    }
                }
                if current.is_some() && req.headers.contains_key("If-None-Match") {
                    return ResponseTemplate::new(412);
                }
                if !dav.dirs.contains(&parent_of(path)) {
                    return ResponseTemplate::new(409);
                }
                let code = if current.is_some() { 204 } else { 201 };
                let etag = dav.put(path, req.body.clone());
                ResponseTemplate::new(code).insert_header("ETag", etag.as_str())
            }
            "DELETE" => {
                let was_file = dav.files.remove(path).is_some();
                let was_dir = path != "/" && dav.dirs.contains(path);
                if was_dir {
                    dav.files.retain(|p, _| !p.starts_with(path));
                    dav.dirs.retain(|p| !p.starts_with(path));
                }
                ResponseTemplate::new(if was_file || was_dir { 204 } else { 404 })
            }
            "MKCOL" => {
                if dav.dirs.contains(path) {
                    ResponseTemplate::new(405)
                } else if !dav.dirs.contains(&parent_of(path)) {
                    ResponseTemplate::new(409)
                } else {
                    dav.dirs.insert(path.to_string());
                    ResponseTemplate::new(201)
                }
            }
            "PROPFIND" => dav.propfind(path),
            _ => ResponseTemplate::new(405),
        }
    }
}

/// `….json` einer Notiz in `/notes/` oder `/notes-e2ee/`, nicht `folders.json`, `deletions.json`
/// oder `e2ee.json`.
fn is_note_path(path: &str) -> bool {
    (path.starts_with("/notes/") || path.starts_with("/notes-e2ee/"))
        && path.ends_with(".json")
        && !path.ends_with("/folders.json")
        && !path.ends_with("/deletions.json")
        && path != MARKER
}

struct Server {
    http: MockServer,
    dav: FakeDav,
}

impl Server {
    async fn start() -> Self {
        let dav = FakeDav(Arc::default());
        dav.0.lock().unwrap().dirs.insert("/".to_string());
        let http = MockServer::start().await;
        let (is_lost, effect) = (dav.clone(), dav.clone());
        Mock::given(move |req: &Request| {
            is_lost
                .0
                .lock()
                .unwrap()
                .lost
                .contains_key(&request_key(req))
        })
        .respond_with_err(move |req: &Request| {
            effect.respond(req);
            let mut dav = effect.0.lock().unwrap();
            let arrived = dav.lost[&request_key(req)];
            if let (Some(n), Some((body, _))) = (arrived, dav.files.get_mut(req.url.path())) {
                body.truncate(n);
            }
            std::io::Error::other("connection lost")
        })
        .mount(&http)
        .await;
        Mock::given(matchers::any())
            .respond_with(dav.clone())
            .mount(&http)
            .await;
        Self { http, dav }
    }

    fn dav(&self) -> MutexGuard<'_, Dav> {
        self.dav.0.lock().unwrap()
    }

    /// Pfade aller Notiz-Dateien auf dem Server.
    fn notes(&self) -> Vec<String> {
        let dav = self.dav();
        dav.files
            .keys()
            .filter(|p| is_note_path(p))
            .cloned()
            .collect()
    }

    fn note_at(&self, path: &str) -> Note {
        serde_json::from_slice(&self.dav().files[path].0).unwrap()
    }

    /// Schreibende Requests seit dem letzten Aufruf. MKCOL zählt nicht, das läuft bei jedem Sync.
    fn take_writes(&self) -> Vec<String> {
        std::mem::take(&mut self.dav().requests)
            .into_iter()
            .filter(|r| r.starts_with("PUT") || r.starts_with("DELETE"))
            .collect()
    }

    fn fail(&self, request: &str, code: u16) {
        self.dav().forced.insert(request.to_string(), code);
    }

    fn recover(&self) {
        let mut dav = self.dav();
        dav.forced.clear();
        dav.lost.clear();
    }

    /// Alle Anfragen seit dem letzten Aufruf, die etwas ändern, auch MKCOL.
    fn take_changes(&self) -> Vec<String> {
        let mut requests = std::mem::take(&mut self.dav().requests);
        requests.retain(|r| !r.starts_with("GET") && !r.starts_with("PROPFIND"));
        requests
    }

    /// Alles, was auf dem Server liegt.
    fn contents(&self) -> (BTreeSet<String>, BTreeMap<String, Vec<u8>>) {
        let dav = self.dav();
        let files = dav.files.iter();
        let files = files.map(|(path, (body, _))| (path.clone(), body.clone()));
        (dav.dirs.clone(), files.collect())
    }
}

// ── Gerät ────────────────────────────────────────────────────────────────────

/// Eine App-Instanz ohne Fenster, mit eigenem Datenordner.
struct Device {
    app: App<MockRuntime>,
    client: WebDavClient,
    dir: PathBuf,
}

impl Drop for Device {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

impl Device {
    /// Verbunden wie nach `connect`: Verzeichnisse angelegt, erster Sync gelaufen.
    async fn connected_to(server: &Server) -> Self {
        Self::connected_with(server, None).await
    }

    /// `key`: Masterkey, den dieses Gerät für den verschlüsselten Ordner schon gespeichert hat.
    async fn connected_with(server: &Server, key: Option<&[u8]>) -> Self {
        let device = Self::offline(server);
        if let Some(key) = key {
            let marker_url = device.client.e2ee_marker_url();
            e2ee::save_key(device.app.handle(), &marker_url, key).unwrap();
        }
        device.connect().await;
        device
    }

    /// Frisch installiert, noch ohne einen Request an den Server.
    fn offline(server: &Server) -> Self {
        let dir = std::env::temp_dir().join(format!("simple-notes-test-{}", uuid::Uuid::new_v4()));
        let mut ctx = mock_context(noop_assets());
        // Tauri hängt den Identifier an den Datenordner des Nutzers. `Path::join` mit einem
        // absoluten Pfad ersetzt den Anfang: so landet alles im Temp-Ordner.
        ctx.config_mut().identifier = dir.to_string_lossy().into_owned();
        let app = mock_builder().build(ctx).unwrap();
        // Vor dem ersten Schreiben: niemals in echte Nutzerdaten.
        assert_eq!(app.path().app_data_dir().unwrap(), dir);

        let client = WebDavClient::new(&server.http.uri(), "u", "p", "notes").unwrap();
        app.manage(WebDavState(Mutex::new(Some(client.clone()))));
        app.manage(DeviceIdState(Mutex::new(None)));
        app.manage(SyncLockState(tokio::sync::Mutex::new(())));
        Self { app, client, dir }
    }

    /// Was beim Start der App mit den gespeicherten Daten passiert.
    fn start(&self) {
        local_store::migrate_from_note_cache(self.app.handle());
        local_store::migrate_to_offline_mode(self.app.handle());
    }

    async fn connect(&self) {
        e2ee::check_connection(&self.client, self.app.handle(), false)
            .await
            .unwrap();
        self.sync().await;
    }

    fn handle(&self) -> AppHandle<MockRuntime> {
        self.app.handle().clone()
    }

    async fn sync(&self) -> SyncSummary {
        run_sync(&self.client, self.app.handle(), "dev", TRASH_RETENTION_MS).await
    }

    /// Neue Notiz speichern wie der Editor. Gibt die ID zurück.
    async fn write(&self, title: &str, folder: Option<&str>) -> String {
        let mut note = Note::new(title.to_string(), "dev".to_string());
        note.content = format!("{title} text");
        note.folder_name = folder.map(str::to_string);
        tick();
        crate::save_note(note, self.handle()).await.unwrap().id
    }

    async fn edit(&self, id: &str, content: &str) {
        let mut note = self.get(id);
        note.content = content.to_string();
        tick();
        crate::save_note(note, self.handle()).await.unwrap();
    }

    async fn move_to(&self, id: &str, folder: Option<&str>) {
        tick();
        crate::move_notes(
            vec![id.to_string()],
            folder.map(str::to_string),
            self.handle(),
        )
        .await
        .unwrap();
    }

    async fn create_folder(&self, name: &str, local_only: bool) {
        tick();
        crate::create_folder(name.to_string(), None, local_only, self.handle())
            .await
            .unwrap();
    }

    async fn set_folder_local_only(&self, name: &str, local_only: bool) {
        tick();
        crate::set_folder_local_only(name.to_string(), local_only, false, self.handle())
            .await
            .unwrap();
    }

    async fn resolve(&self, id: &str, resolution: &str) -> crate::error::Result<()> {
        tick();
        let state = self.app.state::<WebDavState>();
        crate::resolve_conflict(id.to_string(), resolution.to_string(), self.handle(), state).await
    }

    async fn join(&self, secret: &str) -> crate::error::Result<()> {
        e2ee::join(&self.client, self.app.handle(), secret.to_string()).await
    }

    async fn leave(&self) -> crate::error::Result<()> {
        e2ee::leave(&self.client, self.app.handle(), false).await
    }

    /// „Nicht mitnehmen" beim Wechsel zu diesem Server.
    async fn replace_with(&self, to: &Server, secret: Option<&str>) -> crate::error::Result<()> {
        crate::replace_with_new_target(
            to.http.uri(),
            "u".to_string(),
            "p".to_string(),
            None,
            secret.map(str::to_string),
            self.handle(),
            self.app.state(),
            self.app.state(),
            self.app.state(),
        )
        .await
    }

    fn set_setting(&self, key: &str, value: impl Into<serde_json::Value>) {
        let settings = self.app.handle().store("settings.json").unwrap();
        settings.set(key, value);
    }

    /// Server, Nutzer und Ordner stehen in den Einstellungen, wie nach „Connect".
    fn save_target(&self, server: &Server) {
        self.set_setting("server_url", server.http.uri());
        self.set_setting("username", "u");
        self.set_setting("password", "p");
        self.set_setting("sync_folder", "notes");
    }

    fn e2ee_status(&self) -> e2ee::Status {
        e2ee::status(self.app.handle(), &self.client)
    }

    fn find(&self, id: &str) -> Option<Note> {
        local_store::get_note(self.app.handle(), id)
    }

    fn get(&self, id: &str) -> Note {
        self.find(id).expect("note is missing locally")
    }

    /// Ordner, wie die Seitenleiste sie zeigt.
    async fn folders(&self) -> Vec<String> {
        let folders = crate::list_folders(self.handle()).await.unwrap();
        folders.into_iter().map(|f| f.name).collect()
    }

    async fn delete_folder(&self, name: &str, keep_notes: bool) {
        tick();
        crate::delete_folder(name.to_string(), keep_notes, self.handle())
            .await
            .unwrap();
    }
}

/// Zeitstempel haben Millisekunden-Auflösung, aufeinanderfolgende Änderungen brauchen Abstand.
fn tick() {
    std::thread::sleep(std::time::Duration::from_millis(3));
}

async fn two_devices() -> (Server, Device, Device) {
    let server = Server::start().await;
    let a = Device::connected_to(&server).await;
    let b = Device::connected_to(&server).await;
    (server, a, b)
}

/// Server mit einer Notiz, die beide Geräte schon kennen.
async fn shared_note(folder: Option<&str>) -> (Server, Device, Device, String) {
    let (server, a, b) = two_devices().await;
    if let Some(f) = folder {
        a.create_folder(f, false).await;
    }
    let id = a.write("Note", folder).await;
    a.sync().await;
    b.sync().await;
    assert_eq!(b.get(&id).sync_status, SyncStatus::Synced);
    server.take_writes();
    (server, a, b, id)
}

// ── Grundlagen ───────────────────────────────────────────────────────────────

#[tokio::test]
async fn first_sync_uploads_and_second_sync_writes_nothing() {
    let server = Server::start().await;
    let a = Device::connected_to(&server).await;
    let id = a.write("Hello", None).await;
    assert_eq!(a.get(&id).sync_status, SyncStatus::Pending);

    server.dav().requests.clear();
    assert_eq!(a.sync().await.notes_uploaded, 1);
    // Im Klartext kostet die Verschlüsselung einen Request je Lauf.
    let probe = format!("GET {MARKER}");
    let probes = server
        .dav()
        .requests
        .iter()
        .filter(|r| **r == probe)
        .count();
    assert_eq!(probes, 1);
    assert_eq!(server.notes(), [format!("/notes/{id}.json")]);
    assert_eq!(a.get(&id).sync_status, SyncStatus::Synced);

    server.take_writes();
    a.sync().await;
    assert_eq!(server.take_writes(), Vec::<String>::new());
}

#[tokio::test]
async fn edits_travel_in_both_directions() {
    let (_server, a, b, id) = shared_note(None).await;
    b.edit(&id, "from b").await;
    b.sync().await;
    a.sync().await;
    assert_eq!(a.get(&id).content, "from b");

    a.edit(&id, "from a").await;
    a.sync().await;
    b.sync().await;
    assert_eq!(b.get(&id).content, "from a");
    assert_eq!(b.get(&id).sync_status, SyncStatus::Synced);
}

#[tokio::test]
async fn unknown_fields_survive_an_edit_on_the_desktop() {
    let (server, a, _b, id) = shared_note(None).await;
    let path = format!("/notes/{id}.json");
    let mut json: serde_json::Value = serde_json::from_slice(&server.dav().files[&path].0).unwrap();
    json["futureAndroidField"] = serde_json::json!({ "x": 1 });
    json["updatedAt"] = serde_json::json!(json["updatedAt"].as_i64().unwrap() + 1);
    server.dav().put(&path, json.to_string().into_bytes());

    a.sync().await;
    a.edit(&id, "edited").await;
    a.sync().await;

    let note = server.note_at(&path);
    assert_eq!(note.content, "edited");
    assert_eq!(note.extra["futureAndroidField"]["x"], 1);
}

#[tokio::test]
async fn an_edit_saved_while_the_upload_is_running_stays_pending() {
    let server = Server::start().await;
    let a = Device::connected_to(&server).await;
    let id = a.write("Hello", None).await;

    let (app, note_id) = (a.handle(), id.clone());
    server.dav().during_put = Some(Box::new(move |_| {
        let mut note = local_store::get_note(&app, &note_id).unwrap();
        note.content = "typed meanwhile".to_string();
        note.updated_at += 1;
        local_store::put_note(&app, &note);
    }));
    a.sync().await;
    assert_eq!(a.get(&id).content, "typed meanwhile");
    assert_eq!(a.get(&id).sync_status, SyncStatus::Pending);

    a.sync().await;
    let path = format!("/notes/{id}.json");
    assert_eq!(server.note_at(&path).content, "typed meanwhile");
}

// ── Konflikte ────────────────────────────────────────────────────────────────

#[tokio::test]
async fn text_changed_on_both_devices_is_a_conflict_and_loses_nothing() {
    let (server, a, b, id) = shared_note(None).await;
    a.edit(&id, "from a").await;
    b.edit(&id, "from b").await;
    b.sync().await;
    assert_eq!(a.sync().await.conflicts_detected, 1);

    let path = format!("/notes/{id}.json");
    assert_eq!(a.get(&id).sync_status, SyncStatus::Conflict);
    assert_eq!(a.get(&id).content, "from a");
    assert_eq!(server.note_at(&path).content, "from b");

    a.resolve(&id, "keep_mine").await.unwrap();
    a.sync().await;
    b.sync().await;
    assert_eq!(server.note_at(&path).content, "from a");
    assert_eq!(b.get(&id).content, "from a");
}

#[tokio::test]
async fn an_older_foreign_edit_is_not_overwritten_either() {
    let (server, a, b, id) = shared_note(None).await;
    b.edit(&id, "from b").await;
    a.edit(&id, "from a, later").await;
    b.sync().await;
    a.sync().await;

    assert_eq!(a.get(&id).sync_status, SyncStatus::Conflict);
    let path = format!("/notes/{id}.json");
    assert_eq!(server.note_at(&path).content, "from b");
}

#[tokio::test]
async fn using_the_server_version_takes_the_foreign_text() {
    let (_server, a, b, id) = shared_note(None).await;
    a.edit(&id, "from a").await;
    b.edit(&id, "from b").await;
    b.sync().await;
    a.sync().await;

    a.resolve(&id, "use_server").await.unwrap();
    assert_eq!(a.get(&id).content, "from b");
    assert_eq!(a.get(&id).sync_status, SyncStatus::Synced);
}

#[tokio::test]
async fn using_the_server_version_takes_its_folder_too() {
    let (_server, a, b, id) = shared_note(None).await;
    b.create_folder("Work", false).await;
    b.edit(&id, "from b").await;
    b.move_to(&id, Some("Work")).await;
    a.edit(&id, "from a").await;
    tick();
    b.edit(&id, "from b again").await;
    b.sync().await;
    b.sync().await;
    a.sync().await;
    assert_eq!(a.get(&id).sync_status, SyncStatus::Conflict);

    a.resolve(&id, "use_server").await.unwrap();
    assert_eq!(a.get(&id).content, "from b again");
    assert_eq!(a.get(&id).folder_name.as_deref(), Some("Work"));
}

#[tokio::test]
async fn comparing_shows_the_server_version_and_decides_nothing() {
    let (server, a, b, id) = shared_note(None).await;
    b.create_folder("Work", false).await;
    a.edit(&id, "from a").await;
    b.edit(&id, "from b").await;
    b.move_to(&id, Some("Work")).await;
    b.sync().await;
    b.sync().await; // räumt die Datei am alten Platz weg
    a.sync().await;
    server.take_writes();
    let compare = || crate::get_server_version(id.clone(), a.handle(), a.app.state());

    let theirs = compare().await.unwrap();
    assert_eq!(theirs.content, "from b");
    assert_eq!(theirs.folder_name.as_deref(), Some("Work"));
    assert_eq!(a.get(&id).content, "from a");
    assert_eq!(a.get(&id).sync_status, SyncStatus::Conflict);
    assert_eq!(server.take_writes(), Vec::<String>::new());

    server.dav().files.remove(&format!("/notes/Work/{id}.json"));
    assert!(matches!(compare().await, Err(AppError::GoneFromServer)));
    a.resolve(&id, "keep_mine").await.unwrap();
    a.sync().await;
    assert_eq!(
        server.note_at(&format!("/notes/{id}.json")).content,
        "from a"
    );
}

// ── Schutz vor Massenlöschung ────────────────────────────────────────────────

#[tokio::test]
async fn a_note_deleted_on_the_server_lands_in_the_trash() {
    let (server, a, _b, id) = shared_note(None).await;
    a.write("Other", None).await;
    a.sync().await;
    server.dav().files.remove(&format!("/notes/{id}.json"));
    a.sync().await;

    assert_eq!(a.get(&id).sync_status, SyncStatus::DeletedOnServer);
    assert!(a.get(&id).trashed_at.is_some());
}

#[tokio::test]
async fn an_empty_server_deletes_nothing() {
    let (server, a, _b, id) = shared_note(None).await;
    server.dav().files.clear();
    a.sync().await;
    assert!(a.get(&id).trashed_at.is_none());
}

#[tokio::test]
async fn a_failing_server_deletes_nothing() {
    let (server, a, _b, id) = shared_note(Some("Work")).await;
    let other = a.write("Other", None).await;
    a.sync().await;
    for request in [
        "PROPFIND /notes/".to_string(),
        "PROPFIND /notes/Work/".to_string(),
        format!("GET /notes/Work/{id}.json"),
        "GET /notes-e2ee/e2ee.json".to_string(),
    ] {
        server.fail(&request, 500);
        let summary = a.sync().await;
        server.recover();
        // Ohne die Auflistung oder das Gate wurde nichts abgeglichen, das muss die Fußzeile erfahren
        if request == "PROPFIND /notes/" || request.contains("e2ee") {
            assert!(summary.gate_error.is_some(), "{request}");
        }
        for note in [&id, &other] {
            assert!(a.get(note).trashed_at.is_none(), "{request}");
            assert_eq!(a.get(note).sync_status, SyncStatus::Synced, "{request}");
        }
    }
}

#[tokio::test]
async fn failing_shared_files_are_not_overwritten() {
    let (server, a, b, id) = shared_note(Some("Work")).await;
    a.create_folder("Only A", false).await;
    a.sync().await;
    tick();
    crate::delete_note_permanent(id, a.handle()).await.unwrap();
    a.sync().await;

    for file in ["folders.json", "deletions.json"] {
        let path = format!("/notes/{file}");
        let before = server.dav().files[&path].0.clone();
        server.fail(&format!("GET {path}"), 500);
        let gone = b.write("Short-lived", None).await;
        b.sync().await;
        crate::delete_note_permanent(gone, b.handle())
            .await
            .unwrap();
        b.sync().await;
        server.recover();
        let after = server.dav().files[&path].0.clone();
        assert_eq!(
            String::from_utf8(after).unwrap(),
            String::from_utf8(before).unwrap(),
            "{file} was overwritten although it could not be read"
        );
    }
}

#[tokio::test]
async fn an_encrypted_folder_is_never_touched() {
    let (server, a, _b, id) = shared_note(None).await;
    let marker = br#"{"format":"simple-notes-e2ee","version":1}"#;
    server.dav().put(MARKER, marker.to_vec());
    a.edit(&id, "must not leave this device").await;
    server.dav().requests.clear();

    let blocked = a.sync().await.gate_error;
    assert!(matches!(blocked, Some(AppError::E2eeBlocked)));
    assert_eq!(server.dav().requests, ["GET /notes-e2ee/e2ee.json"]);
    assert_eq!(a.get(&id).sync_status, SyncStatus::Pending);
}

// ── Verschlüsselter Ordner ───────────────────────────────────────────────────

const MARKER: &str = "/notes-e2ee/e2ee.json";
const IMAGE: &str = "0123456789abcdef.png";

/// Marker und Masterkey aus den Testvektoren, die auch Android prüft.
fn vector_marker() -> (Vec<u8>, Vec<u8>) {
    let all: serde_json::Value =
        serde_json::from_str(include_str!("../testdata/e2ee-vectors.json")).unwrap();
    let case = &all["marker"];
    let key = hex::decode(case["masterKey"].as_str().unwrap()).unwrap();
    (case["json"].to_string().into_bytes(), key)
}

/// Ordner, den Android schon verschlüsselt hat, und zwei Geräte mit Schlüssel.
async fn two_encrypted_devices() -> (Server, Device, Device, Vec<u8>) {
    let server = Server::start().await;
    let (marker, key) = vector_marker();
    for dir in ["/notes/", "/notes-e2ee/", "/notes-e2ee-assets/"] {
        server.dav().dirs.insert(dir.to_string());
    }
    server.dav().put(MARKER, marker);
    let a = Device::connected_with(&server, Some(&key)).await;
    let b = Device::connected_with(&server, Some(&key)).await;
    (server, a, b, key)
}

async fn shared_encrypted_note(
    folder: Option<&str>,
) -> (Server, Device, Device, String, String, Vec<u8>) {
    let (server, a, b, key) = two_encrypted_devices().await;
    if let Some(f) = folder {
        a.create_folder(f, false).await;
    }
    let id = a.write("Note", folder).await;
    a.sync().await;
    b.sync().await;
    assert_eq!(b.get(&id).sync_status, SyncStatus::Synced);
    assert_eq!(b.get(&id).folder_name.as_deref(), folder);
    server.take_writes();
    let path = format!("/notes-e2ee/{id}.json");
    assert_eq!(server.notes(), [path.clone()]);
    (server, a, b, id, path, key)
}

#[tokio::test]
async fn an_encrypted_folder_round_trips_without_any_plaintext() {
    let (server, a, b, _key) = two_encrypted_devices().await;
    // Auch mit eingeschaltetem Markdown-Export verlässt kein Klartext das Gerät.
    let settings = a.app.handle().store("settings.json").unwrap();
    settings.set("markdown_export", true);
    a.create_folder("Secret folder", false).await;
    assets::save_asset(a.app.handle(), IMAGE, b"secret pixels").unwrap();
    let id = a.write("Secret title", Some("Secret folder")).await;
    a.edit(&id, &format!("secret text ![x](.assets/{IMAGE})"))
        .await;
    let gone = a.write("Secret and short-lived", None).await;
    a.sync().await;
    crate::delete_note_permanent(gone, a.handle())
        .await
        .unwrap();
    a.sync().await;
    b.sync().await;

    let note = b.get(&id);
    assert_eq!(note.title, "Secret title");
    assert_eq!(note.folder_name.as_deref(), Some("Secret folder"));
    assert_eq!(b.folders().await, ["Secret folder"]);
    let image = assets::asset_path(b.app.handle(), IMAGE).unwrap();
    assert_eq!(std::fs::read(image).unwrap(), b"secret pixels");

    let dav = server.dav();
    let files: Vec<&str> = dav.files.keys().map(String::as_str).collect();
    let image_path = format!("/notes-e2ee-assets/{IMAGE}");
    let note_path = format!("/notes-e2ee/{id}.json");
    let mut expected = vec![
        image_path.as_str(),
        "/notes-e2ee/deletions.json",
        MARKER,
        "/notes-e2ee/folders.json",
        note_path.as_str(),
    ];
    expected.sort_unstable();
    assert_eq!(files, expected);
    for (path, (body, _)) in dav.files.iter().filter(|(p, _)| *p != MARKER) {
        assert!(body.starts_with(b"SNC1"), "{path} is not encrypted");
    }
    assert!(
        dav.requests
            .iter()
            .all(|r| !r.contains("ecret") && !r.contains("/notes-md")),
        "{:?}",
        dav.requests
    );
    drop(dav);

    server.take_writes();
    for device in [&a, &b] {
        device.sync().await;
    }
    assert_eq!(server.take_writes(), [""; 0]);
}

/// Gefahr 5: alter und neuer Platz sind dieselbe Datei, das Aufräumen darf sie nicht löschen.
#[tokio::test]
async fn moving_and_renaming_never_deletes_the_encrypted_file() {
    let (server, a, b, id, path, _key) = shared_encrypted_note(None).await;
    a.create_folder("Work", false).await;
    a.move_to(&id, Some("Work")).await;
    a.sync().await;
    a.sync().await;
    b.sync().await;
    assert_eq!(b.get(&id).folder_name.as_deref(), Some("Work"));

    tick();
    crate::rename_folder("Work".into(), "Job".into(), a.handle())
        .await
        .unwrap();
    a.sync().await;
    a.sync().await;
    b.sync().await;
    assert_eq!(b.get(&id).folder_name.as_deref(), Some("Job"));
    assert_eq!(b.folders().await, ["Job"]);

    a.delete_folder("Job", true).await;
    a.sync().await;
    a.sync().await;
    b.sync().await;
    assert_eq!(b.get(&id).folder_name, None);
    assert!(b.get(&id).trashed_at.is_none());
    assert_eq!(b.folders().await, [""; 0]);

    assert_eq!(server.notes(), [path]);
    let writes = server.take_writes();
    assert!(
        writes.iter().all(|w| w.starts_with("PUT /notes-e2ee/")),
        "{writes:?}"
    );
}

/// Alle Ordner sind dort dieselbe Wurzel: ein Listing je Lauf und eins vor dem Hochladen.
#[tokio::test]
async fn encrypted_uploads_from_many_folders_list_the_server_once() {
    let (server, a, _b, id, _path, _key) = shared_encrypted_note(None).await;
    let mut ids = vec![id];
    for folder in ["Work", "Home", "Trips"] {
        a.create_folder(folder, false).await;
        ids.push(a.write(folder, Some(folder)).await);
    }
    a.sync().await;
    for id in &ids {
        a.edit(id, "changed").await;
    }
    server.dav().requests.clear();
    assert_eq!(a.sync().await.notes_uploaded, 4);
    let requests = std::mem::take(&mut server.dav().requests);
    let listings = requests
        .iter()
        .filter(|r| *r == "PROPFIND /notes-e2ee/")
        .count();
    assert_eq!(listings, 2, "{requests:?}");
}

#[tokio::test]
async fn a_local_only_folder_takes_the_note_off_the_encrypted_server() {
    let (server, a, b, id, path, _key) = shared_encrypted_note(None).await;
    let other = a.write("Other", None).await;
    a.sync().await;
    a.create_folder("Private", true).await;
    a.move_to(&id, Some("Private")).await;
    a.sync().await;
    assert_eq!(server.notes(), [format!("/notes-e2ee/{other}.json")]);
    assert!(a.get(&id).trashed_at.is_none());

    a.move_to(&id, None).await;
    a.sync().await;
    a.sync().await;
    assert!(server.notes().contains(&path));
    b.sync().await;
    assert!(b.get(&id).trashed_at.is_none());
}

#[tokio::test]
async fn encrypted_edits_on_both_devices_are_one_conflict_and_lose_nothing() {
    let (server, a, b, id, path, _key) = shared_encrypted_note(Some("Work")).await;
    a.edit(&id, "from A").await;
    b.edit(&id, "from B").await;
    a.sync().await;
    b.sync().await;
    assert_eq!(b.get(&id).sync_status, SyncStatus::Conflict);
    assert_eq!(b.get(&id).content, "from B");
    let note_writes = server
        .take_writes()
        .into_iter()
        .filter(|w| w.contains(&path));
    assert_eq!(note_writes.count(), 1);

    b.resolve(&id, "use_server").await.unwrap();
    let resolved = b.get(&id);
    assert_eq!(resolved.content, "from A");
    assert_eq!(resolved.folder_name.as_deref(), Some("Work"));
    assert_eq!(resolved.sync_status, SyncStatus::Synced);
}

#[tokio::test]
async fn files_that_do_not_decrypt_are_left_alone() {
    let (server, a, b, id, path, key) = shared_encrypted_note(Some("Work")).await;
    assets::save_asset(a.app.handle(), IMAGE, b"pixels").unwrap();
    let with_image = a.write("Image", None).await;
    a.edit(&with_image, &format!("![x](.assets/{IMAGE})")).await;
    let gone = a.write("Short-lived", None).await;
    a.sync().await;
    crate::delete_note_permanent(gone, a.handle())
        .await
        .unwrap();
    a.sync().await;

    // Vertauscht, abgeschnitten, Klartext: nichts davon gehört zu diesem Dateinamen.
    let swapped = crypto::seal(&key, "note:other", b"{}").unwrap();
    let broken = [
        (path.clone(), swapped.clone()),
        (format!("/notes-e2ee/{with_image}.json"), b"SNC1".to_vec()),
        ("/notes-e2ee/folders.json".to_string(), b"[]".to_vec()),
        ("/notes-e2ee/deletions.json".to_string(), swapped),
    ];
    for (path, body) in &broken {
        server.dav().put(path, body.clone());
    }
    b.create_folder("Only B", false).await;
    let new = b.write("New", None).await;
    b.sync().await;
    b.sync().await;

    for (path, body) in &broken {
        assert_eq!(&server.dav().files[path].0, body, "{path} was overwritten");
    }
    assert!(b.get(&id).trashed_at.is_none());
    assert_eq!(b.get(&id).content, "Note text");
    assert!(b.find(&with_image).is_none());
    assert!(server.notes().contains(&format!("/notes-e2ee/{new}.json")));
    // B kennt die Notiz mit dem Bild nicht, also darf B das Bild nicht für verwaist halten.
    let image_path = format!("/notes-e2ee-assets/{IMAGE}");
    assert!(server.dav().files.contains_key(&image_path));
}

#[tokio::test]
async fn an_image_that_does_not_decrypt_is_not_saved() {
    let (server, a, b, _key) = two_encrypted_devices().await;
    let image_path = format!("/notes-e2ee-assets/{IMAGE}");
    server.dav().put(&image_path, b"not a container".to_vec());
    let id = a.write("Image", None).await;
    a.edit(&id, &format!("![x](.assets/{IMAGE})")).await;
    a.sync().await;
    b.sync().await;
    assert!(b.find(&id).is_some());
    for device in [&a, &b] {
        assert!(!assets::is_cached(device.app.handle(), IMAGE));
    }
    assert!(server.dav().files.contains_key(&image_path));
}

#[tokio::test]
async fn a_device_with_a_key_never_falls_back_to_plaintext() {
    let (server, a, b, id, _path, key) = shared_encrypted_note(None).await;
    let (marker, _) = vector_marker();

    // Marker weg: anderswo ausgeschaltet oder vom Serverbetreiber gelöscht.
    server.dav().files.remove(MARKER);
    a.edit(&id, "must stay here").await;
    let blocked = a.sync().await.gate_error;
    assert!(matches!(blocked, Some(AppError::E2eeMarkerGone)));
    assert!(matches!(
        a.resolve(&id, "use_server").await,
        Err(AppError::E2eeMarkerGone)
    ));
    assert_eq!(server.take_writes(), [""; 0]);

    // Marker zurück: es geht von selbst weiter.
    server.dav().put(MARKER, marker);
    assert!(a.sync().await.gate_error.is_none());
    b.sync().await;
    assert_eq!(b.get(&id).content, "must stay here");
    server.take_writes();

    // Schlüssel passt nicht mehr, weil anderswo neu eingerichtet wurde.
    let target = a.client.e2ee_marker_url();
    e2ee::save_key(a.app.handle(), &target, &[1; 32]).unwrap();
    a.edit(&id, "sealed with the wrong key").await;
    let blocked = a.sync().await.gate_error;
    assert!(matches!(blocked, Some(AppError::E2eeBlocked)));

    // Schlüsseldatei kaputt: Mit Marker hilft die Passphrase, ohne ist es nicht „kein Schlüssel".
    std::fs::write(a.dir.join("e2ee_key.json"), "{").unwrap();
    let blocked = a.sync().await.gate_error;
    assert!(matches!(blocked, Some(AppError::E2eeBlocked)));
    server.dav().files.remove(MARKER);
    let blocked = a.sync().await.gate_error;
    assert!(matches!(blocked, Some(AppError::E2eeMarkerGone)));
    assert_eq!(server.take_writes(), [""; 0]);

    // Schlüssel eines anderen Ziels zählt hier nicht.
    e2ee::save_key(a.app.handle(), "http://other/notes-e2ee/e2ee.json", &key).unwrap();
    server.dav().put(MARKER, vector_marker().0);
    let blocked = a.sync().await.gate_error;
    assert!(matches!(blocked, Some(AppError::E2eeBlocked)));
    assert_eq!(server.take_writes(), [""; 0]);
}

#[cfg(unix)]
#[tokio::test]
async fn the_key_file_is_private() {
    use std::os::unix::fs::PermissionsExt;
    let (_server, a, _b, _key) = two_encrypted_devices().await;
    let file = a.dir.join("e2ee_key.json");
    // Auch beim Überschreiben einer zu offenen Datei.
    std::fs::set_permissions(&file, PermissionsExt::from_mode(0o644)).unwrap();
    e2ee::save_key(a.app.handle(), "target", &[1; 32]).unwrap();
    let mode = std::fs::metadata(&file).unwrap().permissions().mode();
    assert_eq!(mode & 0o777, 0o600);
}

// ── Beitritt ─────────────────────────────────────────────────────────────────

const PASSPHRASE: &str = "Grüße aus Köln 🔐";
const RECOVERY_CODE: &str = "7gtv 1s18 3vk6 4qge ktsy 6wdc";
const LEDGER: &str = "/notes-e2ee/deletions.json";

/// Wie Androids Migration: jede Notiz versiegelt in den neuen Ordner, die Löschliste zuletzt. Der
/// Klartext bleibt liegen. Gibt das Handy zurück, das jetzt verschlüsselt synct.
async fn phone_encrypts(server: &Server) -> Device {
    let (marker, key) = vector_marker();
    {
        let mut dav = server.dav();
        for dir in ["/notes-e2ee/", "/notes-e2ee-assets/"] {
            dav.dirs.insert(dir.to_string());
        }
        dav.put(MARKER, marker);
        let plain: Vec<(String, Vec<u8>)> = dav
            .files
            .iter()
            .filter(|(p, _)| p.starts_with("/notes/"))
            .map(|(p, (body, _))| (p["/notes/".len()..].to_string(), body.clone()))
            .collect();
        for (path, body) in plain
            .iter()
            .filter(|(p, _)| is_note_path(&format!("/notes/{p}")))
        {
            let (folder, file) = path.rsplit_once('/').unwrap_or(("", path));
            let mut note: serde_json::Value = serde_json::from_slice(body).unwrap();
            if !folder.is_empty() {
                note["folderName"] = folder.into();
            }
            let context = crypto::note_context(file.trim_end_matches(".json"));
            let sealed = crypto::seal(&key, &context, note.to_string().as_bytes()).unwrap();
            dav.put(&format!("/notes-e2ee/{file}"), sealed);
        }
        let shared = |name: &str| {
            plain
                .iter()
                .find(|(p, _)| p == name)
                .map(|(_, b)| b.clone())
        };
        if let Some(folders) = shared("folders.json") {
            let sealed = crypto::seal(&key, crypto::FOLDERS, &folders).unwrap();
            dav.put("/notes-e2ee/folders.json", sealed);
        }
        let ledger = shared("deletions.json")
            .unwrap_or_else(|| br#"{"version":1,"deletedNotes":[]}"#.to_vec());
        let sealed = crypto::seal(&key, crypto::DELETIONS, &ledger).unwrap();
        dav.put(LEDGER, sealed);
    }
    Device::connected_with(server, Some(&key)).await
}

/// Und wieder aus: Klartext frisch vom Handy, der verschlüsselte Ordner ist weg.
fn phone_decrypts(server: &Server, phone: &Device) {
    let mut dav = server.dav();
    dav.files
        .retain(|p, _| p.starts_with("/notes/") && !is_note_path(p));
    dav.dirs.retain(|d| !d.starts_with("/notes-e2ee"));
    for note in local_store::list_notes(phone.app.handle()) {
        let dir = note.folder_name.as_ref().map(|f| format!("{f}/"));
        let path = format!("/notes/{}{}.json", dir.unwrap_or_default(), note.id);
        dav.dirs.insert(parent_of(&path));
        dav.put(&path, serde_json::to_vec(&note).unwrap());
    }
}

/// Alles, was ein abgebrochener Wechsel nicht verändern darf.
fn local_state(device: &Device) -> (Vec<String>, usize, bool) {
    let mut notes: Vec<String> = local_store::list_notes(device.app.handle())
        .iter()
        .map(|n| serde_json::to_string(n).unwrap())
        .collect();
    notes.sort();
    let etags = load_bases(device.app.handle()).etags.len();
    (notes, etags, device.dir.join("e2ee_key.json").exists())
}

fn conflicts(device: &Device) -> Vec<String> {
    let notes = local_store::list_notes(device.app.handle());
    let open = notes
        .into_iter()
        .filter(|n| n.sync_status == SyncStatus::Conflict);
    open.map(|n| n.title).collect()
}

#[tokio::test]
async fn joining_keeps_the_changes_of_both_sides() {
    let server = Server::start().await;
    let desktop = Device::connected_to(&server).await;
    for folder in ["Work", "Home"] {
        desktop.create_folder(folder, false).await;
    }
    let same = desktop.write("Same", Some("Work")).await;
    let mine = desktop.write("Mine", None).await;
    let theirs = desktop.write("Theirs", Some("Work")).await;
    let both = desktop.write("Both", None).await;
    let moved_there = desktop.write("Moved there", None).await;
    let moved_here = desktop.write("Moved here", None).await;
    let purged = desktop.write("Purged", None).await;
    desktop.sync().await;

    let phone = phone_encrypts(&server).await;
    assert_eq!(phone.get(&same).folder_name.as_deref(), Some("Work"));
    // Diese beiden ändert der Desktop zuerst, die Fassung auf dem Server ist also jünger.
    desktop.edit(&moved_there, "desktop").await;
    desktop.move_to(&moved_here, Some("Work")).await;
    phone.edit(&theirs, "phone").await;
    phone.edit(&both, "phone").await;
    phone.move_to(&moved_there, Some("Home")).await;
    phone.edit(&moved_here, "phone").await;
    let only_phone = phone.write("Only phone", Some("Home")).await;
    crate::delete_note_permanent(purged.clone(), phone.handle())
        .await
        .unwrap();
    phone.sync().await;

    desktop.edit(&mine, "desktop").await;
    desktop.edit(&both, "desktop").await;
    let only_desktop = desktop.write("Only desktop", Some("Work")).await;
    let blocked = desktop.sync().await.gate_error;
    assert!(matches!(blocked, Some(AppError::E2eeBlocked)));
    assert_eq!(
        desktop.e2ee_status().blocked.as_deref(),
        Some("e2ee_active")
    );

    server.take_writes();
    desktop.join(PASSPHRASE).await.unwrap();
    assert_eq!(server.take_writes(), [""; 0], "joining only reads");
    let status = desktop.e2ee_status();
    assert!(status.encrypted && status.blocked.is_none());

    for device in [&desktop, &phone, &desktop] {
        assert!(device.sync().await.gate_error.is_none());
    }
    assert_eq!(conflicts(&desktop), ["Both"]);
    assert_eq!(conflicts(&phone), [""; 0]);
    assert_eq!(desktop.get(&both).content, "desktop");
    assert_eq!(phone.get(&both).content, "phone");
    let expected = [
        (&same, "Same text", Some("Work")),
        (&mine, "desktop", None),
        (&theirs, "phone", Some("Work")),
        (&moved_there, "desktop", Some("Home")),
        (&moved_here, "phone", Some("Work")),
        (&only_phone, "Only phone text", Some("Home")),
        (&only_desktop, "Only desktop text", Some("Work")),
    ];
    for device in [&desktop, &phone] {
        for (id, content, folder) in expected {
            let note = device.get(id);
            assert_eq!(note.content, content, "{}", note.title);
            assert_eq!(note.folder_name.as_deref(), folder, "{}", note.title);
            assert_eq!(note.sync_status, SyncStatus::Synced, "{}", note.title);
            assert!(note.trashed_at.is_none(), "{}", note.title);
        }
    }
    // Auf dem Handy endgültig gelöscht: wie bei jedem Sync, nicht wieder hochgeladen.
    assert!(!server
        .notes()
        .contains(&format!("/notes-e2ee/{purged}.json")));
    assert!(phone.find(&purged).is_none());
    assert!(desktop
        .find(&purged)
        .is_none_or(|n| n.trashed_at.is_some() || n.sync_status == SyncStatus::DeletedOnServer));
}

/// Ein Desktop mit eigener Notiz, dazu eine vom Handy geänderte im verschlüsselten Ordner.
async fn locked_desktop() -> (Server, Device, String) {
    let (server, desktop, _b, id) = shared_note(None).await;
    let phone = phone_encrypts(&server).await;
    phone.edit(&id, "phone").await;
    phone.sync().await;
    desktop.write("Only desktop", None).await;
    desktop.sync().await;
    server.take_writes();
    (server, desktop, id)
}

#[tokio::test]
async fn a_wrong_secret_changes_nothing() {
    let (server, desktop, _id) = locked_desktop().await;
    let before = local_state(&desktop);
    for secret in ["", "Grüße aus Köln", "0000 0000 0000 0000 0000 0000"] {
        let result = desktop.join(secret).await;
        assert!(matches!(result, Err(AppError::E2eeWrongSecret)), "{secret}");
    }
    assert_eq!(local_state(&desktop), before);
    assert_eq!(server.take_writes(), [""; 0]);
    let blocked = desktop.sync().await.gate_error;
    assert!(matches!(blocked, Some(AppError::E2eeBlocked)));
}

#[tokio::test]
async fn a_failed_join_changes_nothing() {
    let (server, desktop, id) = locked_desktop().await;
    let before = local_state(&desktop);
    let path = format!("/notes-e2ee/{id}.json");
    // Das andere Gerät ist noch nicht fertig.
    let ledger = server.dav().files.remove(LEDGER).unwrap();
    let result = desktop.join(PASSPHRASE).await;
    assert!(matches!(result, Err(AppError::E2eeNotReady)), "{result:?}");
    server.dav().files.insert(LEDGER.to_string(), ledger);
    // Serverfehler mitten im Lesen.
    for request in [
        format!("GET {LEDGER}"),
        format!("GET {path}"),
        "PROPFIND /notes-e2ee/".into(),
    ] {
        server.fail(&request, 500);
        assert!(desktop.join(PASSPHRASE).await.is_err(), "{request}");
        server.recover();
    }
    // Eine Notiz, die sich nicht entschlüsseln lässt.
    let good = server.dav().files[&path].clone();
    server.dav().put(&path, b"SNC1 broken".to_vec());
    let result = desktop.join(PASSPHRASE).await;
    assert!(matches!(&result, Err(AppError::E2eeUnreadable(ids)) if *ids == id));
    server.dav().files.insert(path, good);

    assert_eq!(local_state(&desktop), before);
    assert_eq!(server.take_writes(), [""; 0]);
    let blocked = desktop.sync().await.gate_error;
    assert!(matches!(blocked, Some(AppError::E2eeBlocked)));

    desktop.join(RECOVERY_CODE).await.unwrap();
    desktop.sync().await;
    assert_eq!(desktop.get(&id).content, "phone");
    assert_eq!(
        server
            .notes()
            .iter()
            .filter(|p| p.contains("-e2ee"))
            .count(),
        2
    );
}

#[tokio::test]
async fn joining_again_after_a_crash_keeps_conflicts_open() {
    let (server, desktop, _b, both) = shared_note(None).await;
    let mine = desktop.write("Mine", None).await;
    let theirs = desktop.write("Theirs", None).await;
    desktop.sync().await;
    let phone = phone_encrypts(&server).await;
    phone.edit(&both, "phone").await;
    phone.edit(&theirs, "phone").await;
    phone.sync().await;
    desktop.edit(&both, "desktop").await;
    desktop.edit(&mine, "desktop").await;
    desktop.join(PASSPHRASE).await.unwrap();

    // Alles außer dem Schlüssel war schon geschrieben.
    std::fs::remove_file(desktop.dir.join("e2ee_key.json")).unwrap();
    let blocked = desktop.sync().await.gate_error;
    assert!(matches!(blocked, Some(AppError::E2eeBlocked)));
    desktop.edit(&theirs, "desktop after phone").await;
    desktop.join(PASSPHRASE).await.unwrap();
    desktop.sync().await;
    phone.sync().await;

    assert_eq!(conflicts(&desktop), ["Note"]);
    assert_eq!(desktop.get(&both).content, "desktop");
    assert_eq!(phone.get(&both).content, "phone");
    assert_eq!(phone.get(&mine).content, "desktop");
    assert_eq!(phone.get(&theirs).content, "desktop after phone");
}

/// Kein Platz bei einer der drei Dateien: die alten bleiben heil, und ein neuer Versuch gelingt.
#[tokio::test]
async fn a_full_disk_while_joining_loses_nothing() {
    for file in ["local", "sync_state", "e2ee_key"] {
        let (server, desktop, _b, both) = shared_note(None).await;
        let theirs = desktop.write("Theirs", None).await;
        desktop.sync().await;
        let phone = phone_encrypts(&server).await;
        phone.edit(&both, "phone").await;
        phone.edit(&theirs, "phone").await;
        phone.sync().await;
        desktop.edit(&both, "desktop").await;
        let only_desktop = desktop.write("Only desktop", None).await;
        desktop.sync().await;

        let path = desktop.dir.join(file).with_extension("json");
        let before = std::fs::read(&path).ok();
        // Steht der neuen Datei im Weg.
        let tmp = path.with_extension("tmp");
        std::fs::create_dir(&tmp).unwrap();
        let result = desktop.join(PASSPHRASE).await;
        assert!(matches!(result, Err(AppError::StorageError(_))), "{file}");
        assert_eq!(std::fs::read(&path).ok(), before, "{file}");
        server.take_writes();
        let blocked = desktop.sync().await.gate_error;
        assert!(matches!(blocked, Some(AppError::E2eeBlocked)), "{file}");
        assert_eq!(server.take_writes(), [""; 0], "{file}");

        std::fs::remove_dir(&tmp).unwrap();
        desktop.join(PASSPHRASE).await.unwrap();
        desktop.sync().await;
        phone.sync().await;
        assert_eq!(conflicts(&desktop), ["Note"], "{file}");
        assert_eq!(desktop.get(&both).content, "desktop", "{file}");
        assert_eq!(phone.get(&both).content, "phone", "{file}");
        assert_eq!(desktop.get(&theirs).content, "phone", "{file}");
        assert_eq!(phone.get(&only_desktop).title, "Only desktop", "{file}");
    }
}

#[tokio::test]
async fn saving_to_a_full_disk_is_an_error() {
    let server = Server::start().await;
    let a = Device::connected_to(&server).await;
    let id = a.write("Note", None).await;
    let file = a.dir.join("local.json");
    let before = std::fs::read(&file).unwrap();
    std::fs::create_dir(a.dir.join("local.tmp")).unwrap();
    let mut note = a.get(&id);
    note.content = "does not fit".to_string();
    let result = crate::save_note(note, a.handle()).await;
    assert!(matches!(result, Err(AppError::StorageError(_))));
    assert_eq!(std::fs::read(&file).unwrap(), before);
}

#[tokio::test]
async fn replacing_the_local_notes_with_an_encrypted_folder_asks_for_the_secret_first() {
    let (encrypted, _a, _b, id) = shared_note(Some("Work")).await;
    let _phone = phone_encrypts(&encrypted).await;
    let (_plain, desktop, _c, old) = shared_note(None).await;
    let before = local_state(&desktop);

    let uri = encrypted.http.uri();
    let args = || (uri.clone(), "u".to_string(), "p".to_string(), None);
    let (url, user, password, folder) = args();
    let state = crate::e2ee_check(url, user, password, folder, desktop.handle()).await;
    assert_eq!(state.unwrap().blocked.as_deref(), Some("e2ee_active"));
    let result = desktop.replace_with(&encrypted, None).await;
    assert!(matches!(result, Err(AppError::E2eeBlocked)));
    let result = desktop.replace_with(&encrypted, Some("wrong")).await;
    assert!(matches!(result, Err(AppError::E2eeWrongSecret)));
    let ledger = encrypted.dav().files.remove(LEDGER).unwrap();
    let result = desktop.replace_with(&encrypted, Some(PASSPHRASE)).await;
    assert!(matches!(result, Err(AppError::E2eeNotReady)));
    encrypted.dav().files.insert(LEDGER.to_string(), ledger);
    assert_eq!(local_state(&desktop), before);

    encrypted.take_writes();
    desktop
        .replace_with(&encrypted, Some(PASSPHRASE))
        .await
        .unwrap();
    assert!(desktop.find(&old).is_none());
    assert_eq!(desktop.get(&id).folder_name.as_deref(), Some("Work"));
    let writes = encrypted.take_writes();
    let note_path = |r: &String| is_note_path(r.split_once(' ').unwrap().1);
    assert!(!writes.iter().any(note_path), "{writes:?}");
    let (url, user, password, folder) = args();
    let state = crate::e2ee_check(url, user, password, folder, desktop.handle()).await;
    let state = state.unwrap();
    assert_eq!((state.blocked, state.encrypted), (None, true));
}

#[tokio::test]
async fn joining_finds_the_shared_text_without_a_remembered_one() {
    let (server, desktop, _b, mine) = shared_note(Some("Work")).await;
    let theirs = desktop.write("Theirs", None).await;
    let both = desktop.write("Both", None).await;
    let replaced = desktop.write("Replaced", None).await;
    desktop.sync().await;
    let phone = phone_encrypts(&server).await;
    for id in [&theirs, &both, &replaced] {
        phone.edit(id, "phone").await;
    }
    phone.sync().await;
    // Gesperrt, bevor die App sich Texte gemerkt hat. Angeheftet ist auch eine offene Änderung.
    let mut bases = load_bases(desktop.app.handle());
    bases.texts.clear();
    save_bases(desktop.app.handle(), &bases);
    desktop.edit(&mine, "desktop").await;
    desktop.edit(&both, "desktop").await;
    crate::pin_notes(
        vec![theirs.clone(), replaced.clone()],
        true,
        desktop.handle(),
    )
    .await
    .unwrap();
    // Diese Klartextdatei ist nicht mehr die, auf der die Änderung aufsetzt.
    let path = format!("/notes/{replaced}.json");
    let body = server.dav().files[&path].0.clone();
    server.dav().put(&path, body);

    let in_the_editor = desktop.get(&theirs).updated_at;
    desktop.join(PASSPHRASE).await.unwrap();
    assert!(desktop.get(&theirs).updated_at > in_the_editor);
    desktop.sync().await;
    let mut open = conflicts(&desktop);
    open.sort();
    assert_eq!(open, ["Both", "Replaced"]);
    assert_eq!(desktop.get(&mine).content, "desktop");
    assert_eq!(desktop.get(&theirs).content, "phone");
    assert_eq!(desktop.get(&theirs).is_pinned, Some(true));
}

#[tokio::test]
async fn an_edit_while_joining_is_kept() {
    for phone_edits in [false, true] {
        let (server, desktop, _b, id) = shared_note(None).await;
        let phone = phone_encrypts(&server).await;
        if phone_edits {
            phone.edit(&id, "phone").await;
            phone.sync().await;
        }
        let (app, note_id) = (desktop.handle(), id.clone());
        server.dav().during_get = Some(Box::new(move |_| {
            let mut note = local_store::get_note(&app, &note_id).unwrap();
            note.content = "typed while joining".to_string();
            note.updated_at = chrono::Utc::now().timestamp_millis();
            note.content_updated_at = Some(note.updated_at);
            note.sync_status = SyncStatus::Pending;
            local_store::put_note(&app, &note);
        }));
        desktop.join(PASSPHRASE).await.unwrap();
        desktop.sync().await;
        let note = desktop.get(&id);
        assert_eq!(note.content, "typed while joining");
        let expected = if phone_edits {
            SyncStatus::Conflict
        } else {
            SyncStatus::Synced
        };
        assert_eq!(note.sync_status, expected);
    }
}

#[tokio::test]
async fn a_local_only_folder_stays_out_of_the_join() {
    let (server, desktop, _b, _id) = shared_note(None).await;
    desktop.create_folder("Private", true).await;
    let private = desktop.write("Private", Some("Private")).await;
    let _phone = phone_encrypts(&server).await;
    desktop.join(PASSPHRASE).await.unwrap();
    desktop.sync().await;
    assert_eq!(desktop.get(&private).sync_status, SyncStatus::LocalOnly);
    assert!(!server.notes().iter().any(|p| p.contains(&private)));
}

// ── Anderswo ausgeschaltet ───────────────────────────────────────────────────

/// Desktop ist beigetreten, eine gemeinsame Notiz in `Work`.
async fn joined_desktop() -> (Server, Device, Device, String) {
    let (server, desktop, _b, id) = shared_note(Some("Work")).await;
    let phone = phone_encrypts(&server).await;
    desktop.join(PASSPHRASE).await.unwrap();
    desktop.sync().await;
    (server, desktop, phone, id)
}

#[tokio::test]
async fn leaving_keeps_the_changes_of_both_sides() {
    let (server, desktop, phone, id) = joined_desktop().await;
    let mine = desktop.write("Mine", None).await;
    let moved = desktop.write("Moved", Some("Work")).await;
    let moved_twice = desktop.write("Moved twice", Some("Work")).await;
    desktop.sync().await;
    phone.sync().await;
    phone.edit(&id, "phone").await;
    phone.create_folder("Home", false).await;
    phone.move_to(&moved_twice, Some("Home")).await;
    phone.sync().await;
    phone_decrypts(&server, &phone);

    desktop.edit(&mine, "desktop").await;
    desktop.move_to(&moved, None).await;
    desktop.move_to(&moved_twice, None).await;
    let only_desktop = desktop.write("Only desktop", None).await;
    let blocked = desktop.sync().await.gate_error;
    assert!(matches!(blocked, Some(AppError::E2eeMarkerGone)));
    assert_eq!(
        desktop.e2ee_status().blocked.as_deref(),
        Some("e2ee_marker_gone")
    );
    assert!(!desktop.client.encrypted_notes_left().await.unwrap());

    desktop.leave().await.unwrap();
    assert_eq!(desktop.e2ee_status(), e2ee::Status::default());
    assert!(!desktop.dir.join("e2ee_key.json").exists());
    desktop.sync().await;
    desktop.sync().await;

    assert_eq!(conflicts(&desktop), [""; 0]);
    assert_eq!(desktop.get(&id).content, "phone");
    let mut expected = [
        format!("/notes/Work/{id}.json"),
        format!("/notes/{mine}.json"),
        format!("/notes/{moved}.json"),
        format!("/notes/{moved_twice}.json"),
        format!("/notes/{only_desktop}.json"),
    ];
    expected.sort();
    assert_eq!(server.notes(), expected);
    assert_eq!(
        server.note_at(&format!("/notes/{mine}.json")).content,
        "desktop"
    );
}

/// Nur die Markierungsdatei gelöscht: in `/notes/` liegt noch der Klartext von vor der Verschlüsselung.
#[tokio::test]
async fn leaving_never_prefers_the_plaintext_from_before_the_encryption() {
    let (server, desktop, _b, edited) = shared_note(Some("Work")).await;
    desktop.create_folder("Home", false).await;
    let open = desktop.write("Open", None).await;
    let moved = desktop.write("Moved", Some("Work")).await;
    let old_client = desktop.write("Old client", None).await;
    desktop.sync().await;
    let _phone = phone_encrypts(&server).await;
    desktop.join(PASSPHRASE).await.unwrap();
    desktop.edit(&edited, "newer, encrypted").await;
    desktop.edit(&open, "synced, encrypted").await;
    desktop.move_to(&moved, Some("Home")).await;
    let only_encrypted = desktop.write("Only encrypted", None).await;
    desktop.sync().await;

    server.dav().files.remove(MARKER);
    desktop.sync().await;
    assert!(desktop.client.encrypted_notes_left().await.unwrap());
    desktop.edit(&open, "offline").await;
    crate::pin_notes(vec![moved.clone()], true, desktop.handle())
        .await
        .unwrap();
    // Ein altes Gerät schreibt danach in den Klartext.
    let path = format!("/notes/{old_client}.json");
    let mut note = server.note_at(&path);
    note.content = "old client".to_string();
    note.updated_at = chrono::Utc::now().timestamp_millis();
    note.content_updated_at = Some(note.updated_at);
    let body = serde_json::to_vec(&note).unwrap();
    server.dav().put(&path, body);

    desktop.leave().await.unwrap();
    for _ in 0..2 {
        desktop.sync().await;
    }
    assert_eq!(conflicts(&desktop), [""; 0]);
    let expected = [
        (&edited, "newer, encrypted", Some("Work")),
        (&open, "offline", None),
        (&moved, "Moved text", Some("Home")),
        (&old_client, "old client", None),
        (&only_encrypted, "Only encrypted text", None),
    ];
    for (id, content, folder) in expected {
        assert_eq!(desktop.get(id).content, content);
        assert_eq!(desktop.get(id).folder_name.as_deref(), folder);
        let dir = folder.map(|f| format!("{f}/")).unwrap_or_default();
        let path = format!("/notes/{dir}{id}.json");
        assert_eq!(server.note_at(&path).content, content);
    }
    let plain = server.notes();
    let plain = plain.iter().filter(|p| p.starts_with("/notes/"));
    assert_eq!(plain.count(), expected.len());
}

/// Nur die Markierungsdatei gelöscht, verschlüsselt war inzwischen endgültig gelöscht worden: Der alte
/// Klartext bringt das nicht zurück, auch nicht auf einem neuen Gerät.
#[tokio::test]
async fn leaving_never_brings_back_what_was_purged_while_encrypted() {
    let (server, desktop, _b, kept) = shared_note(None).await;
    let seen = desktop.write("Seen", Some("Work")).await;
    let unseen = desktop.write("Unseen", None).await;
    let edited_here = desktop.write("Edited here", None).await;
    let edited_elsewhere = desktop.write("Edited elsewhere", None).await;
    desktop.sync().await;
    let phone = phone_encrypts(&server).await;
    desktop.join(PASSPHRASE).await.unwrap();
    // Neuer als der alte Klartext, der gälte sonst als Änderung von hier.
    desktop.edit(&unseen, "edited, encrypted").await;
    let only_encrypted = desktop.write("Only encrypted", None).await;
    desktop.sync().await;
    phone.sync().await;

    tick();
    for id in [&seen, &edited_elsewhere] {
        crate::delete_note_permanent(id.clone(), phone.handle())
            .await
            .unwrap();
    }
    phone.sync().await;
    desktop.sync().await;
    assert!(desktop.find(&seen).is_none());
    // Davon erfährt der Desktop vor dem Verschwinden der Markierung nichts mehr.
    for id in [&unseen, &only_encrypted, &edited_here] {
        crate::delete_note_permanent(id.clone(), phone.handle())
            .await
            .unwrap();
    }
    phone.sync().await;

    server.dav().files.remove(MARKER);
    desktop.sync().await;
    desktop.edit(&edited_here, "edited here later").await;
    // Ein altes Gerät schreibt danach in den Klartext.
    let path = format!("/notes/{edited_elsewhere}.json");
    let mut note = server.note_at(&path);
    note.content = "edited elsewhere later".to_string();
    note.updated_at = chrono::Utc::now().timestamp_millis();
    let body = serde_json::to_vec(&note).unwrap();
    server.dav().put(&path, body);
    assert!(desktop.client.encrypted_notes_left().await.unwrap());
    desktop.leave().await.unwrap();
    let queued = crate::sync_queue::all_deletions(desktop.app.handle());
    assert!(!queued.iter().any(|d| d.id == edited_here));
    for _ in 0..2 {
        desktop.sync().await;
    }
    let fresh = Device::connected_to(&server).await;
    for id in [&seen, &unseen, &only_encrypted] {
        assert!(desktop.find(id).is_none(), "{id}");
        assert!(fresh.find(id).is_none(), "{id}");
    }
    assert_eq!(fresh.get(&kept).content, "Note text");
    assert_eq!(fresh.get(&edited_here).content, "edited here later");
    assert_eq!(
        fresh.get(&edited_elsewhere).content,
        "edited elsewhere later"
    );
    let plain = server.notes();
    let mut plain: Vec<_> = plain.iter().filter(|p| p.starts_with("/notes/")).collect();
    plain.sort();
    let mut expected = [
        format!("/notes/{kept}.json"),
        format!("/notes/{edited_here}.json"),
        format!("/notes/{edited_elsewhere}.json"),
    ];
    expected.sort();
    assert_eq!(plain, expected.iter().collect::<Vec<_>>());
}

/// Ordentlich ausgeschaltet, aber die Uhr des Handys geht nach: seine Fassung sieht älter aus.
#[tokio::test]
async fn leaving_asks_if_the_fresh_plaintext_looks_older() {
    let (server, desktop, phone, id) = joined_desktop().await;
    phone_decrypts(&server, &phone);
    let path = format!("/notes/Work/{id}.json");
    let mut note = server.note_at(&path);
    note.content = "slow clock".to_string();
    note.updated_at -= 60_000;
    note.content_updated_at = Some(note.updated_at);
    let body = serde_json::to_vec(&note).unwrap();
    server.dav().put(&path, body);
    desktop.leave().await.unwrap();
    desktop.sync().await;
    assert_eq!(conflicts(&desktop), ["Note"]);
    assert_eq!(server.note_at(&path).content, "slow clock");
}

#[tokio::test]
async fn leaving_brings_the_markdown_mirror_up_to_date() {
    let (server, desktop, phone, id) = joined_desktop().await;
    desktop.edit(&id, "while encrypted").await;
    desktop.sync().await;
    phone.sync().await;
    phone_decrypts(&server, &phone);
    desktop.set_setting("markdown_export", true);
    e2ee::leave(&desktop.client, desktop.app.handle(), true)
        .await
        .unwrap();
    desktop.sync().await;
    let markdown = server.dav().files["/notes-md/Work/Note.md"].0.clone();
    assert!(String::from_utf8(markdown)
        .unwrap()
        .contains("while encrypted"));
    assert_eq!(desktop.get(&id).sync_status, SyncStatus::Synced);
}

#[tokio::test]
async fn leaving_stops_when_the_marker_is_back_or_the_server_fails() {
    let (server, desktop, _phone, id) = joined_desktop().await;
    desktop.edit(&id, "open").await;
    let before = local_state(&desktop);
    server.take_writes();
    let result = desktop.leave().await;
    assert!(matches!(result, Err(AppError::E2eeStillOn)));
    server.dav().files.remove(MARKER);
    server.fail(&format!("GET /notes/Work/{id}.json"), 503);
    assert!(desktop.leave().await.is_err());
    assert_eq!(local_state(&desktop), before);
    assert_eq!(server.take_writes(), [""; 0]);
    let blocked = desktop.sync().await.gate_error;
    assert!(matches!(blocked, Some(AppError::E2eeMarkerGone)));
}

/// Der Lauf hat das Gate schon hinter sich, wenn das Handy ausschaltet und aufräumt.
#[tokio::test]
async fn turning_encryption_off_during_a_sync_brings_no_images_back() {
    let (server, a, _b, _key) = two_encrypted_devices().await;
    assets::save_asset(a.app.handle(), IMAGE, b"pixels").unwrap();
    let id = a.write("Image", None).await;
    a.edit(&id, &format!("![x](.assets/{IMAGE})")).await;
    a.sync().await;
    let image_path = format!("/notes-e2ee-assets/{IMAGE}");
    assert!(server.dav().files.contains_key(&image_path));

    a.edit(&id, &format!("open ![x](.assets/{IMAGE})")).await;
    server.take_writes();
    server.dav().during_get = Some(Box::new(|dav| {
        dav.files.retain(|p, _| !p.starts_with("/notes-e2ee"));
        dav.dirs.retain(|d| !d.starts_with("/notes-e2ee"));
    }));
    let blocked = a.sync().await.gate_error;

    let encrypted = |p: &&String| p.starts_with("/notes-e2ee");
    let dav = server.dav();
    let left: Vec<_> = dav.dirs.iter().chain(dav.files.keys()).collect();
    let left: Vec<_> = left.into_iter().filter(encrypted).collect();
    assert_eq!(left, [""; 0]);
    drop(dav);
    assert_eq!(server.take_writes(), [""; 0]);
    assert!(matches!(blocked, Some(AppError::E2eeMarkerGone)));
    assert_eq!(a.e2ee_status().blocked.as_deref(), Some("e2ee_marker_gone"));
    assert_eq!(a.get(&id).sync_status, SyncStatus::Pending);
    assert!(a.get(&id).trashed_at.is_none());
}

/// Die `.tmp` bleibt nach einem Absturz vor dem Umbenennen, unter Windows auch bei gesperrter Datei.
#[tokio::test]
async fn leaving_removes_every_copy_of_the_key() {
    for case in ["both", "only tmp", "other target"] {
        let (server, desktop, phone, _id) = joined_desktop().await;
        let file = desktop.dir.join("e2ee_key.json");
        let tmp = file.with_extension("tmp");
        std::fs::copy(&file, &tmp).unwrap();
        match case {
            "only tmp" => std::fs::remove_file(&file).unwrap(),
            "other target" => {
                let json = std::fs::read_to_string(&file).unwrap();
                std::fs::write(&file, json.replace("/notes-e2ee/", "/other-e2ee/")).unwrap();
            }
            _ => {}
        }
        phone_decrypts(&server, &phone);
        desktop.leave().await.unwrap();
        assert!(!tmp.exists(), "{case}");
        // Der Schlüssel eines anderen Ziels bleibt.
        assert_eq!(file.exists(), case == "other target", "{case}");
    }
}

#[tokio::test]
async fn losing_key_file_and_marker_is_not_plaintext() {
    let (server, desktop, _phone, id) = joined_desktop().await;
    std::fs::remove_file(desktop.dir.join("e2ee_key.json")).unwrap();
    server.dav().files.remove(MARKER);
    desktop.edit(&id, "secret").await;
    server.take_writes();
    let blocked = desktop.sync().await.gate_error;
    assert!(matches!(blocked, Some(AppError::E2eeMarkerGone)));
    assert_eq!(server.take_writes(), [""; 0]);
}

// ── Einschalten: Auftrag und Sperre ──────────────────────────────────────────

/// Der Auftrag, wie er mitten im Kopieren auf der Platte liegt.
fn start_job(device: &Device) -> Migration {
    let (marker, key) = vector_marker();
    let job = Migration {
        target: device.client.e2ee_marker_url(),
        username: "u".to_string(),
        phase: Phase::Copy,
        marker: String::from_utf8(marker).unwrap(),
        key: key.try_into().unwrap(),
        sources: Vec::new(),
        copied: HashMap::from([("id".to_string(), "hash".to_string())]),
        deletions: None,
    };
    e2ee_migration::save(device.app.handle(), &job).unwrap();
    job
}

fn job_file(device: &Device) -> PathBuf {
    device.dir.join("e2ee_migration.json")
}

/// Verbundener Desktop mit gespeichertem Ziel und offenem Auftrag. Es gäbe etwas hochzuladen, zu
/// löschen und zu verschieben, und noch hält kein Marker den Sync auf.
async fn migrating_desktop() -> (Server, Device, String) {
    let (server, desktop, _b, id) = shared_note(Some("Work")).await;
    let gone = desktop.write("Gone", None).await;
    let moved = desktop.write("Moved", None).await;
    desktop.sync().await;
    desktop.save_target(&server);
    start_job(&desktop);
    desktop.edit(&id, "typed meanwhile").await;
    desktop.move_to(&moved, Some("Work")).await;
    desktop.create_folder("New", false).await;
    crate::delete_note_permanent(gone, desktop.handle())
        .await
        .unwrap();
    server.dav().requests.clear();
    (server, desktop, id)
}

/// Sammelt Befehle, die nicht mit `E2eeMigrating` ablehnen oder doch etwas an den Server schicken.
#[derive(Default)]
struct Refusals(Vec<String>);

impl Refusals {
    fn check<T: std::fmt::Debug>(
        &mut self,
        servers: &[&Server],
        command: &str,
        result: crate::error::Result<T>,
    ) {
        if !matches!(result, Err(AppError::E2eeMigrating)) {
            self.0.push(format!("{command}: {result:?}"));
        }
        for server in servers {
            let sent = std::mem::take(&mut server.dav().requests);
            if !sent.is_empty() {
                self.0.push(format!("{command} sent {sent:?}"));
            }
        }
    }
}

fn credentials(url: String, username: &str, password: &str) -> crate::Credentials {
    crate::Credentials {
        url,
        username: username.to_string(),
        password: password.to_string(),
    }
}

async fn connect(
    device: &Device,
    to: crate::Credentials,
    folder: &str,
) -> crate::error::Result<bool> {
    let state = device.app.state();
    let client = device.app.state();
    let folder = Some(folder.to_string());
    crate::connect(
        to.url,
        to.username,
        to.password,
        folder,
        device.handle(),
        state,
        client,
    )
    .await
}

#[tokio::test]
async fn no_command_gets_past_an_open_job() {
    let (server, a, id) = migrating_desktop().await;
    let (elsewhere, _c, _d, _) = shared_note(None).await;
    elsewhere.dav().requests.clear();
    let before = local_state(&a);
    let job = std::fs::read(job_file(&a)).unwrap();
    let servers = [&server, &elsewhere];
    let mut open = Refusals::default();

    let result = crate::sync(a.handle(), a.app.state(), a.app.state(), a.app.state()).await;
    open.check(&servers, "sync", result);
    let result = crate::get_server_version(id.clone(), a.handle(), a.app.state()).await;
    open.check(&servers, "get_server_version", result);
    let result = a.resolve(&id, "use_server").await;
    open.check(&servers, "resolve_conflict", result);
    let secret = PASSPHRASE.to_string();
    let result = crate::join_encryption(secret, a.handle(), a.app.state(), a.app.state()).await;
    open.check(&servers, "join_encryption", result);
    let result = crate::leave_encryption(a.handle(), a.app.state(), a.app.state()).await;
    open.check(&servers, "leave_encryption", result);

    let result = crate::migrate_to_new_target(a.handle()).await;
    open.check(&servers, "migrate_to_new_target", result);
    let result = crate::backfill_markdown(a.handle()).await;
    open.check(&servers, "backfill_markdown", result);
    for (to, secret) in [
        (&elsewhere, None),
        (&elsewhere, Some(PASSPHRASE)),
        (&server, None),
    ] {
        let result = a.replace_with(to, secret).await;
        open.check(&servers, "replace_with_new_target", result);
    }

    let result = crate::clear_credentials(a.handle()).await;
    open.check(&servers, "clear_credentials", result);
    let same = || server.http.uri();
    for (url, user, folder) in [
        (elsewhere.http.uri(), "u", "notes"),
        (same(), "other", "notes"),
        (same(), "u", "other"),
    ] {
        let to = credentials(url, user, "p");
        let what = format!("{user} {folder}");
        if folder == "notes" {
            let result = crate::save_credentials(to.clone(), a.handle()).await;
            open.check(&servers, &format!("save_credentials {what}"), result);
        }
        let result = connect(&a, to, folder).await;
        open.check(&servers, &format!("connect {what}"), result);
    }
    assert_eq!(open.0, [""; 0]);

    assert_eq!(local_state(&a), before);
    assert_eq!(std::fs::read(job_file(&a)).unwrap(), job);
    let settings = a.app.handle().store("settings.json").unwrap();
    assert_eq!(settings.get("server_url").unwrap(), same().as_str());
    assert_eq!(settings.get("username").unwrap(), "u");
}

#[tokio::test]
async fn the_sync_folder_stays_while_a_job_is_open() {
    let (server, a, _id) = migrating_desktop().await;
    let folder = |name: &str| crate::Settings {
        sync_folder: name.to_string(),
        theme: "dark".to_string(),
        ..Default::default()
    };
    let result = crate::save_settings(folder("other"), a.handle()).await;
    let mut open = Refusals::default();
    open.check(&[&server], "save_settings", result);
    assert_eq!(open.0, [""; 0]);
    let settings = a.app.handle().store("settings.json").unwrap();
    assert_eq!(settings.get("sync_folder").unwrap(), "notes");
    // Auch der Rest nicht: Das Formular gilt ganz oder gar nicht.
    assert_eq!(settings.get("theme"), None);
    // Alle anderen Einstellungen bleiben änderbar. `save_settings` selbst griffe hier in den Autostart
    // des Rechners ein.
    let url = server.http.uri();
    crate::keep_target_while_migrating(a.app.handle(), &url, "u", "notes").unwrap();
}

#[tokio::test]
async fn the_background_sync_waits_for_an_open_job_and_catches_up_afterwards() {
    let (server, a, id) = migrating_desktop().await;
    a.set_setting("offline_mode", false);
    for _ in 0..2 {
        crate::scheduler::run_once(a.app.handle()).await;
    }
    assert_eq!(server.dav().requests, [""; 0]);
    assert_eq!(a.get(&id).sync_status, SyncStatus::Pending);
    // „Meine behalten" entscheidet nur lokal.
    a.resolve(&id, "keep_mine").await.unwrap();
    assert_eq!(server.dav().requests, [""; 0]);
    assert_eq!(a.e2ee_status().blocked.as_deref(), Some("e2ee_migrating"));
    let (url, user, password) = (server.http.uri(), "u".to_string(), "p".to_string());
    let status = crate::e2ee_check(url, user, password, None, a.handle()).await;
    assert_eq!(status.unwrap().blocked.as_deref(), Some("e2ee_migrating"));
    assert_eq!(server.dav().requests, [""; 0]);

    std::fs::remove_file(job_file(&a)).unwrap();
    crate::scheduler::run_once(a.app.handle()).await;
    assert_eq!(a.e2ee_status().blocked, None);
    let path = format!("/notes/Work/{id}.json");
    assert_eq!(server.note_at(&path).content, "typed meanwhile");
    // Auch Gelöschtes und Verschobenes holt er nach.
    let titles: Vec<String> = server
        .notes()
        .iter()
        .map(|p| server.note_at(p).title)
        .collect();
    assert_eq!(titles.len(), 2, "{titles:?}");
    assert!(server.notes().iter().all(|p| p.starts_with("/notes/Work/")));

    let log = activity_log::read_tail(a.app.handle(), 50);
    let gate = log
        .iter()
        .filter(|e| matches!(e.op, Op::SyncBlocked | Op::SyncUnblocked));
    let gate: Vec<_> = gate.map(|e| (e.op, e.why.as_deref().unwrap())).collect();
    let why = "e2ee_migrating";
    assert_eq!(gate, [(Op::SyncBlocked, why), (Op::SyncUnblocked, why)]);
}

/// Der Auftrag kann beginnen, während „nicht mitnehmen" noch auf den laufenden Sync wartet.
#[tokio::test]
async fn a_job_started_while_replacing_waits_keeps_the_local_notes() {
    let (_server, a, _b, _id) = shared_note(None).await;
    let (elsewhere, _c, _d, _) = shared_note(None).await;
    elsewhere.dav().requests.clear();
    let before = local_state(&a);
    let lock = a.app.state::<SyncLockState>();
    let running_sync = lock.0.lock().await;

    let start = async {
        // Der Marker ist das Letzte, was er vor dem Warten liest.
        let marker = format!("GET {MARKER}");
        while !elsewhere.dav().requests.contains(&marker) {
            tokio::time::sleep(std::time::Duration::from_millis(2)).await;
        }
        start_job(&a);
        drop(running_sync);
    };
    let (result, ()) = tokio::join!(a.replace_with(&elsewhere, None), start);
    assert!(matches!(result, Err(AppError::E2eeMigrating)), "{result:?}");
    assert_eq!(local_state(&a), before);
    assert_eq!(elsewhere.take_writes(), [""; 0]);
}

#[tokio::test]
async fn an_unreadable_job_locks_like_an_open_one() {
    let (server, a, _id) = migrating_desktop().await;
    let good = std::fs::read_to_string(job_file(&a)).unwrap();
    let same = |password: &str| credentials(server.http.uri(), "u", password);
    let broken = [
        Some(String::new()),
        Some("null".to_string()),
        Some("{}".to_string()),
        Some(good[..good.len() / 2].to_string()),
        // Eine Phase, die erst eine spätere Version kennt.
        Some(good.replace("COPY", "LATER")),
        // Kein ganzer Schlüssel.
        Some(good.replace("\"key\":[", "\"key\":[1,")),
        // Da, aber nicht zu lesen.
        None,
    ];
    let mut open = Refusals::default();
    for content in broken {
        std::fs::remove_file(job_file(&a)).unwrap();
        match &content {
            Some(content) => std::fs::write(job_file(&a), content).unwrap(),
            None => std::fs::create_dir(job_file(&a)).unwrap(),
        }
        let name = content.unwrap_or_else(|| "directory".to_string());
        assert!(e2ee_migration::load(a.app.handle()).is_err(), "{name}");
        let result = crate::sync(a.handle(), a.app.state(), a.app.state(), a.app.state()).await;
        open.check(&[&server], &format!("sync {name}"), result);
        let result = a.replace_with(&server, None).await;
        open.check(&[&server], &format!("replace {name}"), result);
        let other = credentials(server.http.uri(), "other", "p");
        let result = crate::save_credentials(other, a.handle()).await;
        open.check(&[&server], &format!("save_credentials {name}"), result);
        // Das gespeicherte Ziel noch einmal, mit neuem Passwort.
        crate::save_credentials(same("new"), a.handle())
            .await
            .unwrap();
        assert!(connect(&a, same("new"), "notes").await.unwrap(), "{name}");
        server.dav().requests.clear();
    }
    assert_eq!(open.0, [""; 0]);
}

#[tokio::test]
async fn the_password_can_change_while_a_job_is_open() {
    let (server, a, _id) = migrating_desktop().await;
    crate::disconnect(a.app.state()).await.unwrap();
    // Derselbe Server, anders geschrieben.
    let to = || credentials(format!("{}/", server.http.uri()), "u", "new");
    crate::save_credentials(to(), a.handle()).await.unwrap();
    let settings = a.app.handle().store("settings.json").unwrap();
    assert_eq!(settings.get("password").unwrap(), "new");
    assert!(connect(&a, to(), "notes").await.unwrap());
    assert!(crate::is_connected(a.app.state()).await.unwrap());
    assert_eq!(server.take_writes(), [""; 0]);

    // `settings.json` verloren: Nur das Ziel des Auftrags lässt sich wieder eintragen.
    for key in ["server_url", "username", "password"] {
        settings.delete(key);
    }
    let other = credentials(server.http.uri(), "other", "new");
    let result = crate::save_credentials(other, a.handle()).await;
    assert!(matches!(result, Err(AppError::E2eeMigrating)));
    crate::save_credentials(to(), a.handle()).await.unwrap();
    assert!(connect(&a, to(), "notes").await.unwrap());
}

#[tokio::test]
async fn a_full_disk_keeps_the_old_job() {
    let server = Server::start().await;
    let a = Device::offline(&server);
    let mut job = start_job(&a);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(job_file(&a)).unwrap().permissions();
        assert_eq!(mode.mode() & 0o777, 0o600);
    }
    // Steht der neuen Datei im Weg.
    let tmp = job_file(&a).with_extension("tmp");
    std::fs::create_dir(&tmp).unwrap();
    job.phase = Phase::Verify;
    let result = e2ee_migration::save(a.app.handle(), &job);
    assert!(matches!(result, Err(AppError::StorageError(_))));
    let stored = || e2ee_migration::load(a.app.handle()).unwrap().unwrap();
    assert!(stored().phase == Phase::Copy);

    std::fs::remove_dir(&tmp).unwrap();
    e2ee_migration::save(a.app.handle(), &job).unwrap();
    assert!(stored() == job);
}

// ── Anzeige und Protokoll ────────────────────────────────────────────────────

#[tokio::test]
async fn every_reason_to_pause_is_shown_and_logged_once() {
    let (server, desktop, _phone, _id) = joined_desktop().await;
    activity_log::clear_local(desktop.app.handle());
    let newer = br#"{"format":"simple-notes-e2ee","version":2}"#;
    for _ in 0..2 {
        server.dav().put(MARKER, newer.to_vec());
        let blocked = desktop.sync().await.gate_error;
        assert!(matches!(blocked, Some(AppError::E2eeNewerVersion)));
        assert!(matches!(
            desktop.join(PASSPHRASE).await,
            Err(AppError::E2eeNewerVersion)
        ));
    }
    assert_eq!(
        desktop.e2ee_status().blocked.as_deref(),
        Some("e2ee_newer_version")
    );
    server.dav().files.remove(MARKER);
    desktop.sync().await;
    server.dav().put(MARKER, vector_marker().0);
    desktop.sync().await;
    desktop.sync().await;
    assert_eq!(desktop.e2ee_status().blocked, None);

    let log = activity_log::read_tail(desktop.app.handle(), 50);
    let gate: Vec<_> = log
        .iter()
        .filter(|e| matches!(e.op, Op::SyncBlocked | Op::SyncUnblocked))
        .map(|e| (e.op, e.why.as_deref().unwrap()))
        .collect();
    assert_eq!(
        gate,
        [
            (Op::SyncBlocked, "e2ee_newer_version"),
            (Op::SyncBlocked, "e2ee_marker_gone"),
            (Op::SyncUnblocked, "e2ee_marker_gone"),
        ]
    );
}

#[tokio::test]
async fn notes_that_do_not_decrypt_are_counted_and_logged_once() {
    let (server, desktop, _phone, id) = joined_desktop().await;
    let path = format!("/notes-e2ee/{id}.json");
    let good = server.dav().files[&path].clone();
    server.dav().put(&path, b"SNC1".to_vec());
    for _ in 0..2 {
        desktop.sync().await;
    }
    assert_eq!(desktop.e2ee_status().undecryptable, 1);
    let log = activity_log::read_tail(desktop.app.handle(), 50);
    let failed: Vec<_> = log.iter().filter(|e| e.op == Op::DecryptFail).collect();
    assert_eq!(failed.len(), 1);
    assert_eq!(failed[0].title.as_deref(), Some("Note"));

    server.dav().files.insert(path, good);
    desktop.sync().await;
    assert_eq!(desktop.e2ee_status().undecryptable, 0);
}

#[tokio::test]
async fn turning_on_markdown_uploads_nothing_into_an_encrypted_folder() {
    let (plain_server, plain, _b, id) = shared_note(None).await;
    let (server, encrypted, _phone, encrypted_id) = joined_desktop().await;
    let cases = [
        (&plain, &id, &plain_server, SyncStatus::Pending),
        (&encrypted, &encrypted_id, &server, SyncStatus::Synced),
    ];
    for (device, id, server, expected) in cases {
        device.set_setting("server_url", server.http.uri());
        crate::backfill_markdown(device.handle()).await.unwrap();
        assert_eq!(device.get(id).sync_status, expected);
    }
}

#[tokio::test]
async fn uploading_everything_again_decides_no_conflict() {
    let (server, a, b, id) = shared_note(None).await;
    let vanished = a.write("Vanished", None).await;
    let synced = a.write("Synced", None).await;
    a.sync().await;
    // Die hiesige Fassung ist die jüngere: nur so überschriebe sie die andere.
    b.edit(&id, "from b").await;
    a.edit(&id, "from a").await;
    b.sync().await;
    server
        .dav()
        .files
        .remove(&format!("/notes/{vanished}.json"));
    a.sync().await;
    assert_eq!(a.get(&vanished).sync_status, SyncStatus::DeletedOnServer);

    crate::backfill_markdown(a.handle()).await.unwrap();
    assert_eq!(a.get(&synced).sync_status, SyncStatus::Pending);
    assert_eq!(a.get(&id).sync_status, SyncStatus::Conflict);
    assert_eq!(a.get(&vanished).sync_status, SyncStatus::DeletedOnServer);

    // Derselbe Server unter neuer Adresse: ohne gemerkte ETags schützt nur noch der Status.
    crate::migrate_to_new_target(a.handle()).await.unwrap();
    assert_eq!(a.get(&vanished).sync_status, SyncStatus::Pending);
    a.sync().await;
    assert_eq!(a.get(&id).sync_status, SyncStatus::Conflict);
    let path = format!("/notes/{id}.json");
    assert_eq!(server.note_at(&path).content, "from b");
}

#[tokio::test]
async fn notes_taken_along_to_an_empty_target_keep_their_folders() {
    let (server, a, _b, id) = shared_note(Some("Work")).await;
    a.create_folder("Private", true).await;
    let private = a.write("Private", Some("Private")).await;

    // Neuer Server: dort gibt es noch keinen der Ordner.
    server.dav().files.clear();
    server.dav().dirs.retain(|d| !d.contains("Work"));
    crate::migrate_to_new_target(a.handle()).await.unwrap();
    a.sync().await;

    assert_eq!(a.get(&id).sync_status, SyncStatus::Synced);
    assert!(!local_store::is_local_only(a.app.handle(), Some("Work")));
    assert!(server
        .dav()
        .files
        .contains_key(&format!("/notes/Work/{id}.json")));
    // Was nur auf diesem Gerät bleiben soll, bleibt es auch beim Umzug.
    assert!(local_store::is_local_only(a.app.handle(), Some("Private")));
    assert!(!server.dav().files.keys().any(|k| k.contains(&private)));
}

// ── Ordner, die nur auf diesem Gerät bleiben ─────────────────────────────────

#[tokio::test]
async fn folders_made_before_the_first_connection_reach_the_server() {
    let server = Server::start().await;
    let a = Device::offline(&server);
    a.start();
    a.create_folder("Work", false).await;
    a.create_folder("Private", true).await;
    let work = a.write("Plan", Some("Work")).await;
    let private = a.write("Secret", Some("Private")).await;
    a.start();
    a.connect().await;

    assert_eq!(server.notes(), [format!("/notes/Work/{work}.json")]);
    assert_eq!(a.get(&work).sync_status, SyncStatus::Synced);
    assert_eq!(a.get(&private).sync_status, SyncStatus::LocalOnly);
    assert!(!server.dav().requests.iter().any(|r| r.contains("Private")));
}

#[tokio::test]
async fn restarting_in_offline_mode_keeps_synced_folders_synced() {
    let (server, a, _b, id) = shared_note(Some("Work")).await;
    a.set_setting("server_url", server.http.uri());
    a.set_setting("offline_mode", true);
    a.start();
    a.edit(&id, "written offline").await;
    a.sync().await;

    assert_eq!(a.get(&id).sync_status, SyncStatus::Synced);
    let path = format!("/notes/Work/{id}.json");
    assert_eq!(server.note_at(&path).content, "written offline");
}

/// In v0.8.0 stand in `local.json` nur, was auf dem Gerät bleiben sollte, noch ohne Kennzeichen.
#[tokio::test]
async fn local_folders_from_before_the_offline_mode_stay_local() {
    let server = Server::start().await;
    let a = Device::offline(&server);
    a.set_setting("server_url", server.http.uri());
    a.create_folder("Private", false).await;
    a.write("Secret", Some("Private")).await;
    a.start();
    a.connect().await;

    assert_eq!(server.notes(), Vec::<String>::new());
    let settings = a.app.handle().store("settings.json").unwrap();
    assert_eq!(settings.get("offline_mode"), Some(false.into()));
    // Einmalig: neue Ordner sind davon nicht betroffen.
    a.create_folder("Work", false).await;
    a.start();
    assert!(!local_store::is_local_only(a.app.handle(), Some("Work")));
}

#[tokio::test]
async fn a_late_connection_does_not_replace_a_new_target() {
    let server = Server::start().await;
    let a = Device::offline(&server);
    let saved = || crate::is_saved_target(a.app.handle(), &a.client).unwrap();
    assert!(!saved());
    a.set_setting("server_url", format!("{}/", server.http.uri()));
    a.set_setting("sync_folder", "");
    assert!(saved());
    a.set_setting("sync_folder", "other");
    assert!(!saved());
    a.set_setting("sync_folder", "notes");
    a.set_setting("server_url", "http://localhost:1");
    assert!(!saved());
}

#[tokio::test]
async fn syncing_a_folder_again_takes_newer_notes_without_a_conflict() {
    let (server, a, b, unchanged) = shared_note(Some("Work")).await;
    let edited = a.write("Edited", Some("Work")).await;
    let gone = a.write("Gone", Some("Work")).await;
    a.sync().await;
    b.sync().await;
    a.set_folder_local_only("Work", true).await;
    a.edit(&edited, "from a").await;
    b.edit(&unchanged, "from b").await;
    b.edit(&edited, "from b").await;
    b.sync().await;
    let gone_path = format!("/notes/Work/{gone}.json");
    server.dav().files.remove(&gone_path);

    a.set_folder_local_only("Work", false).await;
    a.sync().await;
    assert_eq!(a.get(&unchanged).content, "from b");
    assert_eq!(a.get(&unchanged).sync_status, SyncStatus::Synced);
    // Auf beiden Seiten geändert: entscheidet der Nutzer.
    assert_eq!(a.get(&edited).content, "from a");
    assert_eq!(a.get(&edited).sync_status, SyncStatus::Conflict);
    assert_eq!(server.note_at(&gone_path).content, "Gone text");
}

// ── Gemeinsamer Text ─────────────────────────────────────────────────────────

#[tokio::test]
async fn the_shared_text_is_remembered_with_every_sync() {
    let (_server, a, b, id) = shared_note(None).await;
    let known = |d: &Device| load_bases(d.app.handle()).texts.get(&id).cloned();
    let first = a.get(&id).text_hash();
    assert_eq!(known(&a), Some(first.clone()), "after an upload");
    assert_eq!(known(&b), Some(first.clone()), "after a download");

    // Eine offene Änderung ändert den gemeinsamen Stand nicht.
    a.edit(&id, "from a").await;
    assert_eq!(known(&a), Some(first.clone()));
    b.edit(&id, "from b").await;
    b.sync().await;
    a.sync().await;
    assert_eq!(a.get(&id).sync_status, SyncStatus::Conflict);
    assert_eq!(known(&a), Some(first), "a conflict is not a shared state");
    a.resolve(&id, "use_server").await.unwrap();
    assert_eq!(known(&a), Some(b.get(&id).text_hash()));

    // Nach dem Update auf diese Version fehlt er noch, ein Sync ohne Änderung holt ihn nach.
    let mut bases = load_bases(a.app.handle());
    bases.texts.clear();
    save_bases(a.app.handle(), &bases);
    a.sync().await;
    assert_eq!(known(&a), Some(b.get(&id).text_hash()));
}

// ── Papierkorb ───────────────────────────────────────────────────────────────

#[tokio::test]
async fn trash_restore_and_purge_reach_the_other_device() {
    let (server, a, b, id) = shared_note(None).await;
    b.write("Other", None).await;
    b.sync().await;

    tick();
    crate::delete_note(id.clone(), a.handle()).await.unwrap();
    a.sync().await;
    b.sync().await;
    assert!(b.get(&id).trashed_at.is_some());

    tick();
    crate::restore_note(id.clone(), b.handle()).await.unwrap();
    b.sync().await;
    a.sync().await;
    assert!(a.get(&id).trashed_at.is_none());

    tick();
    crate::delete_note_permanent(id.clone(), a.handle())
        .await
        .unwrap();
    a.sync().await;
    b.sync().await;
    assert!(b.find(&id).is_none());
    assert!(!server.notes().iter().any(|p| p.contains(&id)));
}

// ── Ordner ───────────────────────────────────────────────────────────────────

#[tokio::test]
async fn a_moved_note_exists_exactly_once_on_every_side() {
    let (server, a, b, id) = shared_note(None).await;
    a.create_folder("Büro & Co", false).await;
    a.move_to(&id, Some("Büro & Co")).await;
    a.sync().await;
    a.sync().await;

    let path = format!("/notes/B%C3%BCro%20%26%20Co/{id}.json");
    assert_eq!(server.notes(), [path]);
    b.sync().await;
    assert_eq!(b.get(&id).folder_name.as_deref(), Some("Büro & Co"));
    assert!(b.get(&id).trashed_at.is_none());
}

/// Die alte Datei verschwindet im selben Lauf, nicht erst beim nächsten.
#[tokio::test]
async fn a_move_leaves_no_second_file_behind() {
    let (server, a, _b, id) = shared_note(None).await;
    a.create_folder("Work", false).await;
    a.move_to(&id, Some("Work")).await;
    a.sync().await;
    assert_eq!(server.notes(), [format!("/notes/Work/{id}.json")]);
    server.take_writes();
    a.sync().await;
    assert_eq!(server.take_writes(), Vec::<String>::new());
}

/// B verschiebt und ändert, A ändert dieselbe Notiz am alten Platz. Wer zuletzt geschrieben hat und
/// wer zuerst synct, darf nichts daran ändern, dass beide Texte erhalten bleiben.
#[tokio::test]
async fn a_moved_note_changed_on_both_devices_is_a_conflict_and_loses_nothing() {
    for (a_edits_last, a_syncs_first) in
        [(false, false), (true, false), (false, true), (true, true)]
    {
        let case = format!("a_edits_last={a_edits_last} a_syncs_first={a_syncs_first}");
        let (server, a, b, id) = shared_note(None).await;
        if !a_edits_last {
            a.edit(&id, "from a").await;
        }
        b.create_folder("Work", false).await;
        b.edit(&id, "from b").await;
        b.move_to(&id, Some("Work")).await;
        if a_edits_last {
            a.edit(&id, "from a").await;
        }
        let (first, second) = if a_syncs_first { (&a, &b) } else { (&b, &a) };
        for _ in 0..2 {
            first.sync().await;
            second.sync().await;
        }

        let loser = second.get(&id);
        assert_eq!(loser.sync_status, SyncStatus::Conflict, "{case}");
        let (mine, theirs) = if a_syncs_first {
            ("from b", "from a")
        } else {
            ("from a", "from b")
        };
        assert_eq!(loser.content, mine, "{case}");
        assert_eq!(first.get(&id).content, theirs, "{case}");

        second.resolve(&id, "keep_mine").await.unwrap();
        second.sync().await;
        first.sync().await;
        assert_eq!(server.notes().len(), 1, "{case}");
        for device in [&a, &b] {
            assert_eq!(device.get(&id).content, mine, "{case}");
            assert_eq!(device.get(&id).sync_status, SyncStatus::Synced, "{case}");
            assert_eq!(device.get(&id).folder_name, loser.folder_name, "{case}");
        }
    }
}

/// Dasselbe, wenn die fremde Änderung am alten Platz ankommt, während das Verschieben läuft.
#[tokio::test]
async fn an_edit_arriving_at_the_old_place_during_the_move_is_not_deleted() {
    for resolution in ["keep_mine", "use_server"] {
        let (server, a, b, id) = shared_note(None).await;
        b.create_folder("Work", false).await;
        b.edit(&id, "from b").await;
        b.move_to(&id, Some("Work")).await;
        let old = format!("/notes/{id}.json");
        let mut foreign = a.get(&id);
        foreign.content = "from a".to_string();
        foreign.updated_at += 1;
        let (path, body) = (old.clone(), serde_json::to_vec(&foreign).unwrap());
        server.dav().during_put = Some(Box::new(move |dav| {
            dav.put(&path, body);
        }));
        b.sync().await;

        assert_eq!(server.note_at(&old).content, "from a", "{resolution}");
        assert_eq!(b.get(&id).sync_status, SyncStatus::Conflict);
        assert_eq!(b.get(&id).content, "from b");
        let theirs = crate::get_server_version(id.clone(), b.handle(), b.app.state());
        assert_eq!(theirs.await.unwrap().content, "from a");

        b.resolve(&id, resolution).await.unwrap();
        b.sync().await;
        a.sync().await;
        let (text, place) = match resolution {
            "keep_mine" => ("from b", format!("/notes/Work/{id}.json")),
            _ => ("from a", old),
        };
        assert_eq!(server.notes(), [place]);
        assert_eq!(b.get(&id).sync_status, SyncStatus::Synced);
        for device in [&a, &b] {
            assert_eq!(device.get(&id).content, text, "{resolution}");
        }
    }
}

/// Liegt die alte Datei noch da (Aufräumen gescheitert, oder ein Gerät räumt später auf), gilt die
/// neue, und niemand sieht einen Konflikt, den es nicht gibt.
#[tokio::test]
async fn a_leftover_of_a_move_is_neither_used_nor_a_conflict() {
    let (server, a, b, id) = shared_note(None).await;
    // Diese Fassung sieht A nie: sie ist für A unbekannt, aber überholt.
    b.edit(&id, "first").await;
    b.sync().await;
    b.create_folder("Work", false).await;
    b.edit(&id, "moved").await;
    b.move_to(&id, Some("Work")).await;
    server.fail(&format!("DELETE /notes/{id}.json"), 500);
    b.sync().await;
    assert_eq!(server.notes().len(), 2);

    a.sync().await;
    assert_eq!(a.get(&id).content, "moved");
    assert_eq!(a.get(&id).folder_name.as_deref(), Some("Work"));
    a.edit(&id, "edited by a").await;
    assert_eq!(a.sync().await.conflicts_detected, 0);
    b.sync().await;
    assert_eq!(b.get(&id).content, "edited by a");
    b.edit(&id, "edited by b").await;
    assert_eq!(b.sync().await.conflicts_detected, 0);

    server.recover();
    b.sync().await;
    a.sync().await;
    assert_eq!(server.notes(), [format!("/notes/Work/{id}.json")]);
    for device in [&a, &b] {
        assert_eq!(device.get(&id).content, "edited by b");
        assert_eq!(device.get(&id).sync_status, SyncStatus::Synced);
    }
}

#[tokio::test]
async fn a_note_moved_and_moved_back_before_the_sync_survives() {
    let (server, a, b, id) = shared_note(None).await;
    a.create_folder("Work", false).await;
    a.move_to(&id, Some("Work")).await;
    a.move_to(&id, None).await;
    a.sync().await;
    a.sync().await;

    assert_eq!(server.notes(), [format!("/notes/{id}.json")]);
    b.sync().await;
    assert!(b.get(&id).trashed_at.is_none());
}

#[tokio::test]
async fn a_renamed_folder_keeps_its_notes() {
    let (server, a, b, id) = shared_note(Some("Work")).await;
    tick();
    crate::rename_folder("Work".into(), "Job".into(), a.handle())
        .await
        .unwrap();
    a.sync().await;
    a.sync().await;

    assert_eq!(server.notes(), [format!("/notes/Job/{id}.json")]);
    b.sync().await;
    assert_eq!(b.get(&id).folder_name.as_deref(), Some("Job"));
    assert!(b.get(&id).trashed_at.is_none());
    assert_eq!(b.folders().await, ["Job"]);
    assert_eq!(a.folders().await, ["Job"]);

    // Zurück auf den alten Namen, der inzwischen einen Grabstein hat.
    tick();
    crate::rename_folder("Job".into(), "Work".into(), a.handle())
        .await
        .unwrap();
    a.sync().await;
    a.sync().await;
    b.sync().await;
    for device in [&a, &b] {
        assert_eq!(device.folders().await, ["Work"]);
        assert_eq!(device.get(&id).folder_name.as_deref(), Some("Work"));
    }
}

#[tokio::test]
async fn a_deleted_folder_disappears_on_the_other_device_and_keeps_its_notes() {
    let (server, a, b, id) = shared_note(Some("Work")).await;
    a.delete_folder("Work", true).await;
    for _ in 0..2 {
        a.sync().await;
        b.sync().await;
    }

    assert_eq!(server.notes(), [format!("/notes/{id}.json")]);
    assert!(b.get(&id).trashed_at.is_none());
    assert_eq!(b.get(&id).folder_name, None);
    assert_eq!(a.folders().await, Vec::<String>::new());
    assert_eq!(b.folders().await, Vec::<String>::new());
    assert!(!server.dav().dirs.contains("/notes/Work/"));
}

#[tokio::test]
async fn a_folder_deleted_with_its_notes_lands_in_the_trash_of_every_device() {
    let (_server, a, b, id) = shared_note(Some("Work")).await;
    a.delete_folder("Work", false).await;
    for _ in 0..2 {
        a.sync().await;
        b.sync().await;
    }

    for device in [&a, &b] {
        let note = device.get(&id);
        assert!(note.trashed_at.is_some());
        assert_eq!(note.content, "Note text");
    }
}

#[tokio::test]
async fn a_trashed_note_keeps_its_server_file_when_its_folder_is_deleted() {
    for keep_notes in [true, false] {
        let (server, a, b, id) = shared_note(Some("Arbeit")).await;
        tick();
        crate::delete_note(id.clone(), a.handle()).await.unwrap();
        a.sync().await;
        b.sync().await;
        a.delete_folder("Arbeit", keep_notes).await;
        for _ in 0..2 {
            a.sync().await;
            b.sync().await;
        }

        let path = format!("/notes/{id}.json");
        assert_eq!(server.notes(), [path.clone()], "keep_notes={keep_notes}");
        assert!(server.note_at(&path).trashed_at.is_some());
        assert!(!server.dav().dirs.contains("/notes/Arbeit/"));
        let in_ledger = server
            .dav()
            .files
            .get("/notes/deletions.json")
            .map(|(body, _)| String::from_utf8_lossy(body).contains(&id));
        assert_ne!(in_ledger, Some(true));
        for device in [&a, &b] {
            let note = device.get(&id);
            assert!(note.trashed_at.is_some());
            assert_eq!(note.folder_name, None);
            assert_eq!(note.sync_status, SyncStatus::Synced);
        }

        tick();
        crate::restore_note(id.clone(), b.handle()).await.unwrap();
        b.sync().await;
        a.sync().await;
        assert!(a.get(&id).trashed_at.is_none());
        assert_eq!(server.notes(), [path]);
    }
}

#[tokio::test]
async fn an_idle_sync_with_folders_writes_nothing() {
    let (server, a, b, _id) = shared_note(Some("Work")).await;
    a.sync().await;
    b.sync().await;
    server.take_writes();
    a.sync().await;
    b.sync().await;
    assert_eq!(server.take_writes(), Vec::<String>::new());
}

#[tokio::test]
async fn a_folder_color_reaches_the_other_device() {
    let (_server, a, b, _id) = shared_note(Some("Work")).await;
    tick();
    local_store::set_folder_color(a.app.handle(), "Work", Some("#AABBCC".into()));
    a.sync().await;
    b.sync().await;
    let folders = local_store::active_folders(b.app.handle());
    assert_eq!(folders[0].color.as_deref(), Some("#AABBCC"));
}

#[tokio::test]
async fn a_note_edited_after_its_folder_was_deleted_elsewhere_stays_visible() {
    let (_server, a, b, id) = shared_note(Some("Work")).await;
    a.delete_folder("Work", false).await;
    a.sync().await;
    b.edit(&id, "new").await;
    for _ in 0..2 {
        b.sync().await;
        a.sync().await;
    }

    let note = b.get(&id);
    assert_eq!(note.content, "new");
    assert!(note.trashed_at.is_none());
    assert_eq!(b.folders().await, ["Work"]);
}

#[tokio::test]
async fn deleting_a_folder_spares_a_note_this_device_does_not_know() {
    let (server, a, b, _id) = shared_note(Some("Work")).await;
    let new = b.write("New from b", Some("Work")).await;
    b.sync().await;
    a.delete_folder("Work", false).await;
    for _ in 0..2 {
        a.sync().await;
        b.sync().await;
    }

    assert!(server.notes().contains(&format!("/notes/Work/{new}.json")));
    for device in [&a, &b] {
        assert!(device.get(&new).trashed_at.is_none());
        assert_eq!(device.folders().await, ["Work"]);
    }
}

#[tokio::test]
async fn deleting_a_folder_does_not_lose_an_edit_this_device_does_not_know() {
    let (server, a, b, id) = shared_note(Some("Work")).await;
    b.edit(&id, "latest edit").await;
    b.sync().await;
    a.delete_folder("Work", false).await;
    for _ in 0..2 {
        a.sync().await;
        b.sync().await;
    }

    assert_eq!(b.get(&id).content, "latest edit");
    let path = format!("/notes/Work/{id}.json");
    assert_eq!(server.note_at(&path).content, "latest edit");
}

/// `..` und `.` im Pfad löst der HTTP-Client auf: das DELETE träfe das ganze Verzeichnis des Nutzers
/// oder alle Notizen.
#[tokio::test]
async fn a_folder_named_like_a_path_segment_never_deletes_a_parent() {
    let (server, a, _b, id) = shared_note(None).await;
    let folders =
        br#"[{"name":"..","updatedAt":1},{"name":".","updatedAt":1},{"name":"Ok","updatedAt":1}]"#;
    server.dav().put("/notes/folders.json", folders.to_vec());
    a.sync().await;
    assert_eq!(a.folders().await, ["Ok"]);

    // Aus der Zeit vor der Prüfung: der Ordner liegt schon lokal, der Grabstein in der Queue.
    for name in ["..", "."] {
        local_store::upsert_folder(a.app.handle(), name, None, false, false);
        a.delete_folder(name, true).await;
    }
    server.take_writes();
    a.sync().await;
    let deletes: Vec<String> = server.take_writes();
    assert!(
        !deletes.iter().any(|r| r.starts_with("DELETE")),
        "{deletes:?}"
    );
    assert_eq!(server.notes(), [format!("/notes/{id}.json")]);
}

#[tokio::test]
async fn a_deletion_is_recorded_once_the_ledger_is_reachable_again() {
    let (server, a, b, id) = shared_note(None).await;
    b.write("Other", None).await;
    b.sync().await;
    a.sync().await;

    crate::delete_note_permanent(id.clone(), a.handle())
        .await
        .unwrap();
    server.fail("GET /notes/deletions.json", 500);
    a.sync().await;
    server.recover();
    a.sync().await;
    b.sync().await;
    assert!(b.find(&id).is_none(), "purged everywhere, not trashed");
}

#[tokio::test]
async fn the_deletion_list_is_always_written_as_version_1() {
    let version = |server: &Server| -> serde_json::Value {
        serde_json::from_slice::<serde_json::Value>(&server.dav().files["/notes/deletions.json"].0)
            .unwrap()["version"]
            .clone()
    };
    // Die erste Datei entsteht nach dem ersten Upload.
    let (server, a, _b, id) = shared_note(None).await;
    assert_eq!(version(&server), 1);

    // Eine Datei mit 0 von einem älteren Desktop wird beim nächsten Schreiben richtig.
    server.dav().put(
        "/notes/deletions.json",
        br#"{"version":0,"deletedNotes":[]}"#.to_vec(),
    );
    crate::delete_note_permanent(id, a.handle()).await.unwrap();
    a.sync().await;
    assert_eq!(version(&server), 1);
}

#[tokio::test]
async fn a_local_only_folder_never_reaches_the_server() {
    let server = Server::start().await;
    let a = Device::connected_to(&server).await;
    a.create_folder("Private", true).await;
    let id = a.write("Secret", Some("Private")).await;
    a.sync().await;
    a.sync().await;

    assert_eq!(a.get(&id).sync_status, SyncStatus::LocalOnly);
    assert_eq!(server.notes(), Vec::<String>::new());
    assert!(!server.dav().requests.iter().any(|r| r.contains("Private")));
}

#[tokio::test]
async fn images_of_a_local_only_folder_are_uploaded_only_once_it_syncs() {
    let (server, a, b) = two_devices().await;
    let image_path = format!("/notes-assets/{IMAGE}");
    assets::save_asset(a.app.handle(), IMAGE, b"private pixels").unwrap();
    a.create_folder("Private", true).await;
    let id = a.write("Secret", Some("private")).await;
    a.edit(&id, &format!("![x](.assets/{IMAGE})")).await;
    a.sync().await;
    a.sync().await;
    assert_eq!(server.take_writes(), Vec::<String>::new());
    assert!(assets::is_cached(a.app.handle(), IMAGE));

    // Dasselbe Bild in einer Notiz, die synchronisiert wird, muss hoch.
    let open = a.write("Open", None).await;
    a.edit(&open, &format!("![x](.assets/{IMAGE})")).await;
    a.sync().await;
    assert!(server.dav().files.contains_key(&image_path));

    // Ebenso, wenn der Ordner wieder mitmacht.
    server.dav().files.remove(&image_path);
    crate::delete_note_permanent(open, a.handle())
        .await
        .unwrap();
    a.sync().await;
    assert!(!server.dav().files.contains_key(&image_path));
    a.set_folder_local_only("Private", false).await;
    a.sync().await;
    b.sync().await;
    assert_eq!(b.get(&id).title, "Secret");
    assert!(assets::is_cached(b.app.handle(), IMAGE));
}

#[tokio::test]
async fn connecting_creates_folders_only_where_this_device_may_sync() {
    let server = Server::start().await;
    let a = Device::connected_to(&server).await;
    let mkcols = |marker: bool| {
        let mut dav = server.dav();
        dav.files.clear();
        dav.dirs.remove("/notes/");
        dav.requests.clear();
        if marker {
            dav.put(MARKER, vector_marker().0);
        }
    };
    let created = || {
        let dav = server.dav();
        let sent = dav.requests.iter().filter(|r| r.starts_with("MKCOL"));
        sent.cloned().collect::<Vec<_>>()
    };

    mkcols(false);
    e2ee::check_connection(&a.client, &a.handle(), false)
        .await
        .unwrap();
    assert_eq!(created(), ["MKCOL /notes/", "MKCOL /notes-assets/"]);

    // Verschlüsselt, dieses Gerät hat keinen Schlüssel.
    mkcols(true);
    e2ee::check_connection(&a.client, &a.handle(), false)
        .await
        .unwrap();
    assert_eq!(created(), [""; 0]);

    // Dieses Gerät schaltet die Verschlüsselung gerade ein.
    mkcols(false);
    start_job(&a);
    e2ee::check_connection(&a.client, &a.handle(), false)
        .await
        .unwrap();
    assert_eq!(created(), [""; 0]);
    std::fs::remove_file(job_file(&a)).unwrap();

    // Schlüssel da, anderswo ausgeschaltet.
    e2ee::save_key(&a.handle(), &a.client.e2ee_marker_url(), &[1; 32]).unwrap();
    mkcols(false);
    e2ee::check_connection(&a.client, &a.handle(), false)
        .await
        .unwrap();
    assert_eq!(created(), [""; 0]);
}

#[tokio::test]
async fn an_unreadable_note_does_not_stop_deletions() {
    let (server, a, b, id, path, _key) = shared_encrypted_note(None).await;
    a.write("Keep", None).await;
    let purged = a.write("Purged", None).await;
    a.sync().await;
    b.sync().await;
    server.dav().put(&path, b"garbage".to_vec());
    crate::delete_note_permanent(purged.clone(), a.handle())
        .await
        .unwrap();
    a.sync().await;
    b.sync().await;
    assert!(b.find(&purged).is_none());
    assert!(b.get(&id).trashed_at.is_none());
}

#[tokio::test]
async fn images_of_notes_this_device_skips_stay_on_the_server() {
    let (server, a, b, _key) = two_encrypted_devices().await;
    b.write("B", None).await;
    b.create_folder("Private", true).await;
    a.create_folder("Private", false).await;
    assets::save_asset(a.app.handle(), IMAGE, b"pixels").unwrap();
    let id = a.write("Image", Some("Private")).await;
    a.edit(&id, &format!("![x](.assets/{IMAGE})")).await;
    a.sync().await;
    b.sync().await;
    b.sync().await;
    let image_path = format!("/notes-e2ee-assets/{IMAGE}");
    assert!(server.dav().files.contains_key(&image_path));
}

#[tokio::test]
async fn editing_a_note_again_right_after_its_upload_is_no_conflict() {
    let (server, a, b, id) = shared_note(None).await;
    for (device, other) in [(&a, &b), (&b, &a)] {
        server.take_writes();
        for text in ["one", "two"] {
            device.edit(&id, text).await;
            assert_eq!(device.sync().await.conflicts_detected, 0);
            // Ein PUT: das `If-Match` passte beim ersten Versuch.
            let path = format!("PUT /notes/{id}.json");
            let puts = server.take_writes().iter().filter(|w| **w == path).count();
            assert_eq!(puts, 1);
        }
        other.sync().await;
    }
    assert_eq!(a.get(&id).content, "two");
}

// ── Liste und Editor ─────────────────────────────────────────────────────────

#[tokio::test]
async fn saving_the_open_note_does_not_undo_a_move_or_a_deletion() {
    let (_server, a, _b, id) = shared_note(None).await;
    a.create_folder("Work", false).await;
    let mut open = a.get(&id);
    a.move_to(&id, Some("Work")).await;
    crate::delete_note(id.clone(), a.handle()).await.unwrap();
    open.content = "typed later".into();
    tick();
    crate::save_note(open, a.handle()).await.unwrap();
    let saved = a.get(&id);
    assert_eq!(saved.content, "typed later");
    assert_eq!(saved.folder_name.as_deref(), Some("Work"));
    assert!(saved.trashed_at.is_some());
}

// ── Endgültig löschen und Umbenennen ─────────────────────────────────────────

#[tokio::test]
async fn a_note_moved_and_then_purged_is_gone_everywhere() {
    for encrypted in [false, true] {
        let (server, a, b, id) = if encrypted {
            let (server, a, b, id, _path, _key) = shared_encrypted_note(None).await;
            (server, a, b, id)
        } else {
            shared_note(None).await
        };
        a.write("Other", None).await;
        a.create_folder("Work", false).await;
        a.sync().await;
        b.sync().await;

        a.move_to(&id, Some("Work")).await;
        tick();
        crate::delete_note(id.clone(), a.handle()).await.unwrap();
        // Klartext: hochgeladen liegt sie am neuen Pfad. Verschlüsselt: vor jedem Sync.
        if !encrypted {
            a.sync().await;
        }
        crate::delete_note_permanent(id.clone(), a.handle())
            .await
            .unwrap();
        for device in [&a, &b, &a, &b] {
            device.sync().await;
        }
        assert!(a.find(&id).is_none() && b.find(&id).is_none());
        assert_eq!(server.notes().len(), 1);
    }
}

#[tokio::test]
async fn a_note_purged_elsewhere_leaves_the_trash_here_too() {
    let (_server, a, b, id) = shared_note(None).await;
    a.write("Other", None).await;
    tick();
    crate::delete_note(id.clone(), a.handle()).await.unwrap();
    a.sync().await;
    b.sync().await;
    assert!(b.get(&id).trashed_at.is_some());
    crate::delete_note_permanent(id.clone(), a.handle())
        .await
        .unwrap();
    a.sync().await;
    b.sync().await;
    assert!(b.find(&id).is_none());
}

#[tokio::test]
async fn a_folder_cannot_be_renamed_onto_an_existing_name() {
    let (server, a, _b, _id) = shared_note(Some("Übung")).await;
    a.create_folder("Private", true).await;
    a.write("Secret", Some("Private")).await;
    for name in ["Private", "PRIVATE", "übung"] {
        let renamed = crate::rename_folder("Übung".into(), name.into(), a.handle()).await;
        assert!(matches!(renamed, Err(AppError::FolderExists(_))), "{name}");
    }
    a.sync().await;
    assert_eq!(a.folders().await.len(), 2);
    assert_eq!(server.notes().len(), 1);
}

#[tokio::test]
async fn renaming_a_local_only_folder_leaves_kept_server_copies() {
    let (server, a, _b, _id) = shared_note(Some("Work")).await;
    crate::set_folder_local_only("Work".into(), true, false, a.handle())
        .await
        .unwrap();
    tick();
    crate::rename_folder("Work".into(), "Mine".into(), a.handle())
        .await
        .unwrap();
    a.sync().await;
    assert_eq!(server.notes().len(), 1);
}

#[tokio::test]
async fn a_folder_made_local_only_trashes_its_notes_elsewhere() {
    let (_server, a, b, id) = shared_note(Some("Work")).await;
    a.write("Other", None).await;
    crate::set_folder_local_only("Work".into(), true, true, a.handle())
        .await
        .unwrap();
    a.sync().await;
    b.sync().await;
    assert!(a.get(&id).trashed_at.is_none());
    assert!(b.get(&id).trashed_at.is_some());
}

#[tokio::test]
async fn images_of_a_folder_taken_off_the_server_are_removed_there_only() {
    let (server, a, b, id) = shared_note(Some("Work")).await;
    a.write("Other", None).await;
    assets::save_asset(a.app.handle(), IMAGE, b"pixels").unwrap();
    a.edit(&id, &format!("![x](.assets/{IMAGE})")).await;
    a.sync().await;
    b.sync().await;
    let on_server = || {
        let path = format!("/notes-assets/{IMAGE}");
        server.dav().files.contains_key(&path)
    };

    // „Keep copies": Die Notiz auf dem Server braucht ihr Bild.
    a.set_folder_local_only("Work", true).await;
    a.sync().await;
    a.sync().await;
    assert!(on_server());

    // „Remove copies"
    crate::set_folder_local_only("Work".into(), true, true, a.handle())
        .await
        .unwrap();
    a.sync().await;
    a.sync().await;
    assert!(!on_server());
    assert!(assets::is_cached(a.app.handle(), IMAGE));

    // Beim anderen Gerät liegt die Notiz im Papierkorb, das Bild bringt sie nicht zurück.
    b.sync().await;
    b.sync().await;
    assert!(b.get(&id).trashed_at.is_some());
    assert!(!on_server());
    assert!(assets::is_cached(b.app.handle(), IMAGE));

    crate::restore_note(id, b.handle()).await.unwrap();
    b.sync().await;
    assert!(on_server());
}

// ── Verschlüsselung einschalten: strenger Zugriff ───────────────────────────

#[tokio::test]
async fn only_one_device_can_claim_the_encrypted_folder() {
    let (server, a, b) = two_devices().await;
    let (marker, key) = vector_marker();
    let marker = String::from_utf8(marker).unwrap();
    let strict = |device: &Device, key: &[u8]| {
        let client = device.client.with_key(key.to_vec());
        client.strict().unwrap()
    };
    let (first, second) = (strict(&a, &key), strict(&b, &[1; 32]));
    assert_eq!(first.marker().await.unwrap(), None);
    assert_eq!(first.list(Dir::Notes).await.unwrap(), None);
    assert_eq!(first.list(Dir::Assets).await.unwrap(), None);

    let claims = tokio::join!(first.create_dir(Dir::Notes), second.create_dir(Dir::Notes));
    assert!(claims.0.is_ok() != claims.1.is_ok());
    assert_eq!(first.list(Dir::Notes).await.unwrap(), Some(Vec::new()));

    // Das verschlüsselte Layout ist flach. Ein Unterordner führt nie in den Klartextordner.
    server.dav().dirs.insert("/notes-e2ee/Work/".to_string());
    assert_eq!(first.list_notes().await.unwrap(), Some(Vec::new()));
    server.dav().dirs.remove("/notes-e2ee/Work/");

    first.create_marker(&marker).await.unwrap();
    let foreign = second.create_marker("{}").await;
    assert!(matches!(foreign, Err(AppError::PreconditionFailed)));
    assert_eq!(first.marker().await.unwrap(), Some(marker));
    assert_eq!(
        server.dav().dirs.len(),
        4,
        "/, notes, notes-assets, notes-e2ee"
    );
}

/// Der Grund für den eigenen Client: Dem gewöhnlichen antwortet am Ende die Anmeldeseite mit 200
/// (303), oder die Datei landet woanders (301, 302).
#[tokio::test]
async fn a_redirected_upload_is_no_success() {
    let (server, a, _b) = two_devices().await;
    server.dav().put("/login", b"<html>Login</html>".to_vec());
    let image = format!("/notes-assets/{IMAGE}");
    let strict = a.client.with_key(vec![1; 32]).strict().unwrap();
    for (code, to) in [(301, "/new1"), (302, "/new2"), (303, "/login")] {
        for request in [
            format!("PUT {image}"),
            format!("PUT {MARKER}"),
            "MKCOL /notes-e2ee/".to_string(),
        ] {
            let target = (code, to.to_string());
            server.dav().moved.insert(request, target);
        }
        let upload = a.client.put_asset(IMAGE, b"pixels", "image/png").await;
        assert!(upload.is_ok(), "{code}");
        assert!(!server.dav().files.contains_key(&image), "{code}");

        assert!(strict.create_dir(Dir::Notes).await.is_err(), "{code}");
        assert!(strict.create_marker("{}").await.is_err(), "{code}");
    }
    assert!(server.dav().files.contains_key("/new1"));
}

// ── Verschlüsselung einschalten: Prüfen, Anspruch, Abbrechen ────────────────

const CLAIM: &str = "MKCOL /notes-e2ee/";
const PUT_MARKER: &str = "PUT /notes-e2ee/e2ee.json";
const REMOVE: [&str; 2] = ["DELETE /notes-e2ee/", "DELETE /notes-e2ee-assets/"];

/// Desktop mit gespeichertem Ziel und einer Notiz auf dem Server, die er kennt.
async fn plain_desktop() -> (Server, Device, String) {
    let server = Server::start().await;
    let a = Device::connected_to(&server).await;
    a.save_target(&server);
    let id = a.write("Note", None).await;
    a.sync().await;
    server.dav().requests.clear();
    (server, a, id)
}

async fn start_with(device: &Device, confirmed: Confirmed) -> Outcome {
    let (passphrase, code) = (PASSPHRASE.to_string(), RECOVERY_CODE.to_string());
    e2ee_migration::start(device.app.handle(), passphrase, code, confirmed).await
}

type Outcome = crate::error::Result<()>;

/// Neuer Auftrag, ohne die langsame Schlüsselableitung von `start`.
fn new_job(device: &Device) -> Migration {
    let (marker, key) = vector_marker();
    Migration {
        target: device.client.e2ee_marker_url(),
        username: "u".to_string(),
        phase: Phase::Prepared,
        marker: String::from_utf8(marker).unwrap(),
        key: key.try_into().unwrap(),
        sources: Vec::new(),
        copied: HashMap::new(),
        deletions: None,
    }
}

/// Gültiger Marker eines anderen Geräts, mit dessen Schlüssel.
fn foreign_marker() -> (String, [u8; 32]) {
    let key = [9; 32];
    let mut marker: serde_json::Value = serde_json::from_slice(&vector_marker().0).unwrap();
    let canary = crypto::seal(&key, crypto::CANARY, crypto::FORMAT.as_bytes()).unwrap();
    marker["canary"] = hex::encode(canary).into();
    (marker.to_string(), key)
}

fn phase(device: &Device) -> Option<Phase> {
    let job = e2ee_migration::load(device.app.handle()).unwrap();
    job.map(|job| job.phase)
}

/// Legt den Auftrag samt einer liegen gebliebenen `.tmp` in dieser Phase ab.
fn job_in(device: &Device, phase: Phase) -> Migration {
    let job = Migration {
        phase,
        ..new_job(device)
    };
    e2ee_migration::save(device.app.handle(), &job).unwrap();
    std::fs::write(job_file(device).with_extension("tmp"), "key").unwrap();
    job
}

/// Von Auftrag und Schlüssel ist nichts mehr auf der Platte.
fn no_job_left(device: &Device) -> bool {
    let files = std::fs::read_dir(&device.dir).unwrap();
    let mut names = files.map(|f| f.unwrap().file_name().into_string().unwrap());
    !names.any(|n| n.starts_with("e2ee_"))
}

async fn resume(device: &Device, replace_leftover: bool) -> Outcome {
    e2ee_migration::resume(device.app.handle(), replace_leftover).await
}

async fn cancel(device: &Device, delete_unproven: bool) -> Outcome {
    e2ee_migration::cancel(device.app.handle(), delete_unproven).await
}

const REPLACE: Confirmed = Confirmed {
    replace_leftover: true,
    skip_missing_images: false,
};

#[tokio::test]
async fn turning_on_syncs_first_and_then_claims_the_folder() {
    let (server, a, id) = plain_desktop().await;
    let gone = a.write("Gone", None).await;
    a.sync().await;
    crate::delete_note_permanent(gone.clone(), a.handle())
        .await
        .unwrap();
    a.edit(&id, "typed before").await;
    server.dav().requests.clear();

    // Der Auftrag liegt schon auf der Platte, wenn die erste Anfrage dafür kommt.
    let file = job_file(&a);
    let claim: Hook = Box::new(move |dav| {
        let job = std::fs::read_to_string(&file).expect("no job before the first request");
        assert!(job.contains("PREPARED"));
        assert!(dav.files.contains_key(LEDGER_PLAIN), "sync came later");
    });
    server.dav().during.insert(CLAIM.to_string(), claim);
    start_with(&a, Confirmed::default()).await.unwrap();

    // Erst der normale Sync mit Warteschlange, danach nur noch Anspruch und Marker.
    let changes = server.take_changes();
    let claimed = changes.iter().position(|r| r == CLAIM).unwrap();
    assert_eq!(changes[claimed..], [CLAIM, PUT_MARKER]);
    assert!(changes[..claimed].contains(&format!("DELETE /notes/{gone}.json")));
    let note = server.note_at(&format!("/notes/{id}.json"));
    assert_eq!(note.content, "typed before");

    let job = e2ee_migration::load(a.app.handle()).unwrap().unwrap();
    assert!(job.phase == Phase::Source);
    let marker = String::from_utf8(server.dav().files[MARKER].0.clone()).unwrap();
    assert_eq!(marker, job.marker);
    let marker = crypto::Marker::parse(&marker).unwrap();
    assert_eq!(marker.unlock_with(PASSPHRASE).unwrap(), job.key);
    assert_eq!(marker.unlock_with(RECOVERY_CODE).unwrap(), job.key);
    // Der Schlüssel steht nur im Auftrag, und der hält den Sync auf.
    assert!(!a.dir.join("e2ee_key.json").exists());
    assert!(matches!(
        a.sync().await.gate_error,
        Some(AppError::E2eeMigrating)
    ));
    // Kein zweiter Auftrag über den ersten.
    let again = start_with(&a, REPLACE).await;
    assert!(matches!(again, Err(AppError::E2eeMigrating)));
    let again = e2ee_migration::begin(a.app.handle(), new_job(&a), true).await;
    assert!(matches!(again, Err(AppError::E2eeMigrating)));
    assert!(e2ee_migration::load(a.app.handle()).unwrap() == Some(job));
    assert_eq!(server.take_changes(), [""; 0]);
}

const LEDGER_PLAIN: &str = "/notes/deletions.json";

/// Scheitert die Vorprüfung, ist nichts geschrieben, weder auf dem Server noch hier.
async fn refused(server: &Server, device: &Device, confirmed: Confirmed) -> AppError {
    let (before, local) = (server.contents(), local_state(device));
    server.dav().requests.clear();
    let error = start_with(device, confirmed).await.unwrap_err();
    assert_eq!(server.take_changes(), [""; 0], "{error}");
    assert_eq!(server.contents(), before);
    assert_eq!(local_state(device), local);
    assert!(phase(device).is_none(), "{error}");
    error
}

#[tokio::test]
async fn an_occupied_target_is_refused_without_writing() {
    let (server, a, _id) = plain_desktop().await;
    // Rest von früher, oder ein Gerät, das eben anfängt: auch leer und auch nur die Bilder.
    for dir in ["/notes-e2ee/", "/notes-e2ee-assets/"] {
        server.dav().dirs.insert(dir.to_string());
        let error = refused(&server, &a, Confirmed::default()).await;
        assert!(matches!(error, AppError::E2eeLeftover), "{dir}: {error}");
        server.dav().dirs.remove(dir);
    }
    server.dav().dirs.insert("/notes-e2ee/".to_string());
    // Ein Marker wird auch nach Rückfrage nicht ersetzt, auch kein kaputter.
    let (foreign, _) = foreign_marker();
    let page = "<html>Login</html>";
    for text in [&foreign, "", &foreign[..foreign.len() / 2], page] {
        server.dav().put(MARKER, text.as_bytes().to_vec());
        for confirmed in [Confirmed::default(), REPLACE] {
            let error = refused(&server, &a, confirmed).await;
            let expected = matches!(error, AppError::E2eeBlocked | AppError::E2eeAlreadyOn);
            assert!(expected, "{text}: {error}");
        }
    }
    server.dav().files.remove(MARKER);

    // Dieses Gerät verschlüsselt den Ordner schon, nur der Marker fehlt: Das ist kein Rest.
    let (_, key) = foreign_marker();
    e2ee::save_key(a.app.handle(), &a.client.e2ee_marker_url(), &key).unwrap();
    let error = refused(&server, &a, REPLACE).await;
    assert!(matches!(error, AppError::E2eeMarkerGone), "{error}");
}

#[tokio::test]
async fn an_open_conflict_is_named_before_turning_on() {
    let (server, a, b, id) = shared_note(None).await;
    a.save_target(&server);
    a.edit(&id, "from a").await;
    b.edit(&id, "from b").await;
    b.sync().await;

    // Erst der Sync beim Einschalten findet ihn. Dann gibt es trotzdem noch keinen Auftrag.
    server.dav().requests.clear();
    let error = start_with(&a, Confirmed::default()).await.unwrap_err();
    assert!(matches!(&error, AppError::E2eeConflicts(names) if names == "\"Note\""));
    assert!(phase(&a).is_none());
    assert!(!server.take_changes().contains(&CLAIM.to_string()));

    let error = refused(&server, &a, Confirmed::default()).await;
    assert!(matches!(&error, AppError::E2eeConflicts(names) if names == "\"Note\""));
}

#[tokio::test]
async fn a_failed_or_blocked_sync_stops_before_the_job() {
    let (server, a, _id) = plain_desktop().await;
    // Das Letzte, was die Vorprüfung liest. Danach beginnt der Sync.
    let last = "PROPFIND /notes-assets/".to_string();
    let hooks: [Hook; 2] = [
        Box::new(|dav| {
            dav.forced.insert("PROPFIND /notes/".to_string(), 503);
        }),
        // Ein anderes Gerät war inzwischen fertig.
        Box::new(|dav| {
            dav.dirs.insert("/notes-e2ee/".to_string());
            dav.put(MARKER, foreign_marker().0.into_bytes());
        }),
    ];
    for hook in hooks {
        server.dav().during.insert(last.clone(), hook);
        server.dav().requests.clear();
        let error = start_with(&a, Confirmed::default()).await.unwrap_err();
        let expected = matches!(error, AppError::WebDav(_) | AppError::E2eeBlocked);
        assert!(expected, "{error}");
        assert!(server.dav().during.is_empty());
        assert!(phase(&a).is_none());
        let changes = server.take_changes();
        assert!(!changes.iter().any(|r| r.contains("e2ee")), "{changes:?}");
        server.recover();
    }
}

#[tokio::test]
async fn unreadable_files_are_named_before_turning_on() {
    let (server, a, id) = plain_desktop().await;
    a.create_folder("Work", false).await;
    let other = a.write("Other", Some("Work")).await;
    a.sync().await;
    let good = server.contents().1;
    let path = format!("/notes/{id}.json");
    let in_work = format!("/notes/Work/{other}.json");
    let half = |path: &str| good[path][..good[path].len() / 2].to_vec();

    let broken = [
        (path.as_str(), half(&path), format!("\"Note ({id}.json)\"")),
        (path.as_str(), Vec::new(), format!("\"Note ({id}.json)\"")),
        // Unter dem Namen liegt eine andere Notiz.
        (
            path.as_str(),
            good[&in_work].clone(),
            format!("\"Note ({id}.json)\""),
        ),
        (
            in_work.as_str(),
            b"{}".to_vec(),
            format!("\"Other (Work/{other}.json)\""),
        ),
        (
            "/notes/folders.json",
            b"[{".to_vec(),
            "\"folders.json\"".to_string(),
        ),
        (LEDGER_PLAIN, half(&path), "\"deletions.json\"".to_string()),
    ];
    for (file, body, name) in broken {
        server.dav().put(file, body);
        let error = refused(&server, &a, Confirmed::default()).await;
        let AppError::E2eeSourceUnreadable(names) = &error else {
            panic!("{file}: {error}");
        };
        assert_eq!(*names, name);
        server.dav().files.remove(file);
        if let Some(body) = good.get(file) {
            server.dav().put(file, body.clone());
        }
    }
    // Alle auf einmal, auch eine, die hier niemand kennt.
    let unknown = "aaaaaaaa-1111-2222-3333-444444444444";
    server.dav().put(&path, Vec::new());
    server
        .dav()
        .put(&format!("/notes/{unknown}.json"), Vec::new());
    let error = refused(&server, &a, Confirmed::default()).await.to_string();
    assert!(error.contains(&id) && error.contains(unknown), "{error}");

    // Fehlt der ganze Ordner, sind nicht einfach keine Notizen da.
    server.dav().dirs.remove("/notes/");
    let error = refused(&server, &a, Confirmed::default()).await;
    assert!(matches!(error, AppError::FolderNotFound(_)), "{error}");
    server.dav().dirs.insert("/notes/".to_string());

    // Ein Fehler des Servers ist etwas anderes und nennt keine Notiz.
    for request in [
        format!("GET {path}"),
        "PROPFIND /notes/Work/".to_string(),
        "GET /notes/folders.json".to_string(),
        "PROPFIND /notes-e2ee/".to_string(),
    ] {
        server.fail(&request, 503);
        let error = refused(&server, &a, Confirmed::default()).await;
        assert!(matches!(error, AppError::WebDav(_)), "{request}: {error}");
        server.recover();
    }
}

#[tokio::test]
async fn a_missing_image_is_named_before_turning_on() {
    let (server, a, id) = plain_desktop().await;
    a.edit(&id, &format!("![x](.assets/{IMAGE})")).await;
    a.sync().await;
    let app = a.app.handle();
    let named = |error: &AppError, name: &str| match error {
        AppError::E2eeImagesMissing(names) => names == name,
        _ => false,
    };
    let error = refused(&server, &a, Confirmed::default()).await;
    assert!(named(&error, "\"Note\""), "{error}");
    // Auch nach Bestätigung bleibt es nur bei diesem Punkt nachsichtig.
    let anyway = Confirmed {
        skip_missing_images: true,
        ..Confirmed::default()
    };
    e2ee_migration::check(&a.client, app, anyway).await.unwrap();
    server.dav().dirs.insert("/notes-e2ee/".to_string());
    let error = refused(&server, &a, anyway).await;
    assert!(matches!(error, AppError::E2eeLeftover), "{error}");
    server.dav().dirs.remove("/notes-e2ee/");

    // Hier oder auf dem Server reicht.
    let check = || e2ee_migration::check(&a.client, app, Confirmed::default());
    server
        .dav()
        .put(&format!("/notes-assets/{IMAGE}"), b"x".to_vec());
    check().await.unwrap();
    server.dav().files.remove(&format!("/notes-assets/{IMAGE}"));
    assets::save_asset(app, IMAGE, b"x").unwrap();
    check().await.unwrap();
    assets::delete_local(app, IMAGE);

    // Nur lokale Ordner gehen nicht mit, ihre Bilder fehlen also niemandem.
    a.create_folder("Private", true).await;
    a.move_to(&id, Some("Private")).await;
    a.sync().await;
    check().await.unwrap();
    // Auf dem Server gelöschte bleiben ebenso hier.
    let mut gone = a.get(&id);
    gone.folder_name = None;
    gone.sync_status = SyncStatus::DeletedOnServer;
    local_store::put_note(app, &gone);
    check().await.unwrap();
    gone.sync_status = SyncStatus::Synced;
    local_store::put_note(app, &gone);
    assert!(named(&check().await.unwrap_err(), "\"Note\""));
    gone.sync_status = SyncStatus::DeletedOnServer;
    local_store::put_note(app, &gone);

    // Eine Kopie im nur lokalen Ordner, die auf dem Server geblieben ist, geht mit.
    let mut kept = gone;
    kept.title = "Kept copy".to_string();
    server.dav().dirs.insert("/notes/Private/".to_string());
    let body = serde_json::to_vec(&kept).unwrap();
    server.dav().put(&format!("/notes/Private/{id}.json"), body);
    let error = refused(&server, &a, Confirmed::default()).await;
    assert!(named(&error, "\"Kept copy\""), "{error}");
}

#[tokio::test]
async fn two_devices_turning_on_at_once_end_with_one_folder() {
    let (server, a, b) = two_devices().await;
    a.save_target(&server);
    b.save_target(&server);
    let (theirs, key) = foreign_marker();
    let mine = new_job(&a);
    let other = Migration {
        marker: theirs.clone(),
        key,
        ..new_job(&b)
    };
    let (first, second) = tokio::join!(
        e2ee_migration::begin(a.app.handle(), mine.clone(), false),
        e2ee_migration::begin(b.app.handle(), other, false),
    );
    assert!(first.is_ok() != second.is_ok(), "{first:?} {second:?}");
    let ((winner, marker), (loser, lost)) = if first.is_ok() {
        ((&a, mine.marker), (&b, second))
    } else {
        ((&b, theirs), (&a, first))
    };
    assert!(matches!(
        lost,
        Err(AppError::E2eeLeftover | AppError::E2eeBlocked)
    ));
    assert!(phase(winner) == Some(Phase::Source));
    let before = server.contents();
    assert_eq!(before.1[MARKER], marker.as_bytes());

    // Auch nach „ersetzen" bleibt der Ordner des ersten Geräts, das zweite kann beitreten.
    if phase(loser).is_some() {
        let result = resume(loser, true).await;
        assert!(matches!(result, Err(AppError::E2eeBlocked)), "{result:?}");
    }
    assert!(no_job_left(loser));
    assert_eq!(server.contents(), before);
}

#[tokio::test]
async fn a_lost_answer_to_the_claim_proves_nothing() {
    for give_up in [false, true] {
        let (server, a, id) = plain_desktop().await;
        server.dav().lost.insert(CLAIM.to_string(), None);
        let result = e2ee_migration::begin(a.app.handle(), new_job(&a), false).await;
        assert!(matches!(result, Err(AppError::E2eeLeftover)), "{result:?}");
        server.recover();
        // Der Ordner kann auch von einem anderen Gerät sein.
        assert!(server.contents().0.contains("/notes-e2ee/"));
        assert!(phase(&a) == Some(Phase::Prepared));
        server.take_changes();
        let result = resume(&a, false).await;
        assert!(matches!(result, Err(AppError::E2eeLeftover)), "{result:?}");
        assert_eq!(server.take_changes(), [""; 0]);

        if give_up {
            cancel(&a, false).await.unwrap();
            assert_eq!(server.take_changes(), [""; 0]);
            assert!(no_job_left(&a));
            a.edit(&id, "after").await;
            assert!(a.sync().await.gate_error.is_none());
        } else {
            resume(&a, true).await.unwrap();
            let [notes, images] = REMOVE;
            let changes = server.take_changes();
            assert_eq!(changes, [images, notes, CLAIM, PUT_MARKER]);
            assert!(phase(&a) == Some(Phase::Source));
        }
    }
}

#[tokio::test]
async fn a_refused_claim_is_no_claim() {
    let (server, a, _id) = plain_desktop().await;
    // 200, 202 und 207 hat der Fake nie, aber mancher Server. Nur 201 zählt.
    for code in [200, 202, 207, 403, 405, 423, 507] {
        server.fail(CLAIM, code);
        let result = match phase(&a) {
            None => e2ee_migration::begin(a.app.handle(), new_job(&a), false).await,
            Some(_) => resume(&a, false).await,
        };
        assert!(matches!(result, Err(AppError::WebDav(_))), "{code}");
        assert!(phase(&a) == Some(Phase::Prepared), "{code}");
    }
    assert!(!server.take_changes().contains(&PUT_MARKER.to_string()));
    server.recover();
    resume(&a, false).await.unwrap();
    assert!(phase(&a) == Some(Phase::Source));
}

#[tokio::test]
async fn a_lost_answer_to_the_marker_is_continued() {
    let (server, a, _id) = plain_desktop().await;
    let job = new_job(&a);
    server.dav().lost.insert(PUT_MARKER.to_string(), None);
    let result = e2ee_migration::begin(a.app.handle(), job.clone(), false).await;
    assert!(matches!(result, Err(AppError::NetworkError(_))));
    assert!(phase(&a) == Some(Phase::Claimed));
    server.recover();
    server.take_changes();
    resume(&a, false).await.unwrap();
    assert_eq!(server.take_changes(), [""; 0]);
    assert!(phase(&a) == Some(Phase::Source));
}

#[tokio::test]
async fn a_cut_off_marker_is_written_again() {
    let (server, a, _id) = plain_desktop().await;
    let marker = new_job(&a).marker;
    let format = marker.find(crypto::FORMAT).unwrap() + crypto::FORMAT.len() + 1;
    for arrived in [0, 1, format, marker.len() / 2, marker.len() - 1] {
        let lost = Some(arrived);
        server.dav().lost.insert(PUT_MARKER.to_string(), lost);
        let result = e2ee_migration::begin(a.app.handle(), new_job(&a), false).await;
        assert!(matches!(result, Err(AppError::NetworkError(_))));
        assert_eq!(server.contents().1[MARKER].len(), arrived);
        assert!(phase(&a) == Some(Phase::Claimed));
        server.recover();
        server.take_changes();

        resume(&a, false).await.unwrap();
        assert_eq!(server.take_changes(), [PUT_MARKER]);
        assert_eq!(server.contents().1[MARKER], marker.as_bytes());
        assert!(phase(&a) == Some(Phase::Source));
        cancel(&a, false).await.unwrap();
    }

    // Später ebenso, der Auftrag bleibt in seiner Phase. Vor dem Anspruch beweist ein Anfang nichts,
    // erst der ganze Marker.
    half_copied(&server, "");
    job_in(&a, Phase::Copy);
    resume(&a, false).await.unwrap();
    assert_eq!(server.take_changes(), [PUT_MARKER]);
    assert!(phase(&a) == Some(Phase::Copy));
    job_in(&a, Phase::Prepared);
    half_copied(&server, &marker[..marker.len() - 1]);
    assert!(resume(&a, true).await.is_err());
    assert!(phase(&a) == Some(Phase::Prepared));
    half_copied(&server, &marker);
    resume(&a, true).await.unwrap();
    assert!(phase(&a) == Some(Phase::Source));
    assert_eq!(server.take_changes(), [""; 0]);
}

/// Eine Seite mit 200 statt des Markers ist kein anderes Gerät. Mit dem Auftrag ginge der einzige
/// Schlüssel verloren.
#[tokio::test]
async fn a_page_instead_of_the_marker_never_drops_the_job() {
    let (server, a, _id) = plain_desktop().await;
    for phase_now in [Phase::Prepared, Phase::Claimed, Phase::Copy] {
        job_in(&a, phase_now);
        server.dav().dirs.insert("/notes-e2ee/".to_string());
        server.dav().put(MARKER, b"<html>Login</html>".to_vec());
        let result = resume(&a, true).await;
        assert!(matches!(result, Err(AppError::Crypto(_))), "{result:?}");
        assert!(phase(&a) == Some(phase_now));
        assert_eq!(server.take_changes(), [""; 0]);
    }
}

#[tokio::test]
async fn a_foreign_marker_drops_only_the_job() {
    let (server, a, _id) = plain_desktop().await;
    server.dav().dirs.insert("/notes-e2ee/".to_string());
    server.dav().dirs.insert("/notes-e2ee-assets/".to_string());
    let (foreign, _) = foreign_marker();
    let newer = foreign.replace("\"version\":1", "\"version\":2");
    assert_ne!(foreign, newer);
    let phases = [
        Phase::Prepared,
        Phase::Claimed,
        Phase::Source,
        Phase::Copy,
        Phase::Verify,
        Phase::Publish,
    ];
    for marker in [foreign, newer] {
        server.dav().put(MARKER, marker.into_bytes());
        let before = server.contents();
        for phase_now in phases {
            job_in(&a, phase_now);
            let result = resume(&a, true).await;
            assert!(matches!(result, Err(AppError::E2eeBlocked)), "{result:?}");
            assert!(no_job_left(&a));

            job_in(&a, phase_now);
            cancel(&a, true).await.unwrap();
            assert!(no_job_left(&a));
        }
        assert_eq!(server.take_changes(), [""; 0]);
        assert_eq!(server.contents(), before);
        // Ab jetzt gilt die normale Sperre.
        let why = a.sync().await.gate_error.unwrap().e2ee_why();
        assert!(matches!(why, Some("e2ee_active" | "e2ee_newer_version")));
    }

    // Er kommt genau zwischen dem Nachsehen und dem eigenen.
    let (server, a, _id) = plain_desktop().await;
    let (foreign, _) = foreign_marker();
    let body = foreign.clone().into_bytes();
    let theirs: Hook = Box::new(move |dav| {
        dav.put(MARKER, body);
    });
    server.dav().during.insert(PUT_MARKER.to_string(), theirs);
    let result = e2ee_migration::begin(a.app.handle(), new_job(&a), false).await;
    assert!(matches!(result, Err(AppError::PreconditionFailed)));
    let result = resume(&a, false).await;
    assert!(matches!(result, Err(AppError::E2eeBlocked)), "{result:?}");
    assert!(no_job_left(&a));
    assert_eq!(server.contents().1[MARKER], foreign.as_bytes());
}

#[tokio::test]
async fn a_removed_or_replaced_folder_stops_the_job() {
    let (server, a, _id) = plain_desktop().await;
    let theirs = "/notes-e2ee/aaaaaaaa-1111-2222-3333-444444444444.json";
    let changes: [(Phase, fn(&mut Dav)); 5] = [
        // Vor dem Marker ist der eigene Ordner da und leer, und Bilder gibt es keine.
        (Phase::Claimed, |dav| {
            dav.dirs.remove("/notes-e2ee/");
        }),
        (Phase::Claimed, |dav| {
            dav.put("/notes-e2ee/x.json", b"x".to_vec());
        }),
        (Phase::Claimed, |dav| {
            dav.dirs.insert("/notes-e2ee-assets/".to_string());
        }),
        (Phase::Source, |_| {}),
        (Phase::Copy, |dav| {
            dav.dirs.remove("/notes-e2ee/");
        }),
    ];
    for (phase_now, change) in changes {
        job_in(&a, phase_now);
        {
            let mut dav = server.dav();
            dav.dirs.insert("/notes-e2ee/".to_string());
            change(&mut dav);
        }
        let result = resume(&a, true).await;
        assert!(
            matches!(result, Err(AppError::E2eeTargetGone)),
            "{result:?}"
        );
        assert!(phase(&a) == Some(phase_now));
        assert_eq!(server.take_changes(), [""; 0]);
        let mut dav = server.dav();
        dav.files.remove(theirs);
        dav.files.remove("/notes-e2ee/x.json");
        dav.dirs.retain(|d| !d.starts_with("/notes-e2ee"));
    }
}

/// Eigener verschlüsselter Ordner mitten im Kopieren.
fn half_copied(server: &Server, marker: &str) {
    let mut dav = server.dav();
    for dir in ["/notes-e2ee/", "/notes-e2ee-assets/"] {
        dav.dirs.insert(dir.to_string());
    }
    dav.put(MARKER, marker.as_bytes().to_vec());
    let note = "/notes-e2ee/aaaaaaaa-1111-2222-3333-444444444444.json";
    dav.put(note, b"SNC1".to_vec());
    dav.put(&format!("/notes-e2ee-assets/{IMAGE}"), b"SNC1".to_vec());
    dav.requests.clear();
}

#[tokio::test]
async fn cancelling_removes_the_own_copy_and_then_the_job() {
    let (server, a, id) = plain_desktop().await;
    a.edit(&id, "typed meanwhile").await;
    let before = server.contents();
    let marker = new_job(&a).marker;
    for phase_now in [Phase::Claimed, Phase::Source, Phase::Copy, Phase::Verify] {
        // Abgeschnitten sperrt er andere Geräte trotzdem.
        for text in [marker.as_str(), &marker[..marker.len() / 2], ""] {
            half_copied(&server, text);
            job_in(&a, phase_now);
            // Bis zum Schluss sperrt der Auftrag.
            let file = job_file(&a);
            let last: Hook = Box::new(move |_| assert!(file.exists()));
            server.dav().during.insert(REMOVE[1].to_string(), last);
            cancel(&a, false).await.unwrap();
            assert_eq!(server.take_changes(), REMOVE);
            assert!(server.dav().during.is_empty());
            assert_eq!(server.contents(), before);
            assert!(no_job_left(&a));
        }
    }
    cancel(&a, false).await.unwrap();
    assert_eq!(server.dav().requests, [""; 0]);

    // Danach läuft der normale Sync, als wäre nichts gewesen.
    assert!(a.sync().await.gate_error.is_none());
    let note = server.note_at(&format!("/notes/{id}.json"));
    assert_eq!(note.content, "typed meanwhile");
}

#[tokio::test]
async fn cancelling_never_deletes_what_is_not_proven_to_be_its_own() {
    let (server, a, _id) = plain_desktop().await;
    let marker = new_job(&a).marker;
    let later = [Phase::Claimed, Phase::Source, Phase::Copy, Phase::Verify];

    // Vor dem Anspruch gehört ihm nichts, egal was dort liegt.
    for text in [marker.as_str(), ""] {
        half_copied(&server, text);
        let before = server.contents();
        job_in(&a, Phase::Prepared);
        cancel(&a, true).await.unwrap();
        assert!(no_job_left(&a));
        assert_eq!(server.contents(), before);
    }
    // Ordner da, aber kein Marker.
    server.dav().files.remove(MARKER);
    let before = server.contents();
    for phase_now in later {
        job_in(&a, phase_now);
        cancel(&a, true).await.unwrap();
        assert!(no_job_left(&a));
        assert_eq!(server.contents(), before);
    }
    // Bilder ohne Ordner, bevor dieses Gerät welche angelegt hat.
    server.dav().dirs.remove("/notes-e2ee/");
    server
        .dav()
        .files
        .retain(|p, _| !p.starts_with("/notes-e2ee/"));
    let before = server.contents();
    job_in(&a, Phase::Claimed);
    cancel(&a, true).await.unwrap();
    assert_eq!(server.contents(), before);

    // Fertig: Andere Geräte können schon beigetreten sein. Auch wenn die Liste halb ist.
    half_copied(&server, &marker);
    server.dav().put(LEDGER, b"SN".to_vec());
    let before = server.contents();
    for phase_now in later {
        let job = job_in(&a, phase_now);
        let result = cancel(&a, true).await;
        assert!(matches!(result, Err(AppError::E2eeCancelTooLate)));
        assert!(e2ee_migration::load(a.app.handle()).unwrap() == Some(job));
        assert_eq!(server.contents(), before);
    }
    server.dav().files.remove(LEDGER);
    let before = server.contents();
    job_in(&a, Phase::Publish);
    let result = cancel(&a, true).await;
    assert!(matches!(result, Err(AppError::E2eeCancelTooLate)));
    assert_eq!(server.contents(), before);
    assert_eq!(server.take_changes(), [""; 0]);
}

#[tokio::test]
async fn a_failed_cancel_can_be_repeated() {
    let (server, a, _id) = plain_desktop().await;
    let before = server.contents();
    let marker = new_job(&a).marker;
    let requests = [
        format!("GET {MARKER}"),
        "PROPFIND /notes-e2ee/".to_string(),
        REMOVE[0].to_string(),
        REMOVE[1].to_string(),
    ];
    for request in &requests {
        for answer in [None, Some(503), Some(207)] {
            half_copied(&server, &marker);
            job_in(&a, Phase::Copy);
            match answer {
                Some(code) => server.fail(request, code),
                None => {
                    server.dav().lost.insert(request.clone(), None);
                }
            }
            assert!(cancel(&a, false).await.is_err(), "{request} {answer:?}");
            assert!(phase(&a) == Some(Phase::Copy), "{request} {answer:?}");
            server.recover();
            cancel(&a, false).await.unwrap();
            assert_eq!(server.contents(), before, "{request} {answer:?}");
            assert!(no_job_left(&a));
        }
    }

    // 404 auf alles schickt auch ein Proxy, hinter dem der Server gerade fehlt.
    half_copied(&server, &marker);
    let copy = server.contents();
    job_in(&a, Phase::Copy);
    for request in &requests {
        server.fail(request, 404);
    }
    server.fail("PROPFIND /notes/", 404);
    let result = cancel(&a, false).await;
    assert!(matches!(result, Err(AppError::FolderNotFound(_))));
    assert!(phase(&a) == Some(Phase::Copy));
    assert_eq!(server.contents(), copy);
}

#[tokio::test]
async fn an_unreadable_job_can_be_cancelled() {
    let (server, a, _id) = plain_desktop().await;
    let plain = server.contents();
    let good = serde_json::to_string(&new_job(&a)).unwrap();
    let broken = || {
        std::fs::write(job_file(&a), &good[..good.len() / 2]).unwrap();
        server.dav().requests.clear();
    };
    // Kein Marker: nichts auf dem Server sperrt, ein Rest bleibt für die Rückfrage beim nächsten Mal.
    broken();
    cancel(&a, false).await.unwrap();
    assert!(no_job_left(&a));
    half_copied(&server, "");
    server.dav().files.remove(MARKER);
    let leftover = server.contents();
    broken();
    cancel(&a, true).await.unwrap();
    assert!(no_job_left(&a));
    assert_eq!(server.contents(), leftover);
    assert!(a.sync().await.gate_error.is_none());

    // Fertig verschlüsselt: Die normale Sperre fragt nach der Passphrase.
    half_copied(&server, &new_job(&a).marker);
    server.dav().put(LEDGER, b"SNC1".to_vec());
    let finished = server.contents();
    for confirmed in [false, true] {
        broken();
        cancel(&a, confirmed).await.unwrap();
        assert!(no_job_left(&a));
        assert_eq!(server.contents(), finished);
    }
    let blocked = a.sync().await.gate_error;
    assert!(matches!(blocked, Some(AppError::E2eeBlocked)));

    // Unfertig: Es kann das eigene sein oder ein anderes Gerät, das gerade verschlüsselt.
    server.dav().files.remove(LEDGER);
    let unfinished = server.contents();
    broken();
    let result = cancel(&a, false).await;
    assert!(matches!(result, Err(AppError::E2eeUnproven)), "{result:?}");
    assert_eq!(server.contents(), unfinished);
    assert!(job_file(&a).exists());
    assert_eq!(server.take_changes(), [""; 0]);
    cancel(&a, true).await.unwrap();
    assert_eq!(server.take_changes(), REMOVE);
    assert_eq!(server.contents(), plain);
    assert!(no_job_left(&a));

    // Der Server antwortet nicht richtig: Das beweist nichts.
    broken();
    for request in [format!("GET {MARKER}"), "PROPFIND /notes-e2ee/".to_string()] {
        server.fail(&request, 503);
        assert!(cancel(&a, true).await.is_err());
        assert!(job_file(&a).exists());
        server.recover();
    }
    // Auch die Einstellungen sind weg: Dann gibt es keinen Server mehr, der dazugehört.
    let settings = a.app.handle().store("settings.json").unwrap();
    settings.delete("server_url");
    broken();
    cancel(&a, false).await.unwrap();
    assert!(no_job_left(&a));
    assert_eq!(server.dav().requests, [""; 0]);
}

/// Marker und Schlüssel im Auftrag gehören zusammen, sonst wäre alles Kopierte für immer unlesbar.
#[tokio::test]
async fn a_job_whose_key_does_not_fit_its_marker_is_unreadable() {
    let (server, a, _id) = plain_desktop().await;
    let mut job = new_job(&a);
    job.key[0] ^= 1;
    e2ee_migration::save(a.app.handle(), &job).unwrap();
    assert!(e2ee_migration::load(a.app.handle()).is_err());
    assert!(resume(&a, true).await.is_err());
    assert_eq!(server.dav().requests, [""; 0]);
}

/// `save_credentials` und `save_settings` warten nicht auf den Lock.
#[tokio::test]
async fn a_job_for_a_target_changed_meanwhile_is_dropped_before_the_first_request() {
    let (server, a, _id) = plain_desktop().await;
    let changes = [
        ("server_url", "http://127.0.0.1:1"),
        ("username", "other"),
        ("sync_folder", "other"),
    ];
    for (key, value) in changes {
        a.set_setting(key, value);
        let result = e2ee_migration::begin(a.app.handle(), new_job(&a), true).await;
        assert!(matches!(result, Err(AppError::E2eeOtherTarget)), "{key}");
        assert!(no_job_left(&a), "{key}");

        // Ein laufender Auftrag bleibt dagegen, bis sein Ziel wieder eingetragen ist.
        job_in(&a, Phase::Copy);
        for result in [resume(&a, true).await, cancel(&a, true).await] {
            assert!(matches!(result, Err(AppError::E2eeOtherTarget)), "{key}");
        }
        assert!(phase(&a) == Some(Phase::Copy));
        assert_eq!(server.dav().requests, [""; 0], "{key}");
        a.save_target(&server);
        cancel(&a, false).await.unwrap();
        server.dav().requests.clear();
    }
}

#[tokio::test]
async fn a_full_disk_never_leaves_a_claim_without_a_job() {
    let (server, a, _id) = plain_desktop().await;
    let tmp = job_file(&a).with_extension("tmp");
    std::fs::create_dir(&tmp).unwrap();
    let result = e2ee_migration::begin(a.app.handle(), new_job(&a), false).await;
    assert!(matches!(result, Err(AppError::StorageError(_))));
    assert!(phase(&a).is_none());
    assert_eq!(server.dav().requests, [""; 0]);
    std::fs::remove_dir(&tmp).unwrap();

    // Voll erst nach dem Anlegen: Der Besitz ist nicht festgehalten, also gilt er nicht.
    let full: Hook = Box::new(move |_| std::fs::create_dir(&tmp).unwrap());
    server.dav().during.insert(CLAIM.to_string(), full);
    let result = e2ee_migration::begin(a.app.handle(), new_job(&a), false).await;
    assert!(matches!(result, Err(AppError::StorageError(_))));
    assert!(phase(&a) == Some(Phase::Prepared));
    assert_eq!(server.take_changes(), [CLAIM]);
    std::fs::remove_dir(job_file(&a).with_extension("tmp")).unwrap();
    let result = resume(&a, false).await;
    assert!(matches!(result, Err(AppError::E2eeLeftover)), "{result:?}");
}
