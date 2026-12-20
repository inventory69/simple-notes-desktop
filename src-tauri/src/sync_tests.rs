//! Ganze Sync-Zyklen: der echte `run_sync` und die echten Tauri-Commands gegen einen WebDAV im
//! Speicher. Gegenstück zu Androids `SyncHarness.kt`/`FakeWebDav`, die Szenarien sind von dort.

use crate::error::AppError;
use crate::models::{Note, SyncStatus};
use crate::store::StoreExt;
use crate::sync_engine::{run_sync, SyncSummary};
use crate::webdav::WebDavClient;
use crate::{assets, crypto, e2ee, local_store, WebDavState, TRASH_RETENTION_MS};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard};
use tauri::test::{mock_builder, mock_context, noop_assets, MockRuntime};
use tauri::{App, AppHandle, Manager};
use wiremock::{matchers, Mock, MockServer, Request, Respond, ResponseTemplate};

// ── WebDAV im Speicher ───────────────────────────────────────────────────────

type Hook = Box<dyn FnOnce() + Send>;

/// GET/PUT/DELETE/MKCOL/PROPFIND wie Apache und Nextcloud: 404 für Fehlendes, 409 ohne
/// Elternordner, 412 bei falschem `If-Match`. Pfade sind die kodierten Request-Pfade, Ordner enden
/// auf `/`.
#[derive(Default)]
struct Dav {
    files: BTreeMap<String, (Vec<u8>, String)>,
    dirs: BTreeSet<String>,
    /// Erzwungene Fehler je `"METHOD /pfad"`.
    forced: HashMap<String, u16>,
    /// Läuft einmalig, während das nächste PUT einer Notiz unterwegs ist.
    during_put: Option<Hook>,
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
        if !self.dirs.contains(path) {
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
            xml += &format!(
                "<d:response><d:href>{p}</d:href><d:propstat><d:prop>{props}</d:prop>\
                 <d:status>HTTP/1.1 200 OK</d:status></d:propstat></d:response>"
            );
        }
        ResponseTemplate::new(207).set_body_string(xml + "</d:multistatus>")
    }
}

#[derive(Clone)]
struct FakeDav(Arc<Mutex<Dav>>);

impl Respond for FakeDav {
    fn respond(&self, req: &Request) -> ResponseTemplate {
        let path = req.url.path();
        let key = format!("{} {}", req.method, path);
        let mut dav = self.0.lock().unwrap();
        dav.requests.push(key.clone());
        if let Some(code) = dav.forced.get(&key) {
            return ResponseTemplate::new(*code);
        }
        match req.method.as_str() {
            "GET" => match dav.files.get(path) {
                Some((body, etag)) => ResponseTemplate::new(200)
                    .set_body_bytes(body.clone())
                    .insert_header("ETag", etag.as_str()),
                None => ResponseTemplate::new(404),
            },
            "PUT" => {
                if is_note_path(path) {
                    if let Some(hook) = dav.during_put.take() {
                        hook();
                    }
                }
                let current = dav.files.get(path).map(|(_, etag)| etag.as_str());
                if let Some(want) = req.headers.get("If-Match") {
                    if current != want.to_str().ok() {
                        return ResponseTemplate::new(412);
                    }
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
        self.dav().forced.clear();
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
    /// Verbunden wie nach `connect`: Verzeichnisse angelegt, erster Sync gelaufen. Der ist
    /// Voraussetzung für Ordner-Tests, `reconcile_local_only` läuft nur dort.
    async fn connected_to(server: &Server) -> Self {
        Self::connected_with(server, None).await
    }

    /// `key`: Masterkey, den dieses Gerät für den verschlüsselten Ordner schon gespeichert hat.
    async fn connected_with(server: &Server, key: Option<&[u8]>) -> Self {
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
        if let Some(key) = key {
            e2ee::save_key(app.handle(), &client.e2ee_marker_url(), key).unwrap();
        }
        e2ee::check_connection(&client, app.handle(), false)
            .await
            .unwrap();
        let device = Self { app, client, dir };
        device.sync().await;
        device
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

    async fn resolve(&self, id: &str, resolution: &str) -> crate::error::Result<()> {
        tick();
        let state = self.app.state::<WebDavState>();
        crate::resolve_conflict(id.to_string(), resolution.to_string(), self.handle(), state).await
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

    assert_eq!(a.sync().await.notes_uploaded, 1);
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
    server.dav().during_put = Some(Box::new(move || {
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
        a.sync().await;
        server.recover();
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

    // Schlüsseldatei kaputt: Fehler, kein „kein Schlüssel".
    std::fs::write(a.dir.join("e2ee_key.json"), "{").unwrap();
    server.dav().files.remove(MARKER);
    let blocked = a.sync().await.gate_error;
    assert!(matches!(blocked, Some(AppError::StorageError(_))));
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
async fn an_incomplete_listing_never_makes_a_folder_local_only() {
    let (server, a, _b, id) = shared_note(Some("Work")).await;
    local_store::reset_local_only_reconciled(a.app.handle());
    server.fail("PROPFIND /notes/Work/", 500);
    a.sync().await;
    assert!(!local_store::local_only_reconciled(a.app.handle()));
    server.recover();
    a.sync().await;
    assert!(local_store::local_only_reconciled(a.app.handle()));
    assert!(!local_store::is_local_only(a.app.handle(), Some("Work")));
    assert_eq!(a.get(&id).sync_status, SyncStatus::Synced);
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
