//! Ganze Sync-Zyklen: der echte `run_sync` und die echten Tauri-Commands gegen einen WebDAV im
//! Speicher. Gegenstück zu Androids `SyncHarness.kt`/`FakeWebDav`, die Szenarien sind von dort.

use crate::activity_log::{self, Op};
use crate::e2ee_migration::{self, Confirmed, Migration, MigrationState, Phase, Progress};
use crate::error::AppError;
use crate::models::{ChecklistItem, DeletionLedger, Note, SyncStatus};
use crate::scheduler::SyncOutcome;
use crate::store::StoreExt;
use crate::sync_engine::{load_bases, run_sync, save_bases, SyncSummary};
use crate::webdav::{Dir, File, WebDavClient};
use crate::{
    assets, crypto, e2ee, folders, ledger, local_store, DeviceIdState, SyncLockState, WebDavState,
    TRASH_RETENTION_MS,
};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};
use tauri::test::{mock_builder, mock_context, noop_assets, MockRuntime};
use tauri::{App, AppHandle, Listener, Manager};
use wiremock::{matchers, Mock, MockServer, Request, Respond, ResponseTemplate};

// ── WebDAV im Speicher ───────────────────────────────────────────────────────

/// Bekommt den Server, der ist währenddessen gesperrt.
type Hook = Box<dyn FnOnce(&mut Dav) + Send>;

/// So reißt die Verbindung ab. Danach kommt keine Anfrage mehr an.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Cut {
    /// Die Anfrage kommt nicht mehr an.
    Before,
    /// Sie wirkt, nur die Antwort geht verloren.
    After,
    /// Von einem PUT kommt die Hälfte an und bleibt liegen, wie bei hacdias/webdav.
    Half,
}

/// GET/PUT/DELETE/MKCOL/PROPFIND wie Apache und Nextcloud: 404 für Fehlendes, 409 ohne
/// Elternordner, 412 bei falschem `If-Match` oder `If-None-Match: *` auf Vorhandenes. Pfade sind die kodierten Request-Pfade, Ordner enden
/// auf `/`. Ein Ordner ist auch ohne `/` am Ende gemeint, und GET listet ihn, beides wie hacdias/webdav.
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
    /// Läuft einmalig nach so vielen weiteren Anfragen, bevor die nächste wirkt.
    at: Option<(usize, Hook)>,
    /// Gesetzt: Die laufende Anfrage reißt so ab, alle weiteren kommen nicht mehr an.
    cut: Option<Cut>,
    /// Ein Server, der keine ETags kennt.
    no_etags: bool,
    /// Je Pfad eine andere Größe im Listing, `None` = er nennt keine.
    sizes: HashMap<String, Option<usize>>,
    /// Je Pfad eine Änderungszeit in ms. `deletions.json` ist sonst von jetzt, alles andere alt.
    times: HashMap<String, i64>,
    /// Lehnt jedes PUT mit Bedingung so ab, auch eine erfüllte.
    refuses: Option<u16>,
    /// Groß und klein sind derselbe Name, wie unter Windows und macOS.
    fold_case: bool,
    /// Je `"METHOD /pfad"`: Die Anfrage wirkt, die Antwort kommt erst nach einer Stunde.
    stuck: BTreeSet<String>,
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

    /// Der Ordner unter diesem Pfad, mit oder ohne `/` am Ende.
    fn dir_at(&self, path: &str) -> Option<String> {
        let dir = format!("{}/", path.trim_end_matches('/'));
        self.dirs.contains(&dir).then_some(dir)
    }

    /// Der Pfad, wie er hier schon heißt.
    fn stored(&self, path: &str) -> String {
        let asked = path.to_lowercase();
        let known = self.dirs.iter().chain(self.files.keys());
        let known = known.filter(|p| self.fold_case && asked.starts_with(&p.to_lowercase()));
        let known = known.max_by_key(|p| p.len());
        known.map_or(path.to_string(), |p| format!("{p}{}", &path[p.len()..]))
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
                Some(_) if self.no_etags => "<d:resourcetype/>".to_string(),
                Some((body, etag)) => format!(
                    "<d:resourcetype/><d:getetag>{etag}</d:getetag>\
                     <d:getlastmodified>{modified}</d:getlastmodified>{size}",
                    size = match self.sizes.get(p).copied().unwrap_or(Some(body.len())) {
                        Some(n) => format!("<d:getcontentlength>{n}</d:getcontentlength>"),
                        None => String::new(),
                    },
                    modified = match self.times.get(p) {
                        Some(time) => http_date(*time),
                        None if p.ends_with("/deletions.json") => {
                            http_date(chrono::Utc::now().timestamp_millis())
                        }
                        None => modified(etag),
                    },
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

/// Änderungszeit einer Datei, nach jedem Schreiben eine Sekunde später. Alt genug für die Bild-Aufräumung
/// (72 h).
fn modified(etag: &str) -> String {
    let n: i64 = etag.trim_matches('"')[1..].parse().unwrap();
    http_date((1_704_067_200 + n) * 1000)
}

fn http_date(ms: i64) -> String {
    let time = chrono::DateTime::from_timestamp_millis(ms).unwrap();
    time.format("%a, %d %b %Y %H:%M:%S GMT").to_string()
}

/// Antwort mit ETag, falls der Server welche kennt.
fn with_etag(response: ResponseTemplate, etag: &str, dav: &Dav) -> ResponseTemplate {
    if dav.no_etags {
        response
    } else {
        response.insert_header("ETag", etag)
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
        let path = dav.stored(path);
        let path = path.as_str();
        match req.method.as_str() {
            "GET" => {
                if is_note_path(path) {
                    if let Some(hook) = dav.during_get.take() {
                        hook(&mut dav);
                    }
                }
                match dav.files.get(path) {
                    Some((body, etag)) => {
                        let found = ResponseTemplate::new(200).set_body_bytes(body.clone());
                        with_etag(found, etag, &dav)
                    }
                    None => dav.propfind(&dav.dir_at(path).unwrap_or_default()),
                }
            }
            "PUT" => {
                if is_note_path(path) {
                    if let Some(hook) = dav.during_put.take() {
                        hook(&mut dav);
                    }
                }
                let conditional = ["If-Match", "If-None-Match"];
                let conditional = conditional.iter().any(|h| req.headers.contains_key(*h));
                if let Some(code) = dav.refuses.filter(|_| conditional) {
                    return ResponseTemplate::new(code);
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
                if dav.dir_at(path).is_some() || !dav.dirs.contains(&parent_of(path)) {
                    return ResponseTemplate::new(409);
                }
                let code = if current.is_some() { 204 } else { 201 };
                let etag = dav.put(path, req.body.clone());
                with_etag(ResponseTemplate::new(code), &etag, &dav)
            }
            "DELETE" => {
                let was_file = dav.files.remove(path).is_some();
                let dir = dav.dir_at(path).filter(|d| d != "/");
                if let Some(dir) = &dir {
                    dav.files.retain(|p, _| !p.starts_with(dir));
                    dav.dirs.retain(|p| !p.starts_with(dir));
                }
                ResponseTemplate::new(if was_file || dir.is_some() { 204 } else { 404 })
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
        // Nicht `MockServer::start()`: Das verwendet Server früherer Tests wieder, und deren Hintergrund-Sync
        // käme hier noch an.
        let http = MockServer::builder().start().await;
        let (is_lost, effect) = (dav.clone(), dav.clone());
        // Sieht jede Anfrage genau einmal und als Erstes, deshalb zählt sie auch.
        Mock::given(move |req: &Request| {
            let mut dav = is_lost.0.lock().unwrap();
            match dav.at.take() {
                Some((0, hook)) => hook(&mut dav),
                Some((n, hook)) => dav.at = Some((n - 1, hook)),
                None => {}
            }
            dav.cut.is_some() || dav.lost.contains_key(&request_key(req))
        })
        .respond_with_err(move |req: &Request| {
            let cut = effect.0.lock().unwrap().cut;
            if cut != Some(Cut::Before) {
                effect.respond(req);
                let mut dav = effect.0.lock().unwrap();
                let arrived = match cut {
                    Some(Cut::Half) if req.method.as_str() == "PUT" => Some(req.body.len() / 2),
                    Some(_) => None,
                    None => dav.lost[&request_key(req)],
                };
                if let (Some(n), Some((body, _))) = (arrived, dav.files.get_mut(req.url.path())) {
                    body.truncate(n);
                }
                dav.cut = cut.map(|_| Cut::Before);
            }
            std::io::Error::other("connection lost")
        })
        .mount(&http)
        .await;
        let answers = dav.clone();
        Mock::given(matchers::any())
            .respond_with(move |req: &Request| {
                let response = answers.respond(req);
                let hour = std::time::Duration::from_secs(3600);
                match answers.0.lock().unwrap().stuck.contains(&request_key(req)) {
                    true => response.set_delay(hour),
                    false => response,
                }
            })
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
        dav.stuck.clear();
        dav.at = None;
        dav.cut = None;
    }

    /// Nach `n` weiteren Anfragen, bevor die nächste wirkt.
    fn after_requests(&self, n: usize, hook: impl FnOnce(&mut Dav) + Send + 'static) {
        self.dav().at = Some((n, Box::new(hook)));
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
        Self::at(new_data_dir(), server)
    }

    /// Dasselbe Gerät nach einem Absturz und Neustart: Es zählt nur, was auf der Platte steht.
    fn restarted(&self, server: &Server) -> Self {
        Self::copy_of(&self.dir, server)
    }

    /// Gerät mit einer Kopie dieses Datenordners, verbunden mit `server`.
    fn copy_of(data: &Path, server: &Server) -> Self {
        let dir = new_data_dir();
        copy_dir(data, &dir);
        // Der Schlüssel gilt nur für die Adresse, unter der verschlüsselt wurde.
        let read = |name: &str| std::fs::read_to_string(dir.join(name)).unwrap_or_default();
        let key: serde_json::Value =
            serde_json::from_str(&read("e2ee_key.json")).unwrap_or_default();
        if let Some(before) = key["target"].as_str().and_then(|t| t.strip_suffix(MARKER)) {
            for name in ["e2ee_key.json", "sync_state.json"] {
                let text = read(name).replace(before, &server.http.uri());
                std::fs::write(dir.join(name), text).unwrap();
            }
        }
        let device = Self::at(dir, server);
        device.save_target(server);
        device
    }

    fn at(dir: PathBuf, server: &Server) -> Self {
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
        app.manage(MigrationState::default());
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
        self.set_setting("offline_mode", false);
    }

    /// Der Schalter in den Einstellungen.
    async fn go_offline(&self) {
        self.set_setting("offline_mode", true);
        crate::disconnect(self.app.state()).await.unwrap();
    }

    fn e2ee_status(&self) -> e2ee::Status {
        e2ee::status(self.app.handle(), Some(&self.client))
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

fn new_data_dir() -> PathBuf {
    std::env::temp_dir().join(format!("simple-notes-test-{}", uuid::Uuid::new_v4()))
}

/// Ein Ordner namens `….tmp` steht für den vollen Datenträger und geht nicht mit.
fn copy_dir(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).unwrap();
    for entry in std::fs::read_dir(from).unwrap() {
        let path = entry.unwrap().path();
        let target = to.join(path.file_name().unwrap());
        if path.is_file() {
            std::fs::copy(&path, target).unwrap();
        } else if path.extension().is_none_or(|e| e != "tmp") {
            copy_dir(&path, &target);
        }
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
/// Kein Hash im Namen, deshalb darf der Inhalt in den Tests beliebig sein ([`crate::images::matches_name`]).
const IMAGE: &str = "image.png";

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
    let mut titles: Vec<String> = open.map(|n| n.title).collect();
    titles.sort_unstable();
    titles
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

/// Android lädt eine anderswo endgültig gelöschte, hier aber geänderte Notiz wieder hoch und lässt den Eintrag in
/// der Löschliste stehen. Fehlt dann nur die Markierungsdatei, zählt ihre verschlüsselte Datei, nicht der Eintrag.
#[tokio::test]
async fn leaving_keeps_a_living_note_that_is_still_on_the_deletion_list() {
    let (server, desktop, phone, id) = joined_desktop().await;
    desktop.edit(&id, "newer, encrypted").await;
    let only_encrypted = desktop.write("Only encrypted", None).await;
    desktop.sync().await;
    phone.sync().await;
    tick();
    let encrypted = desktop.client.with_key(vector_marker().1);
    let ids = [id.clone(), only_encrypted.clone()];
    let now = chrono::Utc::now().timestamp_millis();
    ledger::append(
        &encrypted,
        desktop.app.handle(),
        &ids,
        "android",
        now,
        i64::MAX,
    )
    .await
    .unwrap();

    server.dav().files.remove(MARKER);
    desktop.sync().await;
    desktop.leave().await.unwrap();
    for _ in 0..2 {
        desktop.sync().await;
    }
    let fresh = Device::connected_to(&server).await;
    for device in [&desktop, &fresh] {
        assert_eq!(device.get(&id).content, "newer, encrypted");
        assert_eq!(device.get(&only_encrypted).content, "Only encrypted text");
    }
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
async fn an_open_job_without_a_connection_sends_nothing_and_everything_is_caught_up() {
    let (server, a, id) = migrating_desktop().await;
    let job = std::fs::read(job_file(&a)).unwrap();
    let start = || {
        let (secret, code) = (PASSPHRASE.to_string(), RECOVERY_CODE.to_string());
        crate::start_encryption(secret, code, Confirmed::default(), a.handle())
    };
    // Offline eingestellt, aber noch verbunden. Online, aber nach dem Start noch nie verbunden.
    for (offline, connected) in [(true, true), (false, false), (true, false)] {
        a.set_setting("offline_mode", offline);
        let client = connected.then(|| a.client.clone());
        *a.app.state::<WebDavState>().0.lock().unwrap() = client;
        crate::scheduler::run_once(a.app.handle()).await;
        assert_eq!(crate::sync(a.handle()).await.unwrap(), SyncOutcome::Offline);
        let result = crate::continue_encryption(true, a.handle()).await;
        assert_eq!(result.unwrap(), SyncOutcome::Offline);
        assert!(matches!(start().await, Err(AppError::NotConnected)));
        if offline {
            // Der Server ist vielleicht da, nur fragen darf ihn niemand.
            let result = cancel_in_app(&a, ONLY_HERE).await;
            assert!(matches!(result, Err(AppError::NotConnected)), "{result:?}");
        }
        assert_eq!(server.dav().requests, [""; 0], "{offline} {connected}");
        assert_eq!(std::fs::read(job_file(&a)).unwrap(), job);
    }
    assert_eq!(a.get(&id).sync_status, SyncStatus::Pending);
    // „Meine behalten" entscheidet nur lokal.
    a.resolve(&id, "keep_mine").await.unwrap();
    let status = crate::e2ee_status(a.handle()).await.unwrap();
    assert_eq!(status.blocked.as_deref(), Some("e2ee_migrating"));
    let waiting = Progress {
        phase: Some(Phase::Copy),
        ..Default::default()
    };
    assert_eq!(status.migration, Some(waiting));
    let (url, user, password) = (server.http.uri(), "u".to_string(), "p".to_string());
    let status = crate::e2ee_check(url, user, password, None, a.handle()).await;
    assert_eq!(status.unwrap().blocked.as_deref(), Some("e2ee_migrating"));
    assert_eq!(server.dav().requests, [""; 0]);

    std::fs::remove_file(job_file(&a)).unwrap();
    a.set_setting("offline_mode", false);
    *a.app.state::<WebDavState>().0.lock().unwrap() = Some(a.client.clone());
    assert_eq!(crate::sync(a.handle()).await.unwrap(), SyncOutcome::Done);
    let status = a.e2ee_status();
    assert_eq!((status.blocked, status.migration), (None, None));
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
        let mut result = crate::sync(a.handle()).await;
        // Der Lauf, den `connect` in der Runde davor angestoßen hat.
        while matches!(result, Ok(SyncOutcome::Busy)) {
            tick();
            result = crate::sync(a.handle()).await;
        }
        open.check(&[&server], &format!("sync {name}"), result);
        assert!(a.e2ee_status().migration.unwrap().phase.is_none(), "{name}");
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

/// Derselbe Server, inzwischen ein anderes Konto oder ein neues Passwort.
#[tokio::test]
async fn a_late_connection_does_not_bring_back_the_old_account() {
    let server = Server::start().await;
    let a = Device::offline(&server);
    a.save_target(&server);
    let connected = || a.app.state::<WebDavState>().0.lock().unwrap().is_some();
    *a.app.state::<WebDavState>().0.lock().unwrap() = None;
    for (username, password) in [("old", "p"), ("u", "old")] {
        let late = credentials(server.http.uri(), username, password);
        assert!(!connect(&a, late, "notes").await.unwrap());
        assert!(!connected(), "{username} {password}");
    }
    let saved = credentials(server.http.uri(), "u", "p");
    assert!(connect(&a, saved, "notes").await.unwrap());
    assert!(connected());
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

// ── Endgültig gelöscht, ohne die letzte Bearbeitung eines anderen Geräts zu kennen ───

/// Notiz, die beide Geräte schon kennen, im Klartext oder verschlüsselt.
async fn shared_in(encrypted: bool, folder: Option<&str>) -> (Server, Device, Device, String) {
    let (server, a, b, id) = if encrypted {
        let (server, a, b, id, ..) = shared_encrypted_note(folder).await;
        (server, a, b, id)
    } else {
        shared_note(folder).await
    };
    // Ein leerer Server gälte als Fehler, und B behielte die gelöschte Notiz.
    a.write("Keep", None).await;
    a.sync().await;
    b.sync().await;
    (server, a, b, id)
}

/// Ab jetzt ein Server ohne ETags, und die Geräte kennen keine von ihm.
fn without_etags(server: &Server, devices: [&Device; 2]) {
    server.dav().no_etags = true;
    for device in devices {
        let mut bases = load_bases(device.app.handle());
        bases.etags.clear();
        save_bases(device.app.handle(), &bases);
    }
}

/// Alle Dateien der Notiz auf dem Server, je Pfad.
fn copies_of(server: &Server, id: &str) -> BTreeMap<String, Note> {
    let mut opened = decrypted(server);
    let mut paths = server.notes();
    paths.retain(|path| path.contains(id));
    let read = |path: String| match opened.remove(&path) {
        Some(body) => {
            let body = body.expect("not decryptable");
            (path, serde_json::from_slice(&body).unwrap())
        }
        None => {
            let note = server.note_at(&path);
            (path, note)
        }
    };
    paths.into_iter().map(read).collect()
}

/// Steht die Notiz in der geteilten Löschliste?
fn recorded(server: &Server, id: &str) -> bool {
    let sealed = decrypted(server).remove(LEDGER).flatten();
    let plain = server.dav().files.get(LEDGER_PLAIN).map(|f| f.0.clone());
    let mut lists = [sealed, plain].into_iter().flatten();
    lists.any(|body| String::from_utf8_lossy(&body).contains(id))
}

fn nothing_queued(device: &Device) -> bool {
    crate::sync_queue::all_deletions(device.app.handle()).is_empty()
}

/// Beide Geräte syncen, dann steht `text` auf dem Server und auf beiden, und es kehrt Ruhe ein.
async fn assert_spared(server: &Server, a: &Device, b: &Device, id: &str, text: &str, case: &str) {
    for device in [a, b, a, b] {
        assert!(device.sync().await.gate_error.is_none(), "{case}");
    }
    let copies = copies_of(server, id);
    let texts: Vec<_> = copies.values().map(|n| n.content.as_str()).collect();
    assert_eq!(texts, [text], "{case}: {:?}", copies.keys());
    assert!(!recorded(server, id), "{case}: in the deletion list");
    for device in [a, b] {
        let note = device.find(id).unwrap_or_else(|| panic!("{case}: gone"));
        assert_eq!(note.content, text, "{case}");
        assert_eq!(note.sync_status, SyncStatus::Synced, "{case}");
        assert!(note.trashed_at.is_none(), "{case}");
        assert!(nothing_queued(device), "{case}");
    }
    server.take_writes();
    a.sync().await;
    b.sync().await;
    assert_eq!(server.take_writes(), [""; 0], "{case}");
}

/// Beide Geräte syncen, dann ist die Notiz überall weg.
async fn assert_gone(server: &Server, a: &Device, b: &Device, id: &str, case: &str) {
    for device in [a, b, a, b] {
        assert!(device.sync().await.gate_error.is_none(), "{case}");
    }
    let copies = copies_of(server, id);
    assert!(copies.is_empty(), "{case}: {:?}", copies.keys());
    assert!(recorded(server, id), "{case}: not in the deletion list");
    for device in [a, b] {
        assert!(device.find(id).is_none(), "{case}");
        assert!(nothing_queued(device), "{case}");
    }
}

const LAYOUTS: [(bool, bool); 3] = [(false, true), (true, true), (false, false)];

#[tokio::test]
async fn purging_spares_an_edit_this_device_has_not_seen() {
    for (encrypted, etags) in LAYOUTS {
        for way in ["purge", "empty trash", "expired"] {
            let case = format!("{way}, encrypted: {encrypted}, etags: {etags}");
            let (server, a, b, id) = shared_in(encrypted, Some("Work")).await;
            if !etags {
                without_etags(&server, [&a, &b]);
            }
            b.edit(&id, "from b").await;
            b.sync().await;
            a.trash(&id).await;
            match way {
                "purge" => a.purge(&id).await,
                "empty trash" => crate::empty_trash(a.handle()).await.unwrap(),
                _ => {
                    let mut expired = a.get(&id);
                    expired.trashed_at = Some(1);
                    local_store::put_note(a.app.handle(), &expired);
                    crate::list_notes(a.handle()).await.unwrap();
                }
            }
            assert!(a.find(&id).is_none(), "{case}");
            assert_spared(&server, &a, &b, &id, "from b", &case).await;
        }
    }
}

/// Hier verschoben, danach schreibt jemand noch an den alten Platz. Auch wenn die eigene Datei die neuere
/// ist, muss die fremde sichtbar werden und nicht nur liegen bleiben.
#[tokio::test]
async fn purging_spares_an_unseen_edit_in_the_old_folder() {
    for own_is_newer in [false, true] {
        let case = format!("own is newer: {own_is_newer}");
        let (server, a, b, id) = shared_note(None).await;
        a.create_folder("Work", false).await;
        a.move_to(&id, Some("Work")).await;
        a.sync().await;
        let mut foreign = b.get(&id);
        foreign.content = "from b".to_string();
        let offset = if own_is_newer { -1 } else { 1 };
        foreign.updated_at = a.get(&id).updated_at + offset;
        let old = format!("/notes/{id}.json");
        server
            .dav()
            .put(&old, serde_json::to_vec(&foreign).unwrap());
        a.purge(&id).await;
        assert_spared(&server, &a, &b, &id, "from b", &case).await;
        assert!(copies_of(&server, &id).contains_key(&old), "{case}");
    }
}

/// Angeheftet, verschoben oder eine alte Kopie ist kein neuer Text.
#[tokio::test]
async fn purging_without_a_foreign_edit_still_reaches_everywhere() {
    let everywhere = [
        "untouched",
        "pinned by b",
        "moved by b",
        "pinned and moved by b",
        "edited here before",
        "trashed and synced before",
    ];
    for (encrypted, etags) in LAYOUTS {
        // Eine zweite Datei gibt es nur im Klartext. Ohne ETags kennt sie hier erst der nächste Sync.
        let left_behind = ["own copy left behind", "copy of b left behind"];
        let more = left_behind.iter().filter(|_| !encrypted && etags);
        for way in everywhere.iter().chain(more) {
            let case = format!("{way}, encrypted: {encrypted}, etags: {etags}");
            let (server, a, b, id) = shared_in(encrypted, None).await;
            if !etags {
                without_etags(&server, [&a, &b]);
            }
            let stuck = format!("DELETE /notes/{id}.json");
            if way.contains("pinned") {
                tick();
                let ids = vec![id.clone()];
                crate::pin_notes(ids, true, b.handle()).await.unwrap();
            }
            if way.contains("moved") {
                b.create_folder("Work", false).await;
                b.move_to(&id, Some("Work")).await;
            }
            match *way {
                "edited here before" => a.edit(&id, "from a").await,
                "trashed and synced before" => {
                    a.trash(&id).await;
                    a.sync().await;
                }
                "own copy left behind" => {
                    a.create_folder("Work", false).await;
                    a.edit(&id, "from a").await;
                    a.move_to(&id, Some("Work")).await;
                    server.fail(&stuck, 500);
                    a.sync().await;
                    assert_eq!(copies_of(&server, &id).len(), 2);
                }
                "copy of b left behind" => {
                    // Diese Fassung sieht A nur als überholte Datei.
                    b.edit(&id, "first").await;
                    b.sync().await;
                    b.create_folder("Work", false).await;
                    b.edit(&id, "second").await;
                    b.move_to(&id, Some("Work")).await;
                    server.fail(&stuck, 500);
                    b.sync().await;
                    a.sync().await;
                    assert_eq!(a.get(&id).content, "second");
                    assert_eq!(copies_of(&server, &id).len(), 2);
                }
                _ => {
                    b.sync().await;
                }
            }
            server.recover();
            a.purge(&id).await;
            assert_gone(&server, &a, &b, &id, &case).await;
        }
    }
}

/// Lässt sich nicht nachsehen, wartet der Auftrag, auch über einen Neustart, und weiß dann noch, was er
/// vergleichen muss.
#[tokio::test]
async fn purging_waits_while_the_server_copy_cannot_be_checked() {
    for encrypted in [false, true] {
        for fault in ["file", "listing", "garbage"] {
            let case = format!("{fault}, encrypted: {encrypted}");
            let (server, a, b, id) = shared_in(encrypted, Some("Work")).await;
            b.edit(&id, "from b").await;
            b.sync().await;
            a.purge(&id).await;
            let dir = if encrypted {
                "/notes-e2ee/"
            } else {
                "/notes/Work/"
            };
            let path = format!("{dir}{id}.json");
            let good = server.dav().files[&path].0.clone();
            match fault {
                "file" => server.fail(&format!("GET {path}"), 500),
                "listing" => server.fail(&format!("PROPFIND {dir}"), 500),
                _ => drop(server.dav().put(&path, b"garbage".to_vec())),
            }
            a.sync().await;
            let a = a.restarted(&server);
            a.sync().await;
            assert!(server.dav().files.contains_key(&path), "{case}: deleted");
            assert!(!recorded(&server, &id), "{case}");
            assert!(!nothing_queued(&a), "{case}: forgotten");
            assert!(a.find(&id).is_none(), "{case}: back without a check");

            server.recover();
            if fault == "garbage" {
                server.dav().put(&path, good);
            }
            assert_spared(&server, &a, &b, &id, "from b", &case).await;
        }
    }
}

/// Ein Ordner, der sich nicht listen lässt, hält nur die Löschungen auf, die er betreffen kann.
#[tokio::test]
async fn an_unreadable_folder_only_holds_back_its_own_purges() {
    let (server, a, b, elsewhere) = shared_in(false, Some("Work")).await;
    a.create_folder("Broken", false).await;
    let inside = a.write("Inside", Some("Broken")).await;
    let moved = a.write("Moved", None).await;
    a.sync().await;
    b.sync().await;
    // B hat sie dorthin verschoben und bearbeitet, davon weiß A noch nichts.
    b.move_to(&moved, Some("Broken")).await;
    b.edit(&moved, "from b").await;
    b.sync().await;
    for id in [&elsewhere, &inside, &moved] {
        a.purge(id).await;
    }
    server.fail("PROPFIND /notes/Broken/", 403);
    a.sync().await;

    assert!(copies_of(&server, &elsewhere).is_empty(), "held back");
    assert!(recorded(&server, &elsewhere));
    let waiting = crate::sync_queue::purged(a.app.handle());
    assert_eq!(waiting, [inside.clone(), moved.clone()].into());
    for id in [&inside, &moved] {
        assert_eq!(copies_of(&server, id).len(), 1);
        assert!(!recorded(&server, id));
    }

    server.recover();
    assert_spared(&server, &a, &b, &moved, "from b", "after recovery").await;
    assert!(copies_of(&server, &inside).is_empty() && b.find(&inside).is_none());
    assert!(b.find(&elsewhere).is_none());
}

/// Beim Nachsehen scheitert das Listing, beim Herunterladen klappt es wieder: Die fremde Fassung gilt
/// deshalb noch nicht als gesehen.
#[tokio::test]
async fn a_waiting_purge_does_not_take_the_download_for_seen() {
    for encrypted in [false, true] {
        let (server, a, b, id) = shared_in(encrypted, Some("Work")).await;
        b.edit(&id, "from b").await;
        b.sync().await;
        a.purge(&id).await;
        let (root, dir) = match encrypted {
            true => ("/notes-e2ee/", "/notes-e2ee/"),
            false => ("/notes/", "/notes/Work/"),
        };
        let (listing, folders) = (format!("PROPFIND {dir}"), format!("GET {root}folders.json"));
        let fail_once: Hook = Box::new({
            let listing = listing.clone();
            move |dav| {
                dav.forced.insert(listing, 500);
                let works_again: Hook = Box::new(|dav| dav.forced.clear());
                dav.during.insert(folders, works_again);
            }
        });
        server.dav().during.insert(listing, fail_once);
        a.sync().await;
        assert!(server.dav().during.is_empty());
        let case = format!("encrypted: {encrypted}");
        assert_spared(&server, &a, &b, &id, "from b", &case).await;
    }
}

/// Die Datei ist schon weg, nur die Löschliste fehlt noch. Inzwischen hat B seine Bearbeitung hochgeladen.
#[tokio::test]
async fn repeating_a_purge_spares_what_arrived_in_between() {
    for encrypted in [false, true] {
        let (server, a, b, id) = shared_in(encrypted, None).await;
        b.edit(&id, "from b").await;
        a.purge(&id).await;
        let ledger = if encrypted { LEDGER } else { LEDGER_PLAIN };
        server.fail(&format!("PUT {ledger}"), 500);
        a.sync().await;
        assert!(copies_of(&server, &id).is_empty());
        b.sync().await;
        server.recover();
        let case = format!("encrypted: {encrypted}");
        assert_spared(&server, &a, &b, &id, "from b", &case).await;
    }
}

/// Endgültig gelöscht, während ein Sync läuft. Was A bis dahin nicht hatte, bleibt, alles andere geht.
#[tokio::test]
async fn purging_during_any_request_of_a_sync_decides_the_same() {
    for (encrypted, b_edits) in [(false, true), (true, true), (false, false), (true, false)] {
        for n in 0.. {
            let case = format!("at {n}, encrypted: {encrypted}, b edits: {b_edits}");
            let (server, a, b, id) = shared_in(encrypted, None).await;
            let first = a.write("First", None).await;
            a.sync().await;
            b.sync().await;
            if b_edits {
                // „First" ist schon gelöscht: So läuft das Nachsehen, während der zweite Auftrag kommt.
                b.edit(&first, "from b").await;
                b.edit(&id, "from b").await;
                b.sync().await;
                a.purge(&first).await;
            } else {
                a.edit(&id, "from a").await;
            }
            let seen = Arc::new(Mutex::new(None));
            let (app, note, text) = (a.handle(), id.clone(), seen.clone());
            server.after_requests(n, move |_| {
                let mine = local_store::get_note(&app, &note).unwrap();
                *text.lock().unwrap() = Some(mine.content);
                at_once(crate::delete_note_permanent(note, app));
            });
            a.sync().await;
            let Some(seen) = seen.lock().unwrap().take() else {
                assert!(n > 5, "{case}");
                break;
            };
            if b_edits && seen != "from b" {
                assert_spared(&server, &a, &b, &id, "from b", &case).await;
            } else {
                assert_gone(&server, &a, &b, &id, &case).await;
            }
            if b_edits {
                assert_spared(&server, &a, &b, &first, "from b", &case).await;
            }
        }
    }
}

/// „Take along" zu einer neuen Adresse, hinter der derselbe Ordner liegt.
#[tokio::test]
async fn a_purge_from_before_a_change_of_target_spares_an_unseen_edit() {
    for (encrypted, b_edits) in [(false, true), (true, true), (false, false), (true, false)] {
        let case = format!("encrypted: {encrypted}, b edits: {b_edits}");
        let (server, a, b, id) = shared_in(encrypted, None).await;
        if b_edits {
            b.edit(&id, "from b").await;
            b.sync().await;
        }
        a.purge(&id).await;
        crate::migrate_to_new_target(a.handle()).await.unwrap();
        if b_edits {
            assert_spared(&server, &a, &b, &id, "from b", &case).await;
        } else {
            assert_gone(&server, &a, &b, &id, &case).await;
        }
    }
}

/// Zwischen Löschen und dem nächsten Sync ist die Verschlüsselung an- oder ausgegangen.
#[tokio::test]
async fn a_purge_from_before_a_change_of_encryption_spares_an_unseen_edit() {
    for (turned_on, phone_edits) in [(true, true), (true, false), (false, true), (false, false)] {
        let case = format!("turned on: {turned_on}, phone edits: {phone_edits}");
        let (server, desktop, phone, id) = if turned_on {
            let (server, desktop, _b, id) = shared_in(false, None).await;
            let phone = phone_encrypts(&server).await;
            (server, desktop, phone, id)
        } else {
            joined_desktop().await
        };
        // Ein leerer Server gälte als Fehler.
        phone.write("Phone", None).await;
        phone.sync().await;
        if phone_edits {
            phone.edit(&id, "from the phone").await;
            phone.sync().await;
        }
        desktop.purge(&id).await;
        let phone = if turned_on {
            desktop.join(PASSPHRASE).await.unwrap();
            phone
        } else {
            phone_decrypts(&server, &phone);
            desktop.leave().await.unwrap();
            Device::connected_to(&server).await
        };
        for device in [&desktop, &phone, &desktop] {
            device.sync().await;
        }
        let mut copies = copies_of(&server, &id);
        // Beim Einschalten bleibt der Klartext liegen, wie er war.
        let old = if turned_on { "/notes/" } else { "/notes-e2ee/" };
        copies.retain(|path, _| !path.starts_with(old));
        assert_eq!(copies.len(), usize::from(phone_edits), "{case}");
        for device in [&desktop, &phone] {
            let text = device.find(&id).map(|n| n.content);
            let expected = phone_edits.then_some("from the phone");
            assert_eq!(text.as_deref(), expected, "{case}");
        }
    }
}

/// Der alte Klartext geht nach dem Zurück auf Klartext weg, aber nur die Fassung, die `leave` gesehen hat.
#[tokio::test]
async fn plaintext_written_right_after_leaving_is_spared() {
    let (server, desktop, _b, id) = shared_note(None).await;
    desktop.write("Other", None).await;
    desktop.sync().await;
    let phone = phone_encrypts(&server).await;
    desktop.join(PASSPHRASE).await.unwrap();
    desktop.edit(&id, "edited, encrypted").await;
    desktop.sync().await;
    phone.sync().await;
    phone.purge(&id).await;
    phone.sync().await;
    server.dav().files.remove(MARKER);
    desktop.leave().await.unwrap();

    let path = format!("/notes/{id}.json");
    let mut note = server.note_at(&path);
    note.content = "old client".to_string();
    note.updated_at = chrono::Utc::now().timestamp_millis();
    let body = serde_json::to_vec(&note).unwrap();
    server.dav().put(&path, body);
    for _ in 0..2 {
        desktop.sync().await;
    }
    assert_eq!(server.note_at(&path).content, "old client");
    assert_eq!(desktop.get(&id).content, "old client");
}

/// „Remove copies" löscht nur die Datei auf dem Server. Wer sie zuletzt bearbeitet hat, behält den Text im
/// Papierkorb, deshalb hält hier nichts das Löschen auf.
#[tokio::test]
async fn taking_a_folder_off_the_server_leaves_an_unseen_edit_in_the_trash() {
    for encrypted in [false, true] {
        let (server, a, b, id) = shared_in(encrypted, Some("Work")).await;
        b.write("Other", None).await;
        b.edit(&id, "from b").await;
        b.sync().await;
        let folder = "Work".to_string();
        let remove = crate::set_folder_local_only(folder, true, true, a.handle());
        remove.await.unwrap();
        a.sync().await;
        b.sync().await;
        assert!(copies_of(&server, &id).is_empty());
        assert!(!recorded(&server, &id));
        assert_eq!(a.get(&id).content, "Note text");
        assert!(a.get(&id).trashed_at.is_none());
        assert_eq!(b.get(&id).content, "from b");
        assert!(b.get(&id).trashed_at.is_some());
    }
}

/// Vor dem Sync wieder herausgeholt: Dann lebt die Notiz weiter, und der Auftrag darf die fremde
/// Bearbeitung nicht mehr mitnehmen.
#[tokio::test]
async fn a_note_taken_out_of_a_removed_folder_again_loses_no_edit() {
    for encrypted in [false, true] {
        for way in ["moved", "folder deleted"] {
            let case = format!("{way}, encrypted: {encrypted}");
            let (server, a, b, id) = shared_in(encrypted, Some("Work")).await;
            b.edit(&id, "from b").await;
            b.sync().await;
            let folder = "Work".to_string();
            let remove = crate::set_folder_local_only(folder, true, true, a.handle());
            remove.await.unwrap();
            match way {
                "moved" => a.move_to(&id, None).await,
                _ => a.delete_folder("Work", true).await,
            }
            for device in [&a, &b, &a, &b] {
                device.sync().await;
            }
            assert_eq!(a.get(&id).sync_status, SyncStatus::Conflict, "{case}");
            assert_eq!(b.get(&id).content, "from b", "{case}");
            assert!(b.get(&id).trashed_at.is_none(), "{case}");
            a.resolve(&id, "use_server").await.unwrap();
            assert_eq!(a.get(&id).content, "from b", "{case}");
            assert!(!recorded(&server, &id), "{case}");
        }
    }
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
        let upload = a
            .client
            .put_asset(IMAGE, b"pixels", "image/png", None)
            .await;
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

/// Nur der Anspruch. Was danach kommt, prüft der nächste Abschnitt ([`go_on`]).
async fn resume(device: &Device, replace_leftover: bool) -> Outcome {
    let app = device.app.handle();
    match e2ee_migration::load(app)? {
        Some(job) => e2ee_migration::claim(app, job, replace_leftover)
            .await
            .map(drop),
        None => Ok(()),
    }
}

async fn cancel(device: &Device, delete_unproven: bool) -> Outcome {
    e2ee_migration::cancel(device.app.handle(), delete_unproven).await
}

const NOTHING: Confirmed = Confirmed {
    replace_leftover: false,
    skip_missing_images: false,
    delete_unproven: false,
    only_here: false,
};
const REPLACE: Confirmed = Confirmed {
    replace_leftover: true,
    ..NOTHING
};
const ONLY_HERE: Confirmed = Confirmed {
    only_here: true,
    ..NOTHING
};

/// „Cancel" in der App: die Rückfrage, falls es eine gibt.
async fn cancel_in_app(
    device: &Device,
    confirmed: Confirmed,
) -> crate::error::Result<Option<&'static str>> {
    let question = crate::cancel_encryption(confirmed, device.handle()).await?;
    Ok(question.map(|q| q.ask))
}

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

/// Eine Anleitung mit `![](.assets/x.jpg)` als Beispiel vermisst kein Bild.
#[tokio::test]
async fn an_image_link_in_code_is_not_a_missing_image() {
    let (_server, a, id) = plain_desktop().await;
    let example = "Type `1. ![](.assets/x.jpg)`:\n```\n![](.assets/y.jpg)\n```";
    a.edit(&id, example).await;
    a.sync().await;
    let check = || e2ee_migration::check(&a.client, a.app.handle(), Confirmed::default());
    check().await.unwrap();

    a.edit(&id, &format!("{example}\n![x](.assets/{IMAGE})"))
        .await;
    a.sync().await;
    let error = check().await.unwrap_err();
    assert!(matches!(error, AppError::E2eeImagesMissing(_)), "{error}");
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

// ── Verschlüsselung einschalten: Kopieren, Prüfen, Abschluss ────────────────

/// Bilder: nur auf dem Desktop, nur auf dem Server, in einem nur lokalen Ordner.
const IMAGE_HERE: &str = "here.png";
const IMAGE_THERE: &str = "there.png";
const IMAGE_PRIVATE: &str = "private.png";

/// Desktop vor dem Einschalten und ein Handy, das alles schon kennt. Darin liegt jeder Sonderfall einmal,
/// `ids` findet ihn über den Titel.
struct World {
    server: Server,
    desktop: Device,
    phone: Device,
    ids: HashMap<&'static str, String>,
}

impl World {
    async fn new() -> Self {
        Self::on(Server::start().await).await
    }

    async fn on(server: Server) -> Self {
        let desktop = Device::connected_to(&server).await;
        let phone = Device::connected_to(&server).await;
        desktop.create_folder("Work", false).await;
        desktop.create_folder("Private", false).await;
        let mut ids = HashMap::new();
        let notes = [
            ("Plain", None),
            ("Other", None),
            ("Work", Some("Work")),
            ("Trashed", None),
            ("Archived", None),
            ("Purged", None),
            ("Typed", None),
            ("Phone types", None),
            ("Image there", None),
            ("Kept", Some("Private")),
        ];
        for (title, folder) in notes {
            ids.insert(title, desktop.write(title, folder).await);
        }
        let app = desktop.app.handle();
        assets::save_asset(app, IMAGE_THERE, b"pixels there").unwrap();
        let image = format!("![](.assets/{IMAGE_THERE})");
        desktop.edit(&ids["Image there"], &image).await;
        let mut list = Note::new_checklist("List".to_string(), "dev".to_string());
        list.checklist_items = Some(vec![ChecklistItem::new("Milk".to_string(), 0)]);
        ids.insert("List", list.id.clone());
        crate::save_note(list, desktop.handle()).await.unwrap();
        desktop.trash(&ids["Trashed"]).await;
        let mut archived = desktop.get(&ids["Archived"]);
        archived.archived_at = Some(1_770_000_000_000);
        local_store::mark_dirty(app, &mut archived);
        local_store::put_note(app, &archived);
        desktop.sync().await;
        phone.sync().await;
        desktop.purge(&ids["Purged"]).await;
        desktop.sync().await;
        phone.sync().await;
        assets::delete_local(app, IMAGE_THERE);

        // Ab hier weiß nur der Desktop davon. Die Kopie von „Kept“ bleibt auf dem Server.
        desktop.set_folder_local_only("Private", true).await;
        assets::save_asset(app, IMAGE_PRIVATE, b"secret pixels").unwrap();
        let secret = format!("secret ![](.assets/{IMAGE_PRIVATE})");
        desktop.edit(&ids["Kept"], &secret).await;
        ids.insert("Secret", desktop.write("Secret", Some("Private")).await);
        assets::save_asset(app, IMAGE_HERE, b"pixels here").unwrap();
        let image = format!("typed ![](.assets/{IMAGE_HERE})");
        desktop.edit(&ids["Typed"], &image).await;
        ids.insert("New", desktop.write("New", Some("Work")).await);
        let mut gone = Note::new("Gone elsewhere".to_string(), "dev".to_string());
        gone.sync_status = SyncStatus::DeletedOnServer;
        ids.insert("Gone elsewhere", gone.id.clone());
        local_store::put_note(app, &gone);
        // Eine Änderung, die das Handy nicht mehr loswird, bevor es angehalten wird.
        phone.edit(&ids["Phone types"], "typed on the phone").await;

        desktop.save_target(&server);
        phone.save_target(&server);
        server.dav().requests.clear();
        let world = Self {
            server,
            desktop,
            phone,
            ids,
        };
        everything_kept(&world, "before");
        world
    }

    fn base(&self) -> Base {
        let dav = self.server.dav();
        Base {
            files: dav.files.clone(),
            dirs: dav.dirs.clone(),
            etag_counter: dav.etag_counter,
            no_etags: dav.no_etags,
            desktop: self.desktop.dir.clone(),
            phone: self.phone.dir.clone(),
            ids: self.ids.clone(),
        }
    }

    fn id(&self, title: &str) -> &str {
        &self.ids[title]
    }
}

/// Vorlage für beliebig viele gleiche [`World`], auch auf anderen Threads. Die Datenordner gehören der
/// ersten, sie muss so lange leben.
struct Base {
    files: BTreeMap<String, (Vec<u8>, String)>,
    dirs: BTreeSet<String>,
    etag_counter: u32,
    no_etags: bool,
    desktop: PathBuf,
    phone: PathBuf,
    ids: HashMap<&'static str, String>,
}

impl Base {
    async fn world(&self) -> World {
        let server = Server::start().await;
        {
            let mut dav = server.dav();
            dav.files = self.files.clone();
            dav.dirs = self.dirs.clone();
            dav.etag_counter = self.etag_counter;
            dav.no_etags = self.no_etags;
        }
        World {
            desktop: Device::copy_of(&self.desktop, &server),
            phone: Device::copy_of(&self.phone, &server),
            server,
            ids: self.ids.clone(),
        }
    }

    /// Führt `case` für jeden Fall aus, verteilt auf mehrere Threads.
    fn for_each<T: Sync>(&self, cases: &[T], case: impl AsyncFn(World, &T) + Sync) {
        let next = std::sync::atomic::AtomicUsize::new(0);
        let threads = std::thread::available_parallelism().map_or(1, |n| n.get());
        std::thread::scope(|scope| {
            for _ in 0..threads {
                scope.spawn(|| {
                    let mut runtime = tokio::runtime::Builder::new_current_thread();
                    let runtime = runtime.enable_all().build().unwrap();
                    loop {
                        let i = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                        let Some(this) = cases.get(i) else { break };
                        runtime.block_on(async { case(self.world().await, this).await });
                    }
                });
            }
        });
    }

    /// Anfragen vom Anspruch bis zum Abschluss, wenn nichts dazwischenkommt.
    async fn requests(&self) -> Vec<String> {
        let world = self.world().await;
        turn_on(&world.desktop).await.unwrap();
        let requests = world.server.dav().requests.clone();
        requests
    }
}

impl Device {
    async fn trash(&self, id: &str) {
        tick();
        let done = crate::delete_note(id.to_string(), self.handle()).await;
        done.unwrap();
    }

    async fn purge(&self, id: &str) {
        let done = crate::delete_note_permanent(id.to_string(), self.handle()).await;
        done.unwrap();
    }
}

/// Der ganze Auftrag am Stück, ohne die langsame Schlüsselableitung.
async fn turn_on(device: &Device) -> Outcome {
    e2ee_migration::begin(device.app.handle(), new_job(device), false).await?;
    go_on(device).await
}

async fn go_on(device: &Device) -> Outcome {
    e2ee_migration::resume(device.app.handle(), false).await
}

/// Nach einem Fehler: Neustart, und die Verbindung ist wieder da. Eine Rückfrage zum alten Ordner bejaht
/// der Nutzer.
async fn restart_and_go_on(world: &mut World) {
    world.server.recover();
    world.desktop = world.desktop.restarted(&world.server);
    let mut result = go_on(&world.desktop).await;
    if matches!(result, Err(AppError::E2eeLeftover)) {
        result = e2ee_migration::resume(world.desktop.app.handle(), true).await;
    }
    result.unwrap();
}

/// Beitritt des Handys wie mit Passphrase, ohne die langsame Schlüsselableitung.
async fn phone_joins(phone: &Device) -> Outcome {
    let key = vector_marker().1;
    let ledger = phone.client.with_key(key.clone());
    let ledger = ledger.read_deletions_strict().await?;
    let ledger = ledger.ok_or(AppError::E2eeNotReady)?;
    e2ee::enter_own(
        &phone.client,
        phone.app.handle(),
        &key,
        ledger,
        HashMap::new(),
    )
    .await
}

/// Der verschlüsselte Ordner im Klartext, je Pfad. `None`: nicht zu entschlüsseln.
fn decrypted(server: &Server) -> BTreeMap<String, Option<Vec<u8>>> {
    let key = vector_marker().1;
    let dav = server.dav();
    let files = dav.files.iter().filter_map(|(path, (body, _))| {
        let (dir, name) = path.rsplit_once('/').unwrap();
        let context = match (dir, name) {
            ("/notes-e2ee-assets", name) => crypto::asset_context(name),
            ("/notes-e2ee", "folders.json") => crypto::FOLDERS.to_string(),
            ("/notes-e2ee", "deletions.json") => crypto::DELETIONS.to_string(),
            ("/notes-e2ee", "e2ee.json") => return None,
            ("/notes-e2ee", name) => crypto::note_context(name.trim_end_matches(".json")),
            _ => return None,
        };
        Some((path.clone(), crypto::open(&key, &context, body).ok()))
    });
    files.collect()
}

/// Notiz im verschlüsselten Ordner.
fn encrypted_note(server: &Server, id: &str) -> Option<Note> {
    let body = decrypted(server).remove(&format!("/notes-e2ee/{id}.json"))?;
    Some(serde_json::from_slice(&body.expect("not decryptable")).unwrap())
}

/// Titel und Text je Datei im verschlüsselten Ordner.
fn texts(server: &Server) -> BTreeMap<String, (String, String)> {
    let mut files = decrypted(server);
    files.retain(|path, _| is_note_path(path));
    let text = |body: Option<Vec<u8>>| {
        let note: Note = serde_json::from_slice(&body.expect("not decryptable")).unwrap();
        (note.title, note.content)
    };
    files
        .into_iter()
        .map(|(path, body)| (path, text(body)))
        .collect()
}

/// Alles im Klartext-Layout, samt Bildern.
fn plain_files(server: &Server) -> BTreeMap<String, Vec<u8>> {
    let mut files = server.contents().1;
    files.retain(|path, _| !path.starts_with("/notes-e2ee"));
    files
}

/// Notizen, die alle Geräte teilen, so wie sie auf dem Server stünden.
fn shared_state(device: &Device) -> BTreeMap<String, serde_json::Value> {
    let app = device.app.handle();
    let mut notes = local_store::list_notes(app);
    notes.retain(|n| n.sync_status != SyncStatus::DeletedOnServer);
    let shared = notes.into_iter().map(|n| {
        assert_eq!(n.sync_status, SyncStatus::Synced, "{}", n.title);
        (n.id.clone(), serde_json::to_value(n).unwrap())
    });
    shared.collect()
}

/// Notizen in nur lokalen Ordnern und auf dem Server gelöschte.
fn own_state(device: &Device) -> Vec<Note> {
    let app = device.app.handle();
    let mut notes = local_store::list_notes(app);
    notes.retain(|n| {
        n.sync_status == SyncStatus::DeletedOnServer
            || local_store::is_local_only(app, n.folder_name.as_deref())
    });
    notes.sort_by(|a, b| a.id.cmp(&b.id));
    notes
}

/// Der neue Ordner ist fertig, wenn die Löschliste da ist: alles lesbar, nichts Privates darin.
fn check_target(world: &World, context: &str) {
    let files = decrypted(&world.server);
    if !files.contains_key(LEDGER) {
        return;
    }
    // Sie selbst darf halb angekommen sein, dann lässt sie auch niemanden hinein.
    for (path, content) in files.iter().filter(|(path, _)| *path != LEDGER) {
        assert!(content.is_some(), "{context}: {path} is not readable");
    }
    let notes = [
        "Plain", "Other", "Work", "Trashed", "Archived", "Typed", "New",
    ];
    let more = ["Phone types", "Image there", "List", "Kept"];
    for title in notes.into_iter().chain(more) {
        let path = format!("/notes-e2ee/{}.json", world.id(title));
        assert!(files.contains_key(&path), "{context}: {title} is missing");
    }
    for (path, content) in files.iter().filter(|(path, _)| is_note_path(path)) {
        let note: Note = serde_json::from_slice(content.as_ref().unwrap()).unwrap();
        assert_eq!(note.sync_status, SyncStatus::Synced, "{context}: {path}");
    }
    for title in ["Purged", "Gone elsewhere", "Secret"] {
        let path = format!("/notes-e2ee/{}.json", world.id(title));
        assert!(!files.contains_key(&path), "{context}: {title} was copied");
    }
    for name in [IMAGE_HERE, IMAGE_THERE] {
        let path = format!("/notes-e2ee-assets/{name}");
        assert!(files.contains_key(&path), "{context}: {name} is missing");
    }
    assert!(files.contains_key("/notes-e2ee/folders.json"), "{context}");
    nothing_private(world, context);
}

/// Aus dem nur lokalen Ordner steht nichts auf dem Server, auch nicht verschlüsselt.
fn nothing_private(world: &World, context: &str) {
    for (path, content) in decrypted(&world.server) {
        let text = String::from_utf8_lossy(&content.unwrap_or_default()).into_owned();
        assert!(!text.to_lowercase().contains("secret"), "{context}: {path}");
        assert!(!path.contains(IMAGE_PRIVATE), "{context}: {path}");
        assert!(!text.contains(IMAGE_PRIVATE), "{context}: {path}");
    }
}

/// Das Handy darf erst mit der Löschliste hinein und schreibt vorher nichts.
async fn phone_waits(world: &World, context: &str) {
    let ready = matches!(decrypted(&world.server).get(LEDGER), Some(Some(_)));
    let marker = world.server.dav().files.contains_key(MARKER);
    world.server.take_changes();
    if marker {
        let locked = world.phone.sync().await.gate_error;
        assert!(matches!(locked, Some(AppError::E2eeBlocked)), "{context}");
    }
    if !ready {
        let early = phone_joins(&world.phone).await;
        let refused = matches!(early, Err(AppError::E2eeNotReady | AppError::Crypto(_)));
        assert!(refused, "{context}: {early:?}");
    }
    assert_eq!(world.server.take_changes(), [""; 0], "{context}");
}

/// Nach dem Abschluss: Beide Geräte syncen, dann haben sie denselben Stand.
async fn both_agree(world: &World, context: &str) {
    let (desktop, phone) = (&world.desktop, &world.phone);
    assert!(phase(desktop).is_none(), "{context}");
    assert!(!job_file(desktop).with_extension("tmp").exists());
    assert!(desktop.sync().await.gate_error.is_none(), "{context}");
    phone_joins(phone).await.unwrap();
    same_notes(world, context).await;
    nothing_private(world, context);
}

/// Das Handy war schon dabei oder ist es wieder.
async fn same_notes(world: &World, context: &str) {
    let (desktop, phone) = (&world.desktop, &world.phone);
    for device in [phone, desktop, phone] {
        let summary = device.sync().await;
        assert!(summary.gate_error.is_none(), "{context}");
        assert_eq!(conflicts(device), [""; 0], "{context}");
    }
    // Was nur hier bleibt, kennt das Handy nicht, bis auf die alte Kopie von „Kept“.
    let private: Vec<String> = own_state(desktop).into_iter().map(|n| n.id).collect();
    let mut here = local_store::list_notes(desktop.app.handle());
    here.retain(|n| !private.contains(&n.id));
    let mut here: Vec<_> = here
        .iter()
        .map(|n| serde_json::to_value(n).unwrap())
        .collect();
    let mut there = shared_state(phone);
    there.retain(|id, _| !private.contains(id));
    here.sort_by_key(|n| n["id"].as_str().unwrap().to_string());
    let there: Vec<_> = there.into_values().collect();
    assert_eq!(here, there, "{context}");
}

/// Was [`World::new`] hinterlassen hat, ist nach dem Wechsel noch genauso da.
fn everything_kept(world: &World, context: &str) {
    let get = |title: &str| world.desktop.get(world.id(title));
    for title in [
        "Plain", "Other", "Work", "Archived", "List", "New", "Kept", "Secret",
    ] {
        assert_eq!(get(title).title, title, "{context}");
        assert!(get(title).trashed_at.is_none(), "{context}: {title}");
    }
    assert!(get("Trashed").trashed_at.is_some(), "{context}");
    assert!(get("Archived").archived_at.is_some(), "{context}");
    assert_eq!(
        get("Work").folder_name.as_deref(),
        Some("Work"),
        "{context}"
    );
    assert_eq!(get("New").folder_name.as_deref(), Some("Work"), "{context}");
    assert!(get("Typed").content.starts_with("typed"), "{context}");
    assert!(get("Kept").content.starts_with("secret"), "{context}");
    let list = get("List").checklist_items.unwrap();
    assert_eq!(list[0].text, "Milk", "{context}");
    let gone = get("Gone elsewhere").sync_status;
    assert_eq!(gone, SyncStatus::DeletedOnServer, "{context}");
    assert!(
        world.desktop.find(world.id("Purged")).is_none(),
        "{context}"
    );
}

#[tokio::test]
async fn turning_on_copies_everything_and_changes_nothing_before_the_end() {
    let world = World::new().await;
    let (server, desktop) = (&world.server, &world.desktop);
    let (own, plain) = (own_state(desktop), plain_files(server));

    // Bis zur Löschliste bleibt hier alles, wie es ist, und sie ist das Letzte, was geschrieben wird.
    let dir = desktop.dir.clone();
    let local = std::fs::read(dir.join("local.json")).unwrap();
    let publish: Hook = Box::new(move |_| {
        assert_eq!(std::fs::read(dir.join("local.json")).unwrap(), local);
        assert!(!dir.join("e2ee_key.json").exists());
        let job = std::fs::read_to_string(dir.join("e2ee_migration.json")).unwrap();
        assert!(job.contains("PUBLISH"), "cancelling could not tell");
    });
    let put_ledger = format!("PUT {LEDGER}");
    server.dav().during.insert(put_ledger.clone(), publish);
    turn_on(desktop).await.unwrap();

    let changes = server.take_changes();
    let copied = [CLAIM, PUT_MARKER, "MKCOL /notes-e2ee-assets/"];
    assert_eq!(changes[..3], copied);
    let part = |r: &String| match r {
        r if r.contains("-assets/") => 0,
        r if r.contains("folders.json") => 2,
        r if *r == put_ledger => 3,
        _ => 1,
    };
    assert!(changes[3..].iter().map(part).is_sorted(), "{changes:?}");
    assert_eq!(changes.last(), Some(&put_ledger));
    check_target(&world, "finished");
    assert_eq!(own_state(desktop), own);

    // Alles, was der Desktop schon hatte, steht mit im neuen Ordner. Der erste Sync lädt nichts nach.
    desktop.sync().await;
    assert_eq!(server.take_writes(), [""; 0]);
    world.phone.join(PASSPHRASE).await.unwrap();
    for device in [&world.phone, desktop, &world.phone] {
        assert!(device.sync().await.gate_error.is_none());
        assert_eq!(conflicts(device), [""; 0]);
    }
    everything_kept(&world, "finished");
    let phone_typed = desktop.get(world.id("Phone types")).content;
    assert_eq!(phone_typed, "typed on the phone");
    assert_eq!(plain_files(server), plain);
}

#[tokio::test]
async fn turning_on_with_a_passphrase_lets_the_next_device_in_with_the_code() {
    let (server, a, id) = plain_desktop().await;
    start_with(&a, Confirmed::default()).await.unwrap();
    go_on(&a).await.unwrap();
    assert!(!job_file(&a).exists());
    let b = Device::offline(&server);
    b.join(RECOVERY_CODE).await.unwrap();
    b.sync().await;
    assert_eq!(b.get(&id).title, "Note");
    // Ohne Auftrag gibt es nichts fortzusetzen.
    server.dav().requests.clear();
    go_on(&a).await.unwrap();
    assert_eq!(server.dav().requests, [""; 0]);
}

/// Was an einer Stelle schiefgeht.
#[derive(Clone, Copy, Debug)]
enum Fault {
    Cut(Cut),
    /// Ab hier ist der Datenträger voll: Diese Datei lässt sich nicht mehr speichern.
    Full(&'static str),
}

impl Fault {
    /// Nach `n` Anfragen, bevor die nächste wirkt.
    fn arm(self, world: &World, n: usize) {
        let dir = world.desktop.dir.clone();
        world.server.after_requests(n, move |dav| match self {
            Fault::Cut(cut) => dav.cut = Some(cut),
            Fault::Full(file) => std::fs::create_dir(dir.join(file)).unwrap(),
        });
    }
}

const CUTS: [Fault; 3] = [
    Fault::Cut(Cut::Before),
    Fault::Cut(Cut::After),
    Fault::Cut(Cut::Half),
];

#[tokio::test]
async fn an_abort_at_any_request_loses_nothing() {
    let first = World::new().await;
    let base = first.base();
    let requests = base.requests().await;
    let total = requests.len();
    // Der Auftrag wird unterwegs oft gespeichert, die übrigen Dateien erst beim Abschluss.
    let faults = CUTS.into_iter().chain([Fault::Full("e2ee_migration.tmp")]);
    // Halb ankommen kann nur ein PUT.
    let is_put = |n: usize| requests.get(n).is_some_and(|r| r.starts_with("PUT"));
    let every_n = |fault| {
        let sensible = move |n: &usize| !matches!(fault, Fault::Cut(Cut::Half)) || is_put(*n);
        (0..=total).filter(sensible).map(move |n| (n, fault))
    };
    let mut cases: Vec<(usize, Fault)> = faults.flat_map(every_n).collect();
    let at_the_end = ["local.tmp", "sync_state.tmp", "e2ee_key.tmp"];
    cases.extend(at_the_end.map(|file| (0, Fault::Full(file))));
    base.for_each(&cases, async |mut world, &(n, fault)| {
        let context = format!("{fault:?} at {n} of {total}");
        let own = own_state(&world.desktop);
        let plain = plain_files(&world.server);
        fault.arm(&world, n);
        let result = turn_on(&world.desktop).await;
        match fault {
            Fault::Cut(_) => assert_eq!(result.is_ok(), n == total, "{context}: {result:?}"),
            // Auch danach gespeichert wird nur, was noch kommt.
            Fault::Full(_) => {
                let expected = matches!(result, Ok(()) | Err(AppError::StorageError(_)));
                assert!(expected, "{context}: {result:?}");
            }
        }
        assert_eq!(plain_files(&world.server), plain, "{context}");
        check_target(&world, &context);
        world.server.recover();
        phone_waits(&world, &context).await;
        // Kam gar kein Auftrag zustande, ist auch nichts passiert, und der Nutzer beginnt von vorn.
        restart_and_go_on(&mut world).await;
        if no_job_left(&world.desktop) {
            turn_on(&world.desktop).await.unwrap();
        }

        assert_eq!(plain_files(&world.server), plain, "{context}");
        assert!(world.server.dav().files.contains_key(LEDGER), "{context}");
        check_target(&world, &context);
        assert_eq!(own_state(&world.desktop), own, "{context}");
        both_agree(&world, &context).await;
        everything_kept(&world, &context);
        assert_eq!(plain_files(&world.server), plain, "{context}");
    });
}

/// Führt einen Befehl, der nur lokal arbeitet, mitten in einer Anfrage aus.
fn at_once<T>(command: impl std::future::Future<Output = crate::error::Result<T>>) -> T {
    let mut context = std::task::Context::from_waker(std::task::Waker::noop());
    match std::pin::pin!(command).poll(&mut context) {
        std::task::Poll::Ready(result) => result.unwrap(),
        std::task::Poll::Pending => panic!("the command waits for something"),
    }
}

/// Der Nutzer arbeitet weiter: tippen, löschen, wiederherstellen, verschieben, umbenennen, neu anlegen.
fn keep_working(app: &AppHandle<MockRuntime>, ids: &HashMap<&'static str, String>) {
    let edit = |title: &str, content: &str| {
        let mut note = local_store::get_note(app, &ids[title]).unwrap();
        note.content = content.to_string();
        at_once(crate::save_note(note, app.clone()));
    };
    let move_to = |title: &str, folder: Option<&str>| {
        let folder = folder.map(str::to_string);
        at_once(crate::move_notes(
            vec![ids[title].clone()],
            folder,
            app.clone(),
        ));
    };
    let create = |name: &str| {
        let name = name.to_string();
        at_once(crate::create_folder(name, None, false, app.clone()));
    };
    tick();
    edit("Plain", "typed during");
    // Schon vor dem Auftrag geändert und nie hochgeladen (Gefahr 11).
    edit("Typed", "typed again");
    at_once(crate::delete_note(ids["Other"].clone(), app.clone()));
    at_once(crate::restore_note(ids["Trashed"].clone(), app.clone()));
    for title in ["Archived", "New"] {
        at_once(crate::delete_note_permanent(
            ids[title].clone(),
            app.clone(),
        ));
    }
    move_to("Work", None);
    create("Later");
    move_to("List", Some("Later"));
    move_to("Image there", Some("Private"));
    edit("Image there", "now secret");
    let mut late = Note::new("Late".to_string(), "dev".to_string());
    late.folder_name = Some("Work".to_string());
    at_once(crate::save_note(late, app.clone()));
    let (old, new) = ("Work".to_string(), "Job".to_string());
    at_once(crate::rename_folder(old, new, app.clone()));
}

#[tokio::test]
async fn working_on_during_any_request_is_kept() {
    let first = World::new().await;
    let base = first.base();
    let total = base.requests().await.len();
    // Danach läuft es weiter oder bricht an derselben Stelle ab.
    let cases = |stop| (0..total).map(move |n| (n, stop));
    let cases: Vec<(usize, bool)> = [false, true].into_iter().flat_map(cases).collect();
    base.for_each(&cases, async |mut world, &(n, stop)| {
        let context = format!("at {n} of {total}, stop: {stop}");
        let plain = plain_files(&world.server);
        let (app, ids) = (world.desktop.handle(), world.ids.clone());
        world.server.after_requests(n, move |dav| {
            keep_working(&app, &ids);
            dav.cut = stop.then_some(Cut::Before);
        });
        let result = turn_on(&world.desktop).await;
        assert_eq!(result.is_ok(), !stop, "{context}: {result:?}");
        if stop {
            restart_and_go_on(&mut world).await;
        }
        assert_eq!(plain_files(&world.server), plain, "{context}");
        both_agree(&world, &context).await;

        work_is_kept(&world, &context);
    });
}

/// Alles aus [`keep_working`] hat gegolten, auch auf dem Handy und dem Server.
fn work_is_kept(world: &World, context: &str) {
    let get = |title: &str| world.desktop.get(world.id(title));
    assert_eq!(get("Plain").content, "typed during", "{context}");
    assert_eq!(get("Typed").content, "typed again", "{context}");
    assert!(get("Other").trashed_at.is_some(), "{context}");
    assert!(get("Trashed").trashed_at.is_none(), "{context}");
    let encrypted = world.server.dav().files.contains_key(MARKER);
    let root = if encrypted { "/notes-e2ee/" } else { "/notes/" };
    for title in ["Archived", "New"] {
        assert!(world.desktop.find(world.id(title)).is_none(), "{context}");
        let mut files = world.server.notes().into_iter();
        let back = files.any(|p| p.starts_with(root) && p.contains(world.id(title)));
        assert!(!back, "{context}: {title} is back");
    }
    assert_eq!(get("Work").folder_name, None, "{context}");
    assert_eq!(
        get("List").folder_name.as_deref(),
        Some("Later"),
        "{context}"
    );
    let private = get("Image there");
    assert_eq!(private.folder_name.as_deref(), Some("Private"), "{context}");
    assert_eq!(private.content, "now secret", "{context}");
    let notes = local_store::list_notes(world.phone.app.handle());
    let late = notes.iter().find(|n| n.title == "Late").unwrap();
    assert_eq!(late.folder_name.as_deref(), Some("Job"), "{context}");
}

/// Ein Handy war beim Marker mitten im Sync und schreibt noch Klartext.
#[tokio::test]
async fn plaintext_written_after_the_marker_comes_along_or_joins_later() {
    for etags in [true, false] {
        let server = Server::start().await;
        server.dav().no_etags = !etags;
        let first = World::on(server).await;
        let base = first.base();
        let requests = base.requests().await;
        let total = requests.len();
        let marker = requests.iter().position(|r| r == PUT_MARKER).unwrap();
        // Später liest der Auftrag `/notes/` nicht mehr.
        let last_look = requests.iter().rposition(|r| r == "PROPFIND /notes/");
        let last_look = last_look.unwrap();

        // Derselbe Sync ohne Marker, davon nur das Ergebnis.
        let late = base.world().await;
        let phone = &late.phone;
        phone.edit(late.id("Plain"), "phone").await;
        phone.edit(late.id("Typed"), "phone too").await;
        phone.move_to(late.id("Other"), Some("Work")).await;
        phone.purge(late.id("List")).await;
        assets::save_asset(phone.app.handle(), IMAGE, b"phone pixels").unwrap();
        let new = phone.write("Phone new", None).await;
        phone.edit(&new, &format!("![](.assets/{IMAGE})")).await;
        phone.sync().await;
        let written = late.base();

        let cases: Vec<usize> = (marker + 1..total).collect();
        base.for_each(&cases, async |mut world, &n| {
            let context = format!("etags: {etags}, at {n} of {total}");
            world.phone = Device::copy_of(&written.phone, &world.server);
            let (files, dirs) = (written.files.clone(), written.dirs.clone());
            world.server.after_requests(n, move |dav| {
                dav.files.retain(|p, _| p.starts_with("/notes-e2ee"));
                dav.files.extend(files);
                dav.dirs.extend(dirs);
            });
            // Verschwindet eine Datei zwischen Auflisten und Lesen, geht es beim nächsten Versuch weiter.
            if turn_on(&world.desktop).await.is_err() {
                go_on(&world.desktop).await.unwrap();
            }
            let plain = plain_files(&late.server);
            assert_eq!(plain_files(&world.server), plain, "{context}");
            if n <= last_look {
                let note = encrypted_note(&world.server, &new);
                assert!(note.is_some(), "{context}: the new note is missing");
                let typed = encrypted_note(&world.server, world.id("Typed")).unwrap();
                assert_eq!(typed.content, "phone too", "{context}");
                let image = format!("/notes-e2ee-assets/{IMAGE}");
                assert!(decrypted(&world.server).contains_key(&image), "{context}");
            }

            let (desktop, phone) = (&world.desktop, &world.phone);
            desktop.sync().await;
            phone_joins(phone).await.unwrap();
            for device in [phone, desktop, phone, desktop] {
                assert!(device.sync().await.gate_error.is_none(), "{context}");
            }
            // Kam es noch mit, ist nur das ein Konflikt, woran beide getippt haben. Sonst fragt das Handy
            // bei allem nach, was dort jünger ist. Verloren geht nichts, und hier ist nichts zu entscheiden.
            let open = [conflicts(desktop), conflicts(phone)].concat();
            if n <= last_look {
                assert_eq!(open, ["Typed"], "{context}");
                assert_eq!(desktop.get(world.id("Plain")).content, "phone");
            } else {
                // Traf es mitten in den letzten Blick, kam ein Teil mit.
                let here = conflicts(desktop);
                assert!(here.is_empty() || here == ["Typed"], "{context}: {here:?}");
            }
            assert!(desktop.get(world.id("Typed")).content.starts_with("typed"));
            assert_eq!(phone.get(world.id("Typed")).content, "phone too");
            assert_eq!(phone.get(world.id("Plain")).content, "phone", "{context}");
            for device in [desktop, phone] {
                let folder = device.get(world.id("Other")).folder_name;
                assert_eq!(folder.as_deref(), Some("Work"), "{context}");
                assert_eq!(device.get(&new).title, "Phone new", "{context}");
                assert!(assets::is_cached(device.app.handle(), IMAGE), "{context}");
            }
        });
    }
}

#[tokio::test]
async fn a_server_without_etags_works_the_same() {
    let server = Server::start().await;
    server.dav().no_etags = true;
    let world = World::on(server).await;
    let plain = plain_files(&world.server);
    turn_on(&world.desktop).await.unwrap();
    check_target(&world, "no etags");
    both_agree(&world, "no etags").await;
    everything_kept(&world, "no etags");
    assert_eq!(plain_files(&world.server), plain);

    // Nach dem Marker schreibt ein Handy noch an derselben Notiz.
    let server = Server::start().await;
    server.dav().no_etags = true;
    let world = World::on(server).await;
    let id = world.id("Typed");
    let path = format!("/notes/{id}.json");
    let mut theirs = world.server.note_at(&path);
    theirs.content = "phone too".to_string();
    let body = serde_json::to_vec(&theirs).unwrap();
    world.server.dav().put(&path, body);
    turn_on(&world.desktop).await.unwrap();
    let copy = encrypted_note(&world.server, id).unwrap();
    assert_eq!(copy.content, "phone too");
    assert_eq!(conflicts(&world.desktop), ["Typed"]);
}

/// Der Server bestätigt, hat aber nur die Hälfte. Merkt es erst das Zurücklesen.
fn cut_in_half(dav: &mut Dav, path: &str) {
    let (body, _) = dav.files.get_mut(path).unwrap();
    body.truncate(body.len() / 2);
}

#[tokio::test]
async fn a_file_that_arrived_only_in_part_is_written_again() {
    let first = World::new().await;
    let base = first.base();
    let note = format!("/notes-e2ee/{}.json", first.id("Plain"));
    let image = format!("/notes-e2ee-assets/{IMAGE_THERE}");
    for path in [&note, &image, "/notes-e2ee/folders.json"] {
        let mut world = base.world().await;
        let half = path.to_string();
        let hook: Hook = Box::new(move |dav| cut_in_half(dav, &half));
        world
            .server
            .dav()
            .during
            .insert(format!("GET {path}"), hook);
        turn_on(&world.desktop).await.unwrap();
        let puts = world.server.take_writes();
        let put = format!("PUT {path}");
        assert_eq!(puts.iter().filter(|r| **r == put).count(), 2, "{path}");
        check_target(&world, path);

        // Bleibt es dabei, hört er nach drei Runden auf, und niemand darf hinein.
        world = base.world().await;
        for _ in 0..3 {
            let half = path.to_string();
            let get = format!("GET {path}");
            let again = world.server.dav().during.remove(&get);
            let hook: Hook = Box::new(move |dav| {
                cut_in_half(dav, &half);
                if let Some(again) = again {
                    dav.during.insert(get, again);
                }
            });
            world
                .server
                .dav()
                .during
                .insert(format!("GET {path}"), hook);
        }
        let result = turn_on(&world.desktop).await;
        assert!(matches!(result, Err(AppError::WebDav(_))), "{result:?}");
        assert!(phase(&world.desktop) == Some(Phase::Verify));
        assert!(!world.server.dav().files.contains_key(LEDGER));
        restart_and_go_on(&mut world).await;
        check_target(&world, path);
        both_agree(&world, path).await;
    }

    // Die Löschliste schreibt erst der nächste Versuch neu.
    let mut world = base.world().await;
    let hook: Hook = Box::new(move |dav| {
        let half: Hook = Box::new(|dav| cut_in_half(dav, LEDGER));
        dav.during.insert(format!("GET {LEDGER}"), half);
    });
    let put = format!("PUT {LEDGER}");
    world.server.dav().during.insert(put.clone(), hook);
    let result = turn_on(&world.desktop).await;
    assert!(matches!(result, Err(AppError::Crypto(_))), "{result:?}");
    assert!(!world.desktop.dir.join("e2ee_key.json").exists());
    phone_waits(&world, "half ledger").await;
    restart_and_go_on(&mut world).await;
    assert_eq!(world.server.take_writes(), [put]);
    check_target(&world, "half ledger");
    both_agree(&world, "half ledger").await;
}

/// Vor PUBLISH kann die Löschliste nur von einem anderen Gerät sein, das den Ordner schon benutzt.
#[tokio::test]
async fn a_broken_deletion_list_from_someone_else_is_not_overwritten() {
    let world = World::new().await;
    let begun = e2ee_migration::begin(world.desktop.app.handle(), new_job(&world.desktop), false);
    begun.await.unwrap();
    world.server.dav().put(LEDGER, b"SNC1 half".to_vec());
    world.server.take_changes();
    let result = go_on(&world.desktop).await;
    assert!(matches!(result, Err(AppError::Crypto(_))), "{result:?}");
    assert_eq!(world.server.take_changes(), [""; 0]);
    assert!(phase(&world.desktop) == Some(Phase::Source));
}

#[tokio::test]
async fn a_restored_backup_of_an_old_job_overwrites_nothing() {
    let world = World::new().await;
    let (server, desktop, phone) = (&world.server, &world.desktop, &world.phone);
    // Der ganze Datenordner, wie ihn jemand in jeder Phase gesichert hätte.
    let get_folders = "GET /notes-e2ee/folders.json";
    let moments = [
        (CLAIM.to_string(), "PREPARED"),
        (PUT_MARKER.to_string(), "CLAIMED"),
        (format!("GET {LEDGER}"), "SOURCE"),
        ("PUT /notes-e2ee/folders.json".to_string(), "COPY"),
        (get_folders.to_string(), "VERIFY"),
        (format!("PUT {LEDGER}"), "PUBLISH"),
    ];
    let mut backups = Vec::new();
    for (request, phase) in moments {
        let (from, to) = (desktop.dir.clone(), new_data_dir());
        backups.push((to.clone(), phase));
        let hook: Hook = Box::new(move |_| copy_dir(&from, &to));
        server.dav().during.insert(request, hook);
    }
    turn_on(desktop).await.unwrap();
    both_agree(&world, "before the backup came back").await;

    // Seitdem haben alle weitergearbeitet, auch dieser Rechner.
    phone.edit(world.id("Plain"), "phone, much later").await;
    phone.edit(world.id("Typed"), "phone, much later").await;
    phone.purge(world.id("Other")).await;
    let new = phone.write("Later", None).await;
    phone.sync().await;
    desktop.sync().await;
    desktop.edit(world.id("Work"), "desktop, much later").await;
    desktop.sync().await;
    phone.sync().await;
    server.take_changes();

    for (backup, phase) in backups {
        let job = std::fs::read_to_string(backup.join("e2ee_migration.json")).unwrap();
        assert!(job.contains(phase), "{phase}");
        let restored = Device::copy_of(&backup, server);
        std::fs::remove_dir_all(&backup).unwrap();
        let before = texts(server);
        server.take_changes();
        go_on(&restored).await.unwrap();
        assert_eq!(server.take_changes(), [""; 0], "{phase}");
        assert!(!job_file(&restored).exists(), "{phase}");
        restored.sync().await;
        let mut titles = vec!["Plain", "Work"];
        if ["COPY", "VERIFY", "PUBLISH"].contains(&phase) {
            titles.push("Typed");
            assert_eq!(conflicts(&restored), [""; 0], "{phase}");
        } else {
            // Die Sicherung weiß nicht, dass ihre offene Änderung noch kopiert wurde.
            assert_eq!(conflicts(&restored), ["Typed"], "{phase}");
        }
        assert_eq!(texts(server), before, "{phase}");
        for title in titles {
            let (mine, theirs) = (restored.get(world.id(title)), phone.get(world.id(title)));
            assert_eq!(mine.content, theirs.content, "{phase}: {title}");
        }
        assert_eq!(restored.get(&new).title, "Later", "{phase}");
        let purged = restored.find(world.id("Other"));
        assert!(purged.is_none_or(|n| n.trashed_at.is_some()), "{phase}");
    }
}

/// Nur lokale Ordner gehen nicht mit. Was davon noch auf dem Server liegt, geht direkt mit.
#[tokio::test]
async fn a_local_only_folder_leaves_only_its_server_copies_behind() {
    let world = World::new().await;
    let (server, desktop) = (&world.server, &world.desktop);
    let app = desktop.app.handle();
    // Nie auf dem Server, auch nicht in anderer Schreibweise.
    desktop.create_folder("Ämter geheim", true).await;
    let id = desktop.write("Never seen", Some("Ämter geheim")).await;
    let mut other_case = desktop.get(&id);
    other_case.folder_name = Some("ämter geheim".to_string());
    local_store::put_note(app, &other_case);
    // Die Kopie auf dem Server zeigt ein Bild, das es nur noch hier gibt.
    let path = format!("/notes/Private/{}.json", world.id("Kept"));
    let mut copy = server.note_at(&path);
    copy.content = format!("old copy ![](.assets/{IMAGE})");
    server.dav().put(&path, serde_json::to_vec(&copy).unwrap());
    assets::save_asset(app, IMAGE, b"kept here only").unwrap();
    // Gerade erst hineingeschoben: Die alte Datei räumt die Warteschlange weg.
    desktop.move_to(world.id("Work"), Some("Private")).await;

    let own = own_state(desktop);
    turn_on(desktop).await.unwrap();
    assert_eq!(own_state(desktop), own);
    let kept = encrypted_note(server, world.id("Kept")).unwrap();
    assert_eq!(kept.content, copy.content);
    assert_eq!(kept.folder_name.as_deref(), Some("Private"));
    for id in [&id, world.id("Secret"), world.id("Work")] {
        assert!(encrypted_note(server, id).is_none());
    }
    let files = decrypted(server);
    assert!(!files.contains_key(&format!("/notes-e2ee-assets/{IMAGE}")));
    let folders = files["/notes-e2ee/folders.json"].clone().unwrap();
    assert!(!String::from_utf8(folders).unwrap().contains("geheim"));
    nothing_private(&world, "copied");
    desktop.sync().await;
    assert_eq!(own_state(desktop), own);
    assert!(encrypted_note(server, world.id("Kept")).is_some());
}

/// Androids strenge Leser lehnen sonst die ganze Datei ab.
#[tokio::test]
async fn both_shared_files_pass_the_strict_readers_of_android() {
    let world = World::new().await;
    let (server, desktop) = (&world.server, &world.desktop);
    let umlauts = "ä".repeat(40);
    let folders = serde_json::json!([
        {"name": "work", "color": "#112233", "updatedAt": 4_000_000_000_000_i64},
        {"name": "WORK", "updatedAt": 5},
        {"name": umlauts},
        {"name": "not/valid", "updatedAt": 1},
        {"name": "x".repeat(65), "updatedAt": 1},
        {"name": "Old", "updatedAt": -5, "deleted": true},
        "From an old version",
    ]);
    let plain = world.id("Plain");
    let ledger = serde_json::json!({"deletedNotes": [
        {"id": "", "deletedAt": 1, "deviceId": "x"},
        {"id": "gone", "deletedAt": -1, "deviceId": " "},
        {"id": "gone too", "deletedAt": 7, "deviceId": "phone"},
        {"id": plain, "deletedAt": 4_000_000_000_000_i64, "deviceId": "phone"},
    ]});
    server
        .dav()
        .put("/notes/folders.json", folders.to_string().into_bytes());
    server
        .dav()
        .put(LEDGER_PLAIN, ledger.to_string().into_bytes());
    turn_on(desktop).await.unwrap();

    let files = decrypted(server);
    let json = |path: &str| -> serde_json::Value {
        serde_json::from_slice(files[path].as_ref().unwrap()).unwrap()
    };
    let ledger = json(LEDGER);
    assert_eq!(ledger["version"], 1);
    let records = ledger["deletedNotes"].as_array().unwrap();
    let ids: Vec<&str> = records.iter().map(|r| r["id"].as_str().unwrap()).collect();
    assert_eq!(ids, ["gone", "gone too"], "what is there is not deleted");
    for record in records {
        assert!(!record["deviceId"].as_str().unwrap().trim().is_empty());
        assert!(record["deletedAt"].as_i64().unwrap() >= 0);
    }
    let folders = json("/notes-e2ee/folders.json");
    let mut names = BTreeSet::new();
    for folder in folders.as_array().unwrap() {
        let name = folder["name"].as_str().unwrap();
        assert!(folders::validate_folder_name(name), "{name}");
        assert!(names.insert(name.to_lowercase()), "{name} is there twice");
        assert!(folder["updatedAt"].as_i64().unwrap() >= 0);
        assert!(folder["deleted"].is_boolean());
        assert!(folder.get("localOnly").is_none());
    }
    let expected = ["from an old version", "old", "work", &umlauts];
    assert_eq!(names.iter().collect::<Vec<_>>(), expected);
    let work = folders.as_array().unwrap().iter();
    let work = work.filter(|f| f["name"] == "work").count();
    assert_eq!(work, 1, "the newer entry wins");
}

#[tokio::test]
async fn a_missing_image_stops_nothing_and_a_late_one_comes_along() {
    let first = World::new().await;
    let base = first.base();
    let there = format!("/notes-assets/{IMAGE_THERE}");
    let copied = format!("/notes-e2ee-assets/{IMAGE_THERE}");

    // Weder hier noch auf dem Server.
    let world = base.world().await;
    world.server.dav().files.remove(&there);
    turn_on(&world.desktop).await.unwrap();
    let files = decrypted(&world.server);
    assert!(!files.contains_key(&copied) && files.contains_key(LEDGER));
    // Das Handy hat es noch und trägt es nach.
    assets::save_asset(world.phone.app.handle(), IMAGE_THERE, b"pixels there").unwrap();
    phone_joins(&world.phone).await.unwrap();
    world.phone.sync().await;
    world.desktop.sync().await;
    assert!(assets::is_cached(world.desktop.app.handle(), IMAGE_THERE));

    // Es kommt erst an, während schon kopiert wird.
    let world = base.world().await;
    let (body, _) = world.server.dav().files.remove(&there).unwrap();
    let path = there.clone();
    let late: Hook = Box::new(move |dav| drop(dav.put(&path, body)));
    let put_folders = "PUT /notes-e2ee/folders.json".to_string();
    world.server.dav().during.insert(put_folders, late);
    turn_on(&world.desktop).await.unwrap();
    assert!(decrypted(&world.server)[&copied].is_some());

    // Es verschwindet zwischen Liste und Lesen: anhalten, beim nächsten Anlauf ohne es weiter.
    let mut world = base.world().await;
    let path = there.clone();
    let gone: Hook = Box::new(move |dav| drop(dav.files.remove(&path)));
    let get = format!("GET {there}");
    world.server.dav().during.insert(get, gone);
    turn_on(&world.desktop).await.unwrap_err();
    assert!(!world.server.dav().files.contains_key(&copied));
    restart_and_go_on(&mut world).await;
    assert!(!world.server.dav().files.contains_key(&copied));

    // Ein Fehler des Servers heißt nicht „fehlt“.
    for request in [
        "PROPFIND /notes-assets/".to_string(),
        format!("GET {there}"),
    ] {
        let mut world = base.world().await;
        world.server.fail(&request, 503);
        let result = turn_on(&world.desktop).await;
        assert!(matches!(result, Err(AppError::WebDav(_))), "{result:?}");
        assert!(!world.server.dav().files.contains_key(LEDGER));
        restart_and_go_on(&mut world).await;
        check_target(&world, &request);
    }
}

/// Die halbe Datei einer Notiz, die es danach nicht mehr gibt, hielte sonst den Abschluss für immer auf.
#[tokio::test]
async fn leftovers_of_an_earlier_attempt_are_removed() {
    let first = World::new().await;
    let base = first.base();
    let path = format!("/notes-e2ee/{}.json", first.id("Plain"));
    for moved in [false, true] {
        let mut world = base.world().await;
        let put = format!("PUT {path}");
        world.server.dav().lost.insert(put.clone(), Some(20));
        assert!(turn_on(&world.desktop).await.is_err());
        assert_eq!(world.server.dav().files[&path].0.len(), 20);
        if moved {
            world
                .desktop
                .move_to(world.id("Plain"), Some("Private"))
                .await;
        } else {
            world.desktop.purge(world.id("Plain")).await;
        }
        restart_and_go_on(&mut world).await;
        assert!(!world.server.dav().files.contains_key(&path));
        assert_eq!(world.desktop.find(world.id("Plain")).is_some(), moved);
        // Beim Beitritt des Handys ist die Löschung schon eingetragen.
        world.desktop.sync().await;
        phone_joins(&world.phone).await.unwrap();
        world.phone.sync().await;
        let back = world.server.dav().files.contains_key(&path);
        assert_eq!(back, moved, "only the phone still shares it");
    }
}

/// Der Marker wird vor dem Kopieren, nach dem Prüfen und nach dem Veröffentlichen verglichen.
#[tokio::test]
async fn a_folder_removed_or_replaced_at_any_request_ends_the_job_harmlessly() {
    let first = World::new().await;
    let base = first.base();
    let requests = base.requests().await;
    let total = requests.len();
    let marker = requests.iter().position(|r| r == PUT_MARKER).unwrap();
    let put_ledger = format!("PUT {LEDGER}");
    let publish = requests.iter().position(|r| *r == put_ledger).unwrap();
    let is_marker = |r: &String| *r == format!("GET {MARKER}");
    let last_check = requests.iter().rposition(is_marker).unwrap();
    let mkcol = "MKCOL /notes-e2ee-assets/";
    let first_write = requests.iter().position(|r| r == mkcol).unwrap();
    assert_eq!(requests[first_write - 1], format!("GET {MARKER}"));
    assert_eq!(requests[publish - 1], format!("GET {MARKER}"));
    assert_eq!(requests[publish + 1], format!("GET {MARKER}"));

    let cases = |foreign| (marker + 1..total).map(move |n| (n, foreign));
    let cases: Vec<(usize, bool)> = [false, true].into_iter().flat_map(cases).collect();
    base.for_each(&cases, async |world, &(n, foreign)| {
        let context = format!("at {n} of {total}, foreign: {foreign}");
        let (server, desktop) = (&world.server, &world.desktop);
        let (before, plain) = (local_state(desktop), plain_files(server));
        let (their_marker, their_key) = foreign_marker();
        let their_note = crypto::seal(&their_key, &crypto::note_context("x"), b"{}").unwrap();
        let theirs = their_note.clone();
        let text = their_marker.clone().into_bytes();
        server.after_requests(n, move |dav| {
            dav.files.retain(|p, _| !p.starts_with("/notes-e2ee"));
            dav.dirs.retain(|p| !p.starts_with("/notes-e2ee"));
            if foreign {
                dav.dirs.insert("/notes-e2ee/".to_string());
                dav.dirs.insert("/notes-e2ee-assets/".to_string());
                dav.put(MARKER, text);
                dav.put("/notes-e2ee/x.json", theirs);
            }
        });
        let result = turn_on(desktop).await;
        assert_eq!(plain_files(server), plain, "{context}");
        if foreign && n > last_check {
            // Beim Abschluss ausgetauscht. Der nächste Sync sieht es und hält an.
            server.take_changes();
            let gate = desktop.sync().await.gate_error;
            let locked = matches!(gate, Some(AppError::E2eeBlocked | AppError::E2eeMigrating));
            assert!(locked, "{context}: {gate:?}");
            assert_eq!(server.take_changes(), [""; 0], "{context}");
            everything_kept(&world, &context);
            assert!(conflicts(desktop).is_empty(), "{context}");
            return;
        }
        assert!(result.is_err(), "{context}");
        assert_eq!(local_state(desktop), before, "{context}");
        if n < publish {
            assert!(!server.dav().files.contains_key(LEDGER), "{context}");
        }
        if n < first_write {
            let ours = |path: &&String| path.starts_with("/notes-e2ee");
            let there = server.dav().files.keys().filter(ours).count();
            assert_eq!(there, if foreign { 2 } else { 0 }, "{context}");
        }
        if n <= last_check && phase(desktop).is_some() {
            // Noch vor der nächsten Prüfung an etwas anderem gescheitert.
            server.take_changes();
            let again = go_on(desktop).await;
            let gone = matches!(again, Err(AppError::E2eeTargetGone));
            let blocked = matches!(again, Err(AppError::E2eeBlocked));
            assert!(if foreign { blocked } else { gone }, "{context}: {again:?}");
            assert_eq!(server.take_changes(), [""; 0], "{context}");
        }
        if foreign {
            assert!(server.dav().files[MARKER].0 == their_marker.into_bytes());
            assert!(server.dav().files["/notes-e2ee/x.json"].0 == their_note);
            assert!(no_job_left(desktop), "{context}");
            return;
        }
        // Weg: abbrechen und neu beginnen ist gefahrlos.
        cancel(desktop, false).await.unwrap();
        assert!(no_job_left(desktop), "{context}");
        turn_on(desktop).await.unwrap();
        check_target(&world, &context);
        both_agree(&world, &context).await;
        everything_kept(&world, &context);
    });
}

/// Nach dem Umstellen, aber vor dem Speichern des Schlüssels abgebrochen: Inzwischen kennt der
/// gemeinsame Stand jüngere Texte als der Auftrag.
#[tokio::test]
async fn a_second_attempt_to_finish_invents_no_conflict() {
    let mut world = World::new().await;
    let lost = format!("PUT {LEDGER}");
    world.server.dav().lost.insert(lost, None);
    assert!(turn_on(&world.desktop).await.is_err());
    world.server.recover();
    phone_joins(&world.phone).await.unwrap();
    world.phone.sync().await;
    world.phone.edit(world.id("Typed"), "phone").await;
    world.phone.sync().await;

    let full = world.desktop.dir.join("e2ee_key.tmp");
    std::fs::create_dir(&full).unwrap();
    let result = go_on(&world.desktop).await;
    assert!(
        matches!(result, Err(AppError::StorageError(_))),
        "{result:?}"
    );
    std::fs::remove_dir(&full).unwrap();
    assert_eq!(world.desktop.get(world.id("Typed")).content, "phone");
    world.desktop.edit(world.id("Typed"), "desktop again").await;
    restart_and_go_on(&mut world).await;
    world.desktop.sync().await;
    world.phone.sync().await;
    assert_eq!(conflicts(&world.desktop), [""; 0]);
    assert_eq!(world.phone.get(world.id("Typed")).content, "desktop again");
}

#[tokio::test]
async fn a_redirected_or_refused_copy_is_no_success() {
    let first = World::new().await;
    let base = first.base();
    let name = format!("{}.json", first.id("Plain"));
    let put = format!("PUT /notes-e2ee/{name}");
    for code in [202, 301, 303, 403, 507] {
        let mut world = base.world().await;
        let plain = plain_files(&world.server);
        if matches!(code, 301 | 303) {
            let to = (code, format!("/notes/{name}"));
            world.server.dav().moved.insert(put.clone(), to);
        } else {
            world.server.fail(&put, code);
        }
        let result = turn_on(&world.desktop).await;
        assert!(
            matches!(result, Err(AppError::WebDav(_))),
            "{code}: {result:?}"
        );
        assert!(!world.server.dav().files.contains_key(LEDGER), "{code}");
        assert_eq!(plain_files(&world.server), plain, "{code}");
        world.server.dav().moved.clear();
        restart_and_go_on(&mut world).await;
        check_target(&world, "after a refusal");
    }
}

/// Der Auftrag kann Tage dauern. Was bis dahin offen oder gelöscht ist, entscheidet sich wie sonst.
#[tokio::test]
async fn open_conflicts_and_queued_deletions_are_settled_after_turning_on() {
    let world = World::new().await;
    let (server, desktop, phone) = (&world.server, &world.desktop, &world.phone);
    // Beide haben „Plain“ geändert, hier ist der Konflikt noch offen.
    let path = format!("/notes/{}.json", world.id("Plain"));
    let mut theirs = server.note_at(&path);
    theirs.content = "from the server".to_string();
    server
        .dav()
        .put(&path, serde_json::to_vec(&theirs).unwrap());
    let mut mine = desktop.get(world.id("Plain"));
    mine.content = "mine".to_string();
    mine.sync_status = SyncStatus::Conflict;
    local_store::put_note(desktop.app.handle(), &mine);
    // Hier fehlt die andere Seite inzwischen ganz.
    let alone = world.id("Phone types");
    let mut mine = desktop.get(alone);
    mine.sync_status = SyncStatus::Conflict;
    local_store::put_note(desktop.app.handle(), &mine);
    let path = format!("/notes/{alone}.json");
    server.dav().files.remove(&path).unwrap();
    // Gelöscht, aber noch in der Warteschlange.
    desktop.purge(world.id("Other")).await;
    // Vom Server genommen und danach wieder herausgeholt: Der Eintrag löscht erst nach dem Abschluss.
    let folder = "Work".to_string();
    let hide = crate::set_folder_local_only(folder, true, true, desktop.handle());
    hide.await.unwrap();
    desktop.move_to(world.id("Work"), None).await;
    // Auf dem Server fehlt eine Notiz, ohne dass sie jemand gelöscht hat.
    let lost = format!("/notes/{}.json", world.id("Archived"));
    server.dav().files.remove(&lost);

    turn_on(desktop).await.unwrap();
    let changes = server.take_changes();
    let other = world.id("Other");
    assert!(!changes.iter().any(|r| r.contains(other)), "{changes:?}");
    let copy = encrypted_note(server, world.id("Plain")).unwrap();
    assert_eq!(copy.content, "from the server");
    assert_eq!(conflicts(desktop), ["Phone types", "Plain"]);
    assert_eq!(desktop.get(world.id("Plain")).content, "mine");
    assert!(encrypted_note(server, alone).is_none());
    assert!(encrypted_note(server, world.id("Archived")).is_some());

    desktop.sync().await;
    phone_joins(phone).await.unwrap();
    for device in [phone, desktop, phone, desktop] {
        device.sync().await;
    }
    assert_eq!(conflicts(desktop), ["Phone types", "Plain"]);
    assert!(desktop.get(world.id("Work")).trashed_at.is_none());
    for id in [world.id("Work"), world.id("Archived")] {
        assert!(encrypted_note(server, id).is_some());
        assert_eq!(desktop.get(id).sync_status, SyncStatus::Synced);
    }
    assert!(encrypted_note(server, other).is_none());
    assert!(phone.find(other).is_none_or(|n| n.trashed_at.is_some()));
    for id in [world.id("Plain"), alone] {
        desktop.resolve(id, "keep_mine").await.unwrap();
    }
    desktop.sync().await;
    phone.sync().await;
    assert_eq!(phone.get(alone).content, desktop.get(alone).content);
    assert_eq!(phone.get(world.id("Plain")).content, "mine");
}

/// Ein anderes Gerät hat gerade noch endgültig gelöscht. Das gilt, solange hier niemand daran getippt hat.
#[tokio::test]
async fn a_note_purged_elsewhere_just_before_the_copy_does_not_come_back() {
    let world = World::new().await;
    let (server, desktop) = (&world.server, &world.desktop);
    for title in ["Other", "Typed"] {
        world.phone.purge(world.id(title)).await;
    }
    world.phone.sync().await;
    turn_on(desktop).await.unwrap();
    assert!(encrypted_note(server, world.id("Other")).is_none());
    assert!(encrypted_note(server, world.id("Typed")).is_some());
    desktop.sync().await;
    assert!(encrypted_note(server, world.id("Other")).is_none());
    assert!(desktop.get(world.id("Typed")).content.starts_with("typed"));
}

/// Dasselbe, während schon kopiert wird: Die Kopie muss wieder weg.
#[tokio::test]
async fn a_note_purged_elsewhere_during_the_copy_is_taken_out_again() {
    let world = World::new().await;
    let (server, desktop) = (&world.server, &world.desktop);
    let other = world.id("Other");
    let before = server.dav().files.clone();
    world.phone.purge(other).await;
    world.phone.sync().await;
    let after = std::mem::replace(&mut server.dav().files, before);
    let purge: Hook = Box::new(move |dav| {
        dav.files.retain(|path, _| !path.starts_with("/notes/"));
        let plain = after.into_iter().filter(|(p, _)| p.starts_with("/notes/"));
        dav.files.extend(plain);
    });
    let put_folders = "PUT /notes-e2ee/folders.json".to_string();
    server.dav().during.insert(put_folders, purge);
    server.take_changes();
    turn_on(desktop).await.unwrap();
    let writes = server.take_changes();
    let copy = format!("/notes-e2ee/{other}.json");
    assert!(writes.contains(&format!("PUT {copy}")), "{writes:?}");
    assert!(!server.dav().files.contains_key(&copy));
    desktop.sync().await;
    assert!(desktop.find(other).is_none_or(|n| n.trashed_at.is_some()));
    assert!(!server.dav().files.contains_key(&copy));
}

/// Hier endgültig gelöscht, während der Auftrag offen ist. Die Bearbeitung vom Handy kennt der Desktop
/// nicht, also kommt sie mit. Was nur angeheftet wurde, bleibt gelöscht.
#[tokio::test]
async fn a_purge_while_turning_on_spares_an_unseen_edit() {
    for etags in [true, false] {
        let server = Server::start().await;
        server.dav().no_etags = !etags;
        let world = World::on(server).await;
        let (server, desktop, phone) = (&world.server, &world.desktop, &world.phone);
        let (edited, pinned) = (world.id("Other"), world.id("List"));
        phone.edit(edited, "from the phone").await;
        let pin = crate::pin_notes(vec![pinned.to_string()], true, phone.handle());
        pin.await.unwrap();
        phone.sync().await;
        for id in [edited, pinned] {
            desktop.purge(id).await;
        }
        turn_on(desktop).await.unwrap();
        let copy = encrypted_note(server, edited).expect("the edit is missing");
        assert_eq!(copy.content, "from the phone");
        assert!(encrypted_note(server, pinned).is_none());

        both_agree(&world, "purged while turning on").await;
        assert_eq!(desktop.get(edited).content, "from the phone");
        assert_eq!(phone.get(edited).content, "from the phone");
        assert!(!recorded(server, edited));
        assert!(desktop.find(pinned).is_none() && phone.find(pinned).is_none());
        assert!(recorded(server, pinned));
    }
}

/// Halb verschoben liegt eine Notiz an zwei Plätzen. Die ältere Datei darf die neuere nicht verdrängen.
#[tokio::test]
async fn the_newer_of_two_files_of_a_note_is_copied() {
    let world = World::new().await;
    let (server, id) = (&world.server, world.id("Plain"));
    let mut old = server.note_at(&format!("/notes/{id}.json"));
    old.content = "from before the move".to_string();
    old.updated_at -= 1000;
    let path = format!("/notes/Work/{id}.json");
    server.dav().put(&path, serde_json::to_vec(&old).unwrap());
    turn_on(&world.desktop).await.unwrap();
    let copy = encrypted_note(server, id).unwrap();
    assert_eq!(copy.content, "Plain text");
    assert_eq!(copy.folder_name, None);
    both_agree(&world, "two files").await;
    assert_eq!(world.desktop.get(id).content, "Plain text");
}

/// Eine ältere Version hat sich den gemeinsamen Text noch nicht gemerkt.
#[tokio::test]
async fn typing_after_the_copy_is_no_conflict_without_a_remembered_text() {
    let world = World::new().await;
    let mut bases = load_bases(world.desktop.app.handle());
    bases.texts.clear();
    save_bases(world.desktop.app.handle(), &bases);
    let (app, id) = (world.desktop.handle(), world.id("Plain").to_string());
    let typing: Hook = Box::new(move |_| {
        let mut note = local_store::get_note(&app, &id).unwrap();
        note.content = "typed late".to_string();
        at_once(crate::save_note(note, app.clone()));
    });
    let put_folders = "PUT /notes-e2ee/folders.json".to_string();
    world.server.dav().during.insert(put_folders, typing);
    turn_on(&world.desktop).await.unwrap();
    assert_eq!(world.desktop.get(world.id("Plain")).content, "typed late");
    both_agree(&world, "no remembered text").await;
    assert_eq!(world.phone.get(world.id("Plain")).content, "typed late");
}

/// Der Auftrag kann den Klartextordner nicht ändern, auch nicht aus Versehen.
#[tokio::test]
async fn the_strict_client_refuses_plaintext_and_doubtful_answers() {
    let (server, a, id) = plain_desktop().await;
    let plain = a.client.strict().unwrap();
    for file in [File::Note(None, id), File::Folders, File::Deletions] {
        assert!(plain.write(&file, b"x".to_vec()).await.is_err());
        assert!(plain.remove(&file).await.is_err());
    }
    assert_eq!(server.take_changes(), [""; 0]);

    // 202 heißt „vielleicht später“.
    let encrypted = a.client.with_key(vec![7; 32]).strict().unwrap();
    server.fail(&format!("PUT {LEDGER}"), 202);
    let accepted = encrypted.write(&File::Deletions, b"{}".to_vec()).await;
    assert!(matches!(accepted, Err(AppError::WebDav(_))), "{accepted:?}");
}

// ── Verschlüsselung einschalten: im Betrieb ─────────────────────────────────

/// „Turn on" in der App: die Rückfrage, falls es eine gibt.
async fn start_in_app(
    device: &Device,
    confirmed: Confirmed,
) -> crate::error::Result<Option<&'static str>> {
    let (passphrase, code) = (PASSPHRASE.to_string(), RECOVERY_CODE.to_string());
    let question = crate::start_encryption(passphrase, code, confirmed, device.handle()).await?;
    Ok(question.map(|q| q.ask))
}

/// Wie beim Start der App: mit den gespeicherten Daten verbinden, alles Weitere läuft im Hintergrund.
async fn connect_at_start(device: &Device, server: &Server) {
    let to = credentials(server.http.uri(), "u", "p");
    assert!(connect(device, to, "notes").await.unwrap());
}

/// Wartet auf etwas, das im Hintergrund passiert.
async fn until(what: &str, done: impl Fn() -> bool) {
    for _ in 0..4000 {
        if done() {
            return;
        }
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    }
    panic!("still waiting for {what}");
}

/// Bis der Auftrag erledigt und auch der Sync danach durch ist.
async fn finished(device: &Device) {
    until("the end of the job", || !job_file(device).exists()).await;
    let lock = device.app.state::<SyncLockState>();
    drop(lock.0.lock().await);
}

/// Einträge im Protokoll, die nicht einzelne Notizen betreffen.
fn log_of(device: &Device) -> Vec<Op> {
    let log = activity_log::read_tail(device.app.handle(), 200);
    log.into_iter()
        .filter(|e| e.id.is_none())
        .map(|e| e.op)
        .collect()
}

#[tokio::test]
async fn turning_on_in_the_app_finishes_by_itself_and_syncs_right_after() {
    let (server, a, id) = plain_desktop().await;
    activity_log::clear_local(a.app.handle());
    let events: Arc<Mutex<Vec<serde_json::Value>>> = Arc::default();
    let heard = events.clone();
    a.app.listen("e2ee-progress", move |event| {
        let payload = serde_json::from_str(event.payload()).unwrap();
        heard.lock().unwrap().push(payload);
    });
    // Getippt, wenn die Notiz schon kopiert ist.
    let (app, note_id) = (a.handle(), id.clone());
    let typing: Hook = Box::new(move |_| {
        let mut note = local_store::get_note(&app, &note_id).unwrap();
        note.content = "typed meanwhile".to_string();
        tick();
        at_once(crate::save_note(note, app.clone()));
    });
    let folders = "PUT /notes-e2ee/folders.json".to_string();
    server.dav().during.insert(folders, typing);

    assert_eq!(start_in_app(&a, NOTHING).await.unwrap(), None);
    finished(&a).await;
    let on = e2ee::Status {
        encrypted: true,
        ..Default::default()
    };
    assert_eq!(crate::e2ee_status(a.handle()).await.unwrap(), on);
    assert_eq!(a.get(&id).sync_status, SyncStatus::Synced);
    // Einmal eingetragen, und angehalten hat ja nichts.
    assert_eq!(log_of(&a), [Op::EncryptionOn, Op::SyncOk]);

    let b = Device::offline(&server);
    b.join(PASSPHRASE).await.unwrap();
    b.sync().await;
    assert_eq!(b.get(&id).content, "typed meanwhile");
    assert_eq!((conflicts(&a), conflicts(&b)), (vec![], vec![]));

    let mut events = std::mem::take(&mut *events.lock().unwrap());
    assert_eq!(events.pop(), Some(serde_json::Value::Null));
    for phase in ["COPY", "VERIFY"] {
        let steps = events.iter().filter(|e| e["phase"] == phase);
        let steps: Vec<_> = steps
            .filter(|e| e["total"] != 0)
            .map(|e| (e["done"].as_u64().unwrap(), e["total"].as_u64().unwrap()))
            .collect();
        // Die Notiz und `folders.json`.
        assert_eq!(steps, [(0, 2), (1, 2), (2, 2)], "{phase}");
    }
    assert!(events.iter().all(|e| e["error"].is_null()), "{events:?}");
}

#[tokio::test]
async fn every_question_names_the_answer_that_goes_with_it() {
    let (server, a, _id) = plain_desktop().await;
    let lost = a.write("Lost image", None).await;
    a.edit(&lost, &format!("![](.assets/{IMAGE})")).await;
    server.dav().dirs.insert("/notes-e2ee/".to_string());
    // So kommen die Antworten aus der Oberfläche.
    let mut confirmed = serde_json::json!({});
    for expected in ["replace_leftover", "skip_missing_images"] {
        let answers: Confirmed = serde_json::from_value(confirmed.clone()).unwrap();
        assert_eq!(start_in_app(&a, answers).await.unwrap(), Some(expected));
        assert!(phase(&a).is_none());
        confirmed[expected] = true.into();
    }
    // Geht die Antwort auf den Anspruch verloren, steht der Auftrag schon. Was fehlt, sagt der Zustand.
    server.dav().lost.insert(CLAIM.to_string(), None);
    let answers = serde_json::from_value(confirmed).unwrap();
    assert_eq!(start_in_app(&a, answers).await.unwrap(), None);
    let ask = || a.e2ee_status().migration.and_then(|m| m.ask);
    until("the question", || ask() == Some("replace_leftover")).await;
    drop(a.app.state::<SyncLockState>().0.lock().await);
    server.recover();

    let again = start_in_app(&a, REPLACE).await;
    assert!(matches!(again, Err(AppError::E2eeMigrating)), "{again:?}");
    let result = crate::continue_encryption(false, a.handle()).await;
    assert!(matches!(result, Err(AppError::E2eeLeftover)), "{result:?}");
    let halted = a.e2ee_status().migration.unwrap();
    assert_eq!(halted.error, Some(AppError::E2eeLeftover.to_string()));
    assert!(!halted.running && halted.phase == Some(Phase::Prepared));
    // Läuft gerade ein Sync, wartet die Antwort auf ihn. Ohne Antwort ist nichts verloren.
    let lock = a.app.state::<SyncLockState>();
    let running_sync = lock.0.lock().await;
    let result = crate::continue_encryption(false, a.handle()).await;
    assert_eq!(result.unwrap(), SyncOutcome::Busy);
    let end = async {
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        drop(running_sync);
    };
    let (result, ()) = tokio::join!(crate::continue_encryption(true, a.handle()), end);
    assert_eq!(result.unwrap(), SyncOutcome::Done);
    assert!(a.e2ee_status().encrypted);
    assert_eq!(a.e2ee_status().migration, None);
}

#[tokio::test]
async fn a_failure_is_shown_until_the_next_attempt_and_other_errors_end_the_start() {
    let (server, a, id) = plain_desktop().await;
    e2ee_migration::begin(a.app.handle(), new_job(&a), false)
        .await
        .unwrap();
    activity_log::clear_local(a.app.handle());
    server.fail(&format!("PUT /notes-e2ee/{id}.json"), 507);
    crate::scheduler::run_once(a.app.handle()).await;
    let halted = a.e2ee_status().migration.unwrap();
    assert!(halted.error.unwrap().contains("507"));
    assert_eq!((halted.running, halted.ask), (false, None));
    assert_eq!(log_of(&a), [Op::SyncFail]);
    server.recover();
    a.app.listen("e2ee-progress", |event| {
        assert!(!event.payload().contains("507"), "still shown: {event:?}");
    });
    crate::scheduler::run_once(a.app.handle()).await;
    assert_eq!(a.e2ee_status().migration, None);
    assert!(a.e2ee_status().encrypted);

    let (server, a, id) = plain_desktop().await;
    let mut note = a.get(&id);
    note.sync_status = SyncStatus::Conflict;
    local_store::put_note(a.app.handle(), &note);
    let result = start_in_app(&a, NOTHING).await;
    assert!(
        matches!(result, Err(AppError::E2eeConflicts(_))),
        "{result:?}"
    );
    assert!(phase(&a).is_none());
    assert_eq!(server.take_changes(), [""; 0]);
}

async fn while_stuck<T>(
    server: &Server,
    device: &Device,
    request: &str,
    action: impl std::future::Future<Output = T>,
) -> T {
    let (stopped, result) = stuck_at(server, device, request, action).await;
    assert!(
        matches!(stopped, Err(AppError::E2eeMigrating)),
        "{stopped:?}"
    );
    result
}

/// Macht etwas, während ein Lauf an dieser Anfrage hängt. Er muss danach von selbst aufhören, sein
/// Ergebnis kommt zuerst.
async fn stuck_at<T>(
    server: &Server,
    device: &Device,
    request: &str,
    action: impl std::future::Future<Output = T>,
) -> (crate::error::Result<SyncOutcome>, T) {
    server.dav().requests.clear();
    server.dav().stuck.insert(request.to_string());
    let arrived = || server.dav().requests.iter().any(|r| r == request);
    let other = async {
        until(request, arrived).await;
        action.await
    };
    let both = async { tokio::join!(crate::sync(device.handle()), other) };
    let limit = std::time::Duration::from_secs(20);
    let both = tokio::time::timeout(limit, both).await;
    server.recover();
    both.expect("the run did not stop")
}

/// Ohne Unterbrechung wartete „Cancel" bis zum Ende und meldete dann „zu spät".
#[tokio::test]
async fn cancelling_stops_a_running_copy() {
    let (server, a, id) = plain_desktop().await;
    let before = server.contents();
    let begin = async || {
        let begun = e2ee_migration::begin(a.app.handle(), new_job(&a), false).await;
        begun.unwrap();
    };
    begin().await;
    let copying = Progress {
        running: true,
        phase: Some(Phase::Copy),
        total: 2,
        ..Default::default()
    };
    let put = format!("PUT /notes-e2ee/{id}.json");
    let cancelled = while_stuck(&server, &a, &put, async {
        assert_eq!(a.e2ee_status().migration, Some(copying));
        let second = crate::sync(a.handle()).await;
        assert_eq!(second.unwrap(), SyncOutcome::Busy);
        cancel_in_app(&a, NOTHING).await
    });
    assert_eq!(cancelled.await.unwrap(), None);
    assert!(no_job_left(&a));
    assert_eq!(server.contents(), before);
    assert_eq!(a.e2ee_status(), e2ee::Status::default());
    crate::sync(a.handle()).await.unwrap();

    // Mit der Löschliste ist es zu spät, und der Auftrag läuft beim nächsten Mal weiter.
    begin().await;
    let put = format!("PUT {LEDGER}");
    let cancelled = while_stuck(&server, &a, &put, async {
        cancel_in_app(&a, ONLY_HERE).await
    });
    let cancelled = cancelled.await;
    assert!(matches!(cancelled, Err(AppError::E2eeCancelTooLate)));
    assert!(phase(&a) == Some(Phase::Publish));
    crate::sync(a.handle()).await.unwrap();
    assert!(a.e2ee_status().encrypted);

    // Fertig geworden, während „Cancel" noch wartete: Abgebrochen ist dann nichts.
    let result = cancel_in_app(&a, NOTHING).await;
    assert!(matches!(result, Err(AppError::E2eeCancelTooLate)));
}

/// Der normale Sync holt nach, was liegen blieb. War es zu spät, geht der Auftrag weiter.
#[tokio::test]
async fn cancelling_starts_the_next_run_whatever_comes_out() {
    let (server, a, _id) = plain_desktop().await;
    let trigger = Arc::new(tokio::sync::Notify::new());
    a.app.manage(crate::scheduler::SyncTrigger(trigger.clone()));
    let triggered = async || {
        let limit = std::time::Duration::from_secs(5);
        let run = tokio::time::timeout(limit, trigger.notified()).await;
        run.expect("no run was requested");
    };
    // Ohne Auftrag ist nichts zu tun, auch nicht auf dem Server.
    assert_eq!(cancel_in_app(&a, ONLY_HERE).await.unwrap(), None);
    triggered().await;
    assert_eq!(server.dav().requests, [""; 0]);
    half_copied(&server, &new_job(&a).marker);
    job_in(&a, Phase::Publish);
    cancel_in_app(&a, NOTHING).await.unwrap_err();
    triggered().await;

    // Läuft gerade einer, versucht es der Hintergrund später noch einmal.
    let lock = a.app.state::<SyncLockState>();
    let running = lock.0.lock().await;
    crate::scheduler::run_once(a.app.handle()).await;
    triggered().await;
    drop(running);
}

#[tokio::test]
async fn offline_mode_stops_a_running_copy_and_it_goes_on_afterwards() {
    let world = World::new().await;
    let (server, desktop) = (&world.server, &world.desktop);
    e2ee_migration::begin(desktop.app.handle(), new_job(desktop), false)
        .await
        .unwrap();
    activity_log::clear_local(desktop.app.handle());
    let put = format!("PUT /notes-e2ee/{}.json", world.id("Work"));
    while_stuck(server, desktop, &put, desktop.go_offline()).await;
    // Angehalten, nicht gescheitert.
    let paused = Progress {
        phase: Some(Phase::Copy),
        ..Default::default()
    };
    let halted = desktop.e2ee_status().migration.unwrap();
    assert_eq!(
        Progress {
            done: 0,
            total: 0,
            ..halted
        },
        paused
    );
    assert_eq!(log_of(desktop), [Op::SyncFail; 0]);
    server.dav().requests.clear();
    crate::scheduler::run_once(desktop.app.handle()).await;
    desktop.edit(world.id("Plain"), "typed offline").await;
    assert_eq!(server.dav().requests, [""; 0]);

    desktop.set_setting("offline_mode", false);
    connect_at_start(desktop, server).await;
    finished(desktop).await;
    let plain = encrypted_note(server, world.id("Plain")).unwrap();
    assert_eq!(plain.content, "typed offline");
    both_agree(&world, "online again").await;
    everything_kept(&world, "online again");
}

#[tokio::test]
async fn a_restart_at_any_request_goes_on_by_itself() {
    let first = World::new().await;
    let base = first.base();
    let cases: Vec<usize> = (0..base.requests().await.len()).collect();
    let seen = Mutex::new(BTreeSet::new());
    base.for_each(&cases, async |mut world, &n| {
        Fault::Cut(Cut::Before).arm(&world, n);
        turn_on(&world.desktop).await.unwrap_err();
        world.server.recover();
        world
            .desktop
            .edit(world.id("Plain"), "before the restart")
            .await;
        world.desktop = world.desktop.restarted(&world.server);
        let desktop = &world.desktop;
        let phase = phase(desktop);
        seen.lock().unwrap().insert(format!("{:?}", phase.unwrap()));
        let waiting = Progress {
            phase,
            ..Default::default()
        };
        assert_eq!(desktop.e2ee_status().migration, Some(waiting), "at {n}");

        connect_at_start(desktop, &world.server).await;
        finished(desktop).await;
        // Der normale Sync kam gleich danach.
        let plain = desktop.get(world.id("Plain"));
        assert_eq!(plain.sync_status, SyncStatus::Synced, "at {n}");
        let there = encrypted_note(&world.server, world.id("Plain")).unwrap();
        assert_eq!(there.content, "before the restart", "at {n}");
        let turned_on = |op: &Op| *op == Op::EncryptionOn;
        let entries = log_of(desktop).into_iter().filter(turned_on);
        assert_eq!(entries.count(), 1, "at {n}");
        both_agree(&world, "after a restart").await;
        everything_kept(&world, "after a restart");
    });
    let all = ["Claimed", "Copy", "Prepared", "Publish", "Source", "Verify"];
    assert_eq!(seen.into_inner().unwrap(), all.map(String::from).into());
}

#[tokio::test]
async fn a_foreign_marker_ends_the_job_and_the_normal_lock_takes_over() {
    let (server, a, _id) = plain_desktop().await;
    half_copied(&server, &foreign_marker().0);
    job_in(&a, Phase::Copy);
    activity_log::clear_local(a.app.handle());
    let before = server.contents();
    let result = crate::sync(a.handle()).await;
    assert!(matches!(result, Err(AppError::E2eeBlocked)), "{result:?}");
    assert!(no_job_left(&a));
    let status = a.e2ee_status();
    assert_eq!(status.blocked.as_deref(), Some("e2ee_active"));
    assert_eq!(status.migration, None);
    assert_eq!(log_of(&a), [Op::SyncBlocked]);
    assert_eq!(server.contents(), before);
}

// ── Der Server ist für immer weg ─────────────────────────────────────────────

/// Der Hinweis zur Rückfrage gilt in jeder Phase: Kommt der Server zurück, erst die Passphrase versuchen,
/// und nur bei „noch nicht fertig" die zwei Ordner löschen.
#[tokio::test]
async fn a_lost_server_can_be_given_up_at_any_request() {
    let first = World::new().await;
    let base = first.base();
    let requests = base.requests().await;
    let cuts = [Cut::Before, Cut::After, Cut::Half];
    let every_n = |cut| {
        let requests = &requests;
        let sensible = move |n: &usize| cut != Cut::Half || requests[*n].starts_with("PUT");
        (0..requests.len()).filter(sensible).map(move |n| (n, cut))
    };
    let cases: Vec<(usize, Cut)> = cuts.into_iter().flat_map(every_n).collect();
    let ends = Mutex::new(BTreeSet::new());
    base.for_each(&cases, async |mut world, &(n, cut)| {
        let context = format!("{cut:?} at {n}: {}", requests[n]);
        let own = own_state(&world.desktop);
        Fault::Cut(cut).arm(&world, n);
        turn_on(&world.desktop).await.unwrap_err();
        world.server.recover();
        // Bevor er wegbleibt, kann ein anderes Gerät schon beigetreten sein und geschrieben haben.
        let ready = matches!(decrypted(&world.server).get(LEDGER), Some(Some(_)));
        if ready {
            phone_joins(&world.phone).await.unwrap();
            world.phone.sync().await;
            world.phone.edit(world.id("Plain"), "phone later").await;
            world.phone.sync().await;
        }
        world.server.dav().cut = Some(Cut::Before);
        world.desktop = world.desktop.restarted(&world.server);
        let desktop = &world.desktop;

        let prepared = phase(desktop) == Some(Phase::Prepared);
        let asked = cancel_in_app(desktop, NOTHING).await.unwrap();
        assert_eq!(asked, (!prepared).then_some("only_here"), "{context}");
        assert_eq!(phase(desktop).is_some(), !prepared, "{context}");
        assert_eq!(cancel_in_app(desktop, ONLY_HERE).await.unwrap(), None);
        assert!(no_job_left(desktop), "{context}");
        assert_eq!(own_state(desktop), own, "{context}");
        assert_eq!(conflicts(desktop), [""; 0], "{context}");
        everything_kept(&world, &context);

        world.server.recover();
        let marker = world.server.dav().files.get(MARKER).cloned();
        let locked = desktop.sync().await.gate_error;
        let blocked = matches!(locked, Some(AppError::E2eeBlocked));
        assert_eq!(blocked, marker.is_some(), "{context}: {locked:?}");
        let joined = phone_joins(desktop).await;
        assert_eq!(joined.is_ok(), ready, "{context}: {joined:?}");
        let end = match joined {
            Ok(()) => "joined",
            Err(AppError::E2eeNotReady) => "not ready",
            // Nur die halbe Löschliste passt nicht zum Hinweis.
            Err(AppError::Crypto(_)) if requests[n].ends_with(LEDGER) => "half",
            Err(e) => panic!("{context}: {e}"),
        };
        ends.lock().unwrap().insert(end);
        if !ready {
            let mut dav = world.server.dav();
            dav.files.retain(|p, _| !p.starts_with("/notes-e2ee"));
            dav.dirs.retain(|d| !d.starts_with("/notes-e2ee"));
        }
        for device in [desktop, &world.phone, desktop, &world.phone] {
            let error = device.sync().await.gate_error;
            assert!(error.is_none(), "{context}: {error:?}");
            assert_eq!(conflicts(device), [""; 0], "{context}");
        }
        everything_kept(&world, &context);
        for title in ["Plain", "Typed", "New", "Phone types", "Work"] {
            let (here, there) = (
                desktop.get(world.id(title)),
                world.phone.get(world.id(title)),
            );
            assert_eq!(here.content, there.content, "{context}: {title}");
        }
        let plain = desktop.get(world.id("Plain")).content;
        assert_eq!(plain == "phone later", ready, "{context}");
        nothing_private(&world, &context);
    });
    let all = ["half", "joined", "not ready"];
    assert_eq!(ends.into_inner().unwrap(), all.into());
}

/// Solange der Server antwortet, wird aufgeräumt oder abgelehnt, auch wenn die Rückfrage schon bejaht ist.
#[tokio::test]
async fn giving_up_only_here_never_overrules_the_server() {
    let (server, a, _id) = plain_desktop().await;
    let plain = server.contents();
    let marker = new_job(&a).marker;

    // Inzwischen ist er zurück.
    half_copied(&server, &marker);
    job_in(&a, Phase::Copy);
    assert_eq!(cancel_in_app(&a, ONLY_HERE).await.unwrap(), None);
    assert_eq!(server.contents(), plain);
    assert!(no_job_left(&a));

    // Fertig, oder vielleicht fertig.
    half_copied(&server, &marker);
    job_in(&a, Phase::Publish);
    let result = cancel_in_app(&a, ONLY_HERE).await;
    assert!(matches!(result, Err(AppError::E2eeCancelTooLate)));
    server.dav().put(LEDGER, b"SNC1".to_vec());
    let copy = server.contents();
    job_in(&a, Phase::Verify);
    let result = cancel_in_app(&a, ONLY_HERE).await;
    assert!(matches!(result, Err(AppError::E2eeCancelTooLate)));
    assert!(phase(&a) == Some(Phase::Verify));

    // Nicht nachweislich die eigene Kopie: Das ist eine andere Frage.
    server.dav().files.remove(LEDGER);
    std::fs::write(job_file(&a), "{").unwrap();
    let asked = cancel_in_app(&a, ONLY_HERE).await.unwrap();
    assert_eq!(asked, Some("delete_unproven"));
    assert!(job_file(&a).exists());
    server.dav().put(LEDGER, b"SNC1".to_vec());
    assert_eq!(
        server.contents().1.keys().collect::<Vec<_>>(),
        copy.1.keys().collect::<Vec<_>>()
    );
}

#[tokio::test]
async fn a_server_without_a_usable_answer_counts_as_lost() {
    let (server, a, id) = plain_desktop().await;
    half_copied(&server, &new_job(&a).marker);
    let copy = server.contents();
    let get_marker = format!("GET {MARKER}");
    let everything = [&get_marker, "PROPFIND /notes-e2ee/", "PROPFIND /notes/"];
    // Konto gelöscht, Ordner gesperrt, Server kaputt, alles weg, nicht einmal eine Verbindung.
    for code in [Some(401), Some(403), Some(503), Some(404), None] {
        for unreadable in [false, true] {
            job_in(&a, Phase::Copy);
            if unreadable {
                std::fs::write(job_file(&a), "{").unwrap();
            }
            match code {
                Some(code) => everything.iter().for_each(|r| server.fail(r, code)),
                None => server.dav().cut = Some(Cut::Before),
            }
            let asked = cancel_in_app(&a, NOTHING).await.unwrap();
            assert_eq!(asked, Some("only_here"), "{code:?}");
            assert!(job_file(&a).exists());
            assert_eq!(cancel_in_app(&a, ONLY_HERE).await.unwrap(), None);
            assert!(no_job_left(&a), "{code:?}");
            assert_eq!(server.contents(), copy);
            server.recover();
        }
    }

    // Hier lässt er sich nicht löschen: Dann bleibt er, und mit ihm die Sperre.
    server.dav().cut = Some(Cut::Before);
    job_in(&a, Phase::Copy);
    let tmp = job_file(&a).with_extension("tmp");
    std::fs::remove_file(&tmp).unwrap();
    std::fs::create_dir(&tmp).unwrap();
    let result = cancel_in_app(&a, ONLY_HERE).await;
    assert!(matches!(result, Err(AppError::StorageError(_))));
    assert!(phase(&a).is_some());
    // Vor dem Anspruch braucht es keinen Server, dann hilft auch die Rückfrage nicht.
    let job = Migration {
        phase: Phase::Prepared,
        ..new_job(&a)
    };
    std::fs::write(job_file(&a), serde_json::to_vec(&job).unwrap()).unwrap();
    let result = cancel_in_app(&a, NOTHING).await;
    assert!(matches!(result, Err(AppError::StorageError(_))));
    std::fs::remove_dir(&tmp).unwrap();

    // Die Einstellungen zeigen woanders hin oder sind weg, und den alten Server gibt es nicht mehr.
    server.dav().requests.clear();
    let settings = a.app.handle().store("settings.json").unwrap();
    for change in [Some("elsewhere"), None] {
        job_in(&a, Phase::Copy);
        match change {
            Some(folder) => settings.set("sync_folder", folder),
            None => settings.delete("server_url"),
        }
        let asked = cancel_in_app(&a, NOTHING).await.unwrap();
        assert_eq!(asked, Some("only_here"), "{change:?}");
        assert_eq!(cancel_in_app(&a, ONLY_HERE).await.unwrap(), None);
        assert!(no_job_left(&a), "{change:?}");
    }
    assert_eq!(server.dav().requests, [""; 0]);

    // Danach geht es mit einem anderen Server weiter, samt allen Notizen.
    let elsewhere = Server::start().await;
    let to = credentials(elsewhere.http.uri(), "u", "p");
    settings.set("sync_folder", "notes");
    crate::save_credentials(to.clone(), a.handle())
        .await
        .unwrap();
    crate::migrate_to_new_target(a.handle()).await.unwrap();
    connect_at_start(&a, &elsewhere).await;
    let path = format!("/notes/{id}.json");
    until("the new server", || {
        elsewhere.dav().files.contains_key(&path)
    })
    .await;
}

// ── Verschlüsselung ausschalten ─────────────────────────────────────────────

/// Dieses Bild kam erst dazu, als schon verschlüsselt war.
const IMAGE_FRESH: &str = "fresh.png";
const DELETE_NOTES: &str = "DELETE /notes-e2ee/";
const LIST_NOTES: &str = "PROPFIND /notes-e2ee/";

/// Beide Geräte verschlüsseln, und seitdem hat sich einiges geändert. Der Klartext liegt noch da wie davor.
async fn encrypted_world(server: Server) -> World {
    let mut world = World::on(server).await;
    turn_on(&world.desktop).await.unwrap();
    both_agree(&world, "turned on").await;
    let phone = &world.phone;
    phone.edit(world.id("Plain"), "typed while encrypted").await;
    phone.create_folder("Ideas", false).await;
    phone.move_to(world.id("List"), Some("Ideas")).await;
    phone.purge(world.id("Phone types")).await;
    assets::save_asset(phone.app.handle(), IMAGE_FRESH, b"fresh pixels").unwrap();
    let fresh = phone.write("Fresh", Some("Ideas")).await;
    phone
        .edit(&fresh, &format!("![](.assets/{IMAGE_FRESH})"))
        .await;
    for device in [phone, &world.desktop, phone] {
        assert!(device.sync().await.gate_error.is_none());
    }
    world.ids.insert("Fresh", fresh);
    world.server.dav().requests.clear();
    world
}

/// „Turn off" bis zum Ende: prüfen, zurückschreiben, danach der normale Sync. Sonst der Grund, wie ihn die
/// Oberfläche zeigt.
async fn turn_off(device: &Device) -> Result<(), String> {
    let app = device.app.handle();
    let checked = e2ee_migration::turn_off(app).await;
    checked.map_err(|e| e.to_string())?;
    let outcome = crate::scheduler::run(app, false).await;
    match device.e2ee_status().migration {
        Some(halted) => Err(halted.error.expect("halted without a reason")),
        None => outcome.map(drop).map_err(|e| e.to_string()),
    }
}

/// Zurück im Klartext: jede Notiz genau einmal an ihrem Platz, so wie der Desktop sie kennt, dazu alle Bilder
/// und die gemeinsamen Dateien.
fn check_plain(world: &World, context: &str) {
    let server = &world.server;
    let mut files = plain_files(server);
    let marker = server.dav().files.contains_key(MARKER);
    assert!(!marker, "{context}: still encrypted");

    let app = world.desktop.app.handle();
    let private: Vec<String> = own_state(&world.desktop)
        .into_iter()
        .map(|n| n.id)
        .collect();
    let json = |note: &Note| {
        let shared = e2ee::with_status(note, SyncStatus::Synced);
        serde_json::to_value(shared).unwrap()
    };
    let mut expected = BTreeMap::new();
    for note in local_store::list_notes(app) {
        if !private.contains(&note.id) {
            let folder = note.folder_name.as_ref().map(|f| format!("{f}/"));
            let path = format!("/notes/{}{}.json", folder.unwrap_or_default(), note.id);
            expected.insert(path, json(&note));
        }
    }
    let kept = files.remove(&format!("/notes/Private/{}.json", world.id("Kept")));
    assert!(kept.is_some(), "{context}: the copy of another device");
    let notes = files.iter().filter(|(path, _)| is_note_path(path));
    let found: BTreeMap<String, serde_json::Value> = notes
        .map(|(path, body)| (path.clone(), json(&serde_json::from_slice(body).unwrap())))
        .collect();
    assert_eq!(found, expected, "{context}");

    for (name, pixels) in [
        (IMAGE_HERE, "pixels here"),
        (IMAGE_THERE, "pixels there"),
        (IMAGE_FRESH, "fresh pixels"),
    ] {
        // Ohne seine Notiz räumt der nächste Sync das Bild weg.
        let unused = name == IMAGE_FRESH && world.desktop.find(world.id("Fresh")).is_none();
        let image = files.get(&format!("/notes-assets/{name}"));
        let complete = image == Some(&pixels.as_bytes().to_vec());
        assert!(complete || unused, "{context}: {name}");
    }
    let folders = String::from_utf8(files["/notes/folders.json"].clone()).unwrap();
    let folders = folders::parse_folders_json(&folders);
    for name in ["Work", "Ideas"] {
        assert!(folders.iter().any(|f| f.name == name), "{context}: {name}");
    }
    let ledger: DeletionLedger = serde_json::from_slice(&files["/notes/deletions.json"]).unwrap();
    let deleted = |title: &str| ledger.deleted_notes.iter().any(|r| r.id == world.id(title));
    for title in ["Purged", "Phone types"] {
        assert!(deleted(title), "{context}: {title} could come back");
    }
    for (path, body) in &files {
        let text = String::from_utf8_lossy(body).to_lowercase();
        assert!(!text.contains("secret"), "{context}: {path}");
    }
}

/// Nach dem Ausschalten: Das Handy fragt erst nach, dann haben beide denselben Stand.
async fn both_plain(world: &World, context: &str) {
    let summary = world.desktop.sync().await;
    assert!(summary.gate_error.is_none(), "{context}");
    let locked = world.phone.sync().await.gate_error;
    assert!(
        matches!(locked, Some(AppError::E2eeMarkerGone)),
        "{context}: {locked:?}"
    );
    world.phone.leave().await.unwrap();
    same_notes(world, context).await;
}

#[tokio::test]
async fn turning_off_writes_everything_back_and_deletes_the_encrypted_copy_last() {
    let world = encrypted_world(Server::start().await).await;
    let (server, desktop) = (&world.server, &world.desktop);
    let own = own_state(desktop);
    activity_log::clear_local(desktop.app.handle());
    turn_off(desktop).await.unwrap();

    let changes = server.take_changes();
    let at = |r: &str| changes.iter().position(|c| c == r).expect(r);
    let removed = at(DELETE_NOTES);
    assert_eq!(at("DELETE /notes-e2ee-assets/"), removed + 1);
    // Bilder vor den Notizen, die sie zeigen. Neu geschrieben wird nur, was sich geändert hat.
    let before = &changes[..removed];
    let part = |r: &String| match r {
        r if r.starts_with("MKCOL") => 0,
        r if r.contains("-assets/") => 1,
        r if r.contains("folders.json") => 3,
        r if r.contains("deletions.json") => 4,
        r if r.starts_with("PUT") => 2,
        _ => 5,
    };
    assert!(before.iter().map(part).is_sorted(), "{before:?}");
    let written = before.iter().filter(|r| part(r) == 2).count();
    // „Plain“, „List“, „Fresh“ und was der Desktop erst beim Einschalten hochlud: „Typed“ und „New“.
    assert_eq!(written, 5, "{before:?}");
    let images = before.iter().filter(|r| part(r) == 1).count();
    assert_eq!(images, 2, "only the ones that are missing: {before:?}");
    // Und danach lädt niemand etwas noch einmal hoch.
    let after = changes[removed + 2..].iter();
    assert_eq!(after.filter(|r| !r.starts_with("MKCOL")).count(), 0);

    let (dirs, files) = server.contents();
    let mut left = dirs.iter().chain(files.keys());
    assert!(!left.any(|p| p.contains("e2ee")), "{dirs:?}");
    check_plain(&world, "off");
    assert_eq!(own_state(desktop), own);
    everything_kept(&world, "off");
    assert_eq!(conflicts(desktop), [""; 0]);
    assert_eq!(desktop.e2ee_status(), e2ee::Status::default());
    assert!(!desktop.dir.join("e2ee_key.json").exists());
    assert_eq!(log_of(desktop), [Op::EncryptionOff]);
    both_plain(&world, "off").await;

    // Und wieder ein, ohne Rückfrage zu einem Rest.
    turn_on(desktop).await.unwrap();
    assert!(desktop.sync().await.gate_error.is_none());
    phone_joins(&world.phone).await.unwrap();
    same_notes(&world, "on again").await;
    everything_kept(&world, "on again");
}

#[tokio::test]
async fn an_abort_while_turning_off_loses_nothing() {
    let first = encrypted_world(Server::start().await).await;
    let base = first.base();
    let requests = {
        let world = base.world().await;
        turn_off(&world.desktop).await.unwrap();
        let requests = world.server.dav().requests.clone();
        requests
    };
    let total = requests.len();
    let is_put = |n: usize| requests.get(n).is_some_and(|r| r.starts_with("PUT"));
    let every_n = |fault| {
        let sensible = move |n: &usize| !matches!(fault, Fault::Cut(Cut::Half)) || is_put(*n);
        (0..total).filter(sensible).map(move |n| (n, fault))
    };
    let mut cases: Vec<(usize, Fault)> = CUTS.into_iter().flat_map(every_n).collect();
    cases.extend(["local.tmp", "sync_state.tmp"].map(|file| (0, Fault::Full(file))));
    base.for_each(&cases, async |mut world, &(n, fault)| {
        let request = requests.get(n);
        let context = format!("{fault:?} at {n} of {total}, {request:?}");
        let before = decrypted(&world.server);
        fault.arm(&world, n);
        let result = turn_off(&world.desktop).await;
        world.server.recover();
        // Solange der Marker da ist, ist dort nichts passiert. Fehlt er, ist der Klartext vollständig.
        let on = world.server.dav().files.contains_key(MARKER);
        if on {
            assert!(result.is_err(), "{context}");
            assert_eq!(decrypted(&world.server), before, "{context}");
        } else {
            check_plain(&world, &context);
        }

        world.desktop = world.desktop.restarted(&world.server);
        let desktop = &world.desktop;
        assert_eq!(desktop.e2ee_status().migration, None, "{context}");
        if on {
            // Es geht verschlüsselt weiter. Was jetzt gelöscht oder verschoben wird, liegt vielleicht schon
            // lesbar da und darf beim nächsten Versuch nicht wiederkommen.
            assert!(desktop.sync().await.gate_error.is_none(), "{context}");
            desktop.edit(world.id("Plain"), "after the abort").await;
            desktop.move_to(world.id("New"), None).await;
            desktop.move_to(world.id("New"), Some("Work")).await;
            desktop.move_to(world.id("List"), Some("Work")).await;
            desktop.purge(world.id("Fresh")).await;
            turn_off(desktop).await.expect(&context);
            assert_eq!(desktop.get(world.id("Plain")).content, "after the abort");
            assert!(desktop.find(world.id("Fresh")).is_none(), "{context}");
        } else if desktop.e2ee_status().encrypted {
            let locked = desktop.sync().await.gate_error;
            let asks = matches!(locked, Some(AppError::E2eeMarkerGone));
            assert!(asks, "{context}: {locked:?}");
            desktop.leave().await.unwrap();
        }
        assert!(desktop.sync().await.gate_error.is_none(), "{context}");
        check_plain(&world, &context);
        both_plain(&world, &context).await;
        everything_kept(&world, &context);
        check_plain(&world, &context);
    });
}

/// Schreibt, was ein zweites Gerät gerade schreibt: eine Änderung, eine neue Notiz, eine endgültige Löschung.
fn phone_writes(dav: &mut Dav, ids: &HashMap<&'static str, String>) {
    let key = vector_marker().1;
    let path = |id: &str| format!("/notes-e2ee/{id}.json");
    let seal = |note: &Note| {
        let body = serde_json::to_vec(note).unwrap();
        crypto::seal(&key, &crypto::note_context(&note.id), &body).unwrap()
    };
    let other = path(&ids["Other"]);
    let context = crypto::note_context(&ids["Other"]);
    let body = crypto::open(&key, &context, &dav.files[&other].0).unwrap();
    let mut note: Note = serde_json::from_slice(&body).unwrap();
    note.content = "from the phone".to_string();
    note.updated_at = chrono::Utc::now().timestamp_millis();
    note.content_updated_at = Some(note.updated_at);
    dav.put(&other, seal(&note));

    let mut late = Note::new("Late".to_string(), "phone".to_string());
    late.folder_name = Some("Phone".to_string());
    dav.put(&path(&late.id), seal(&late));

    dav.files.remove(&path(&ids["Fresh"]));
    let ledger = crypto::open(&key, crypto::DELETIONS, &dav.files[LEDGER].0).unwrap();
    let mut ledger: DeletionLedger = serde_json::from_slice(&ledger).unwrap();
    ledger.deleted_notes.push(crate::models::DeletionRecord {
        id: ids["Fresh"].clone(),
        deleted_at: chrono::Utc::now().timestamp_millis(),
        device_id: "phone".to_string(),
    });
    let ledger = serde_json::to_vec(&ledger).unwrap();
    let sealed = crypto::seal(&key, crypto::DELETIONS, &ledger).unwrap();
    dav.put(LEDGER, sealed);
}

#[tokio::test]
async fn what_another_device_writes_while_turning_off_comes_along() {
    let first = encrypted_world(Server::start().await).await;
    let base = first.base();
    let requests = {
        let world = base.world().await;
        turn_off(&world.desktop).await.unwrap();
        let requests = world.server.dav().requests.clone();
        requests
    };
    // Bis zum letzten Blick in den Ordner. Danach folgen bis zum DELETE nur noch wenige kleine Anfragen.
    let removed = requests.iter().position(|r| r == DELETE_NOTES).unwrap();
    let before = requests[..removed].iter();
    let last = before.rev().position(|r| r == LIST_NOTES).unwrap();
    assert!(last <= 4, "{requests:?}");
    let last = removed - 1 - last;
    let cases: Vec<usize> = (0..=last).collect();
    base.for_each(&cases, async |world, &n| {
        let context = format!("at {n} of {last}, {}", requests[n]);
        let ids = world.ids.clone();
        world
            .server
            .after_requests(n, move |dav| phone_writes(dav, &ids));
        turn_off(&world.desktop).await.expect(&context);

        let other = world.desktop.get(world.id("Other"));
        assert_eq!(other.content, "from the phone", "{context}");
        assert!(world.desktop.find(world.id("Fresh")).is_none(), "{context}");
        let notes = local_store::list_notes(world.desktop.app.handle());
        let late = notes.iter().find(|n| n.title == "Late").expect(&context);
        assert_eq!(late.folder_name.as_deref(), Some("Phone"), "{context}");
        everything_kept(&world, &context);
        check_plain(&world, &context);
        both_plain(&world, &context).await;
    });
}

/// Ohne Obergrenze liefe es ewig, und ohne Vergleich ginge die letzte Änderung verloren.
#[tokio::test]
async fn a_device_that_never_stops_writing_keeps_encryption_on() {
    fn keep_writing(dav: &mut Dav, ids: &HashMap<&'static str, String>) {
        phone_writes(
            dav,
            &HashMap::from([("Other", ids["Other"].clone()), ("Fresh", "x".into())]),
        );
        let ids = ids.clone();
        let again: Hook = Box::new(move |dav| keep_writing(dav, &ids));
        dav.during.insert(LIST_NOTES.to_string(), again);
    }
    let world = encrypted_world(Server::start().await).await;
    keep_writing(&mut world.server.dav(), &world.ids);
    let error = turn_off(&world.desktop).await.unwrap_err();
    assert_eq!(error, AppError::E2eeBusy.to_string());
    assert!(!world
        .server
        .take_writes()
        .contains(&DELETE_NOTES.to_string()));
    world.server.dav().during.clear();
    assert!(world.desktop.e2ee_status().encrypted);

    turn_off(&world.desktop).await.unwrap();
    check_plain(&world, "afterwards");
    both_plain(&world, "afterwards").await;
}

#[tokio::test]
async fn working_on_while_turning_off_is_kept() {
    let first = encrypted_world(Server::start().await).await;
    let base = first.base();
    let total = {
        let world = base.world().await;
        turn_off(&world.desktop).await.unwrap();
        let total = world.server.dav().requests.len();
        total
    };
    let cases: Vec<usize> = (0..total).collect();
    base.for_each(&cases, async |world, &n| {
        let context = format!("at {n} of {total}");
        let (app, ids) = (world.desktop.handle(), world.ids.clone());
        world
            .server
            .after_requests(n, move |_| keep_working(&app, &ids));
        // Kam es noch vor dem ersten Sync, ist danach etwas offen, und der Nutzer versucht es noch einmal.
        if let Err(error) = turn_off(&world.desktop).await {
            assert!(error.contains("not uploaded yet"), "{context}: {error}");
            turn_off(&world.desktop).await.expect(&context);
        }
        both_plain(&world, &context).await;
        work_is_kept(&world, &context);
        let files = plain_files(&world.server);
        for (path, body) in files {
            let text = String::from_utf8_lossy(&body).to_lowercase();
            assert!(!text.contains("secret"), "{context}: {path}");
        }
    });
}

#[tokio::test]
async fn turning_off_is_refused_with_open_conflicts_changes_or_unreadable_notes() {
    let (server, desktop, phone, id) = joined_desktop().await;
    desktop.save_target(&server);
    let refused = async |what: &str| {
        let plain = plain_files(&server);
        let error = crate::turn_off_encryption(desktop.handle()).await;
        let error = error.expect_err(what);
        assert_eq!(desktop.e2ee_status().migration, None, "{what}");
        assert!(desktop.e2ee_status().encrypted, "{what}");
        assert_eq!(plain_files(&server), plain, "{what}");
        error.to_string()
    };

    // Ohne Verbindung passiert nichts.
    server.dav().cut = Some(Cut::Before);
    assert!(refused("no answer").await.starts_with("Network error"));
    server.recover();

    let path = format!("/notes-e2ee/{id}.json");
    desktop.edit(&id, "not there yet").await;
    server.fail(&format!("PUT {path}"), 507);
    let error = refused("an open change").await;
    let expected = AppError::E2eeNotUploaded("\"Note\"".to_string());
    assert_eq!(error, expected.to_string());
    server.recover();

    phone.edit(&id, "phone").await;
    phone.sync().await;
    let error = refused("a conflict").await;
    let expected = AppError::E2eeConflicts("\"Note\"".to_string());
    assert_eq!(error, expected.to_string());
    desktop.resolve(&id, "keep_mine").await.unwrap();

    desktop.sync().await;
    let sealed = server.dav().files[&path].0.clone();
    server.dav().put(&path, b"broken".to_vec());
    let error = refused("an unreadable note").await;
    let expected = AppError::E2eeUnreadable("\"Note\"".to_string());
    assert_eq!(error, expected.to_string());
    server.dav().put(&path, sealed);

    // Im nur lokalen Ordner gibt es nichts hochzuladen, das hält nichts auf.
    desktop.create_folder("Private", true).await;
    desktop.write("Private", Some("Private")).await;
    turn_off(&desktop).await.unwrap();
    let note = server.note_at(&format!("/notes/Work/{id}.json"));
    assert_eq!(note.content, "not there yet");
    // Noch einmal ist nichts mehr zu tun.
    server.take_changes();
    turn_off(&desktop).await.unwrap();
    assert_eq!(server.take_writes(), [""; 0]);
}

/// Sie wären auch verschlüsselt weg. Andere Geräte haben sie vielleicht noch und laden sie dann hoch.
#[tokio::test]
async fn missing_and_broken_images_are_skipped() {
    let world = encrypted_world(Server::start().await).await;
    let app = world.desktop.app.handle();
    let path = |name: &str| format!("/notes-e2ee-assets/{name}");
    for name in [IMAGE_FRESH, IMAGE_HERE] {
        assets::delete_local(app, name);
    }
    world.server.dav().files.remove(&path(IMAGE_FRESH));
    world
        .server
        .dav()
        .put(&path(IMAGE_HERE), b"broken".to_vec());
    turn_off(&world.desktop).await.unwrap();
    let files = plain_files(&world.server);
    let images = files.keys().filter(|p| p.starts_with("/notes-assets/"));
    let images: Vec<&String> = images.collect();
    assert_eq!(images, [&format!("/notes-assets/{IMAGE_THERE}")]);

    both_plain(&world, "off").await;
    check_plain(&world, "the phone still has them");
}

/// Aus der Klartext-Zeit liegt ein Bild nur halb da. Der Vergleich der Größe merkt es.
#[tokio::test]
async fn an_image_that_was_only_half_there_is_written_again() {
    let world = encrypted_world(Server::start().await).await;
    let path = format!("/notes-assets/{IMAGE_THERE}");
    cut_in_half(&mut world.server.dav(), &path);
    turn_off(&world.desktop).await.unwrap();
    check_plain(&world, "off");
}

#[tokio::test]
async fn turning_off_works_without_etags_times_and_sizes() {
    let server = Server::start().await;
    server.dav().no_etags = true;
    let world = encrypted_world(server).await;
    turn_off(&world.desktop).await.unwrap();
    check_plain(&world, "no etags");
    everything_kept(&world, "no etags");
    both_plain(&world, "no etags").await;
}

/// Klartext, den hier niemand kennt: Von vor dem Marker ist er überholt, danach hat ihn jemand geschrieben, der
/// die Verschlüsselung nicht mitbekam.
#[tokio::test]
async fn unknown_plaintext_is_removed_only_if_it_is_older_than_the_marker() {
    let (server, a, _id) = plain_desktop().await;
    let mut old = Note::new("Old".to_string(), "x".to_string());
    turn_on(&a).await.unwrap();
    a.sync().await;
    let json = |note: &Note| serde_json::to_vec(note).unwrap();
    let path = |note: &Note| format!("/notes/Gone/{}.json", note.id);
    old.folder_name = Some("Gone".to_string());
    server.dav().dirs.insert("/notes/Gone/".to_string());
    {
        let mut dav = server.dav();
        let marker = dav.files[MARKER].0.clone();
        dav.put(&path(&old), json(&old));
        dav.put(MARKER, marker);
    }
    turn_off(&a).await.unwrap();
    assert!(a.find(&old.id).is_none());
    // Sonst zeigte die Seitenleiste anderer Geräte einen leeren Ordner.
    assert!(!server.dav().dirs.contains("/notes/Gone/"));

    turn_on(&a).await.unwrap();
    a.sync().await;
    let late = Note::new("Late".to_string(), "x".to_string());
    server.dav().dirs.insert("/notes/Gone/".to_string());
    server.dav().put(&path(&late), json(&late));
    turn_off(&a).await.unwrap();
    assert_eq!(a.get(&late.id).folder_name.as_deref(), Some("Gone"));
}

/// Unter Windows und macOS ist „Work" derselbe Ordner wie „work": Dort wäre die vermeintlich alte Datei die
/// gerade geschriebene.
#[tokio::test]
async fn a_folder_renamed_only_in_case_keeps_its_notes() {
    for fold_case in [false, true] {
        let (server, a, id) = plain_desktop().await;
        a.create_folder("work", false).await;
        a.move_to(&id, Some("work")).await;
        a.sync().await;
        a.sync().await;
        turn_on(&a).await.unwrap();
        a.sync().await;
        // Umbenannt hat ein anderes Gerät, der Desktop selbst lässt das nicht zu.
        a.edit(&id, "renamed").await;
        let mut note = a.get(&id);
        note.folder_name = Some("Work".to_string());
        local_store::put_note(a.app.handle(), &note);
        a.sync().await;
        server.dav().fold_case = fold_case;
        server.take_changes();

        turn_off(&a).await.unwrap();
        // Sonst wäre sie einen Moment lang nirgends, der Sync danach lüde sie nur von hier wieder hoch.
        let removed = format!("DELETE /notes/work/{id}.json");
        assert_eq!(server.take_writes().contains(&removed), !fold_case);
        let folder = if fold_case { "work" } else { "Work" };
        let path = format!("/notes/{folder}/{id}.json");
        assert_eq!(server.notes(), [path.clone()], "{fold_case}");
        assert_eq!(server.note_at(&path).content, "renamed");
        a.sync().await;
        assert!(a.get(&id).trashed_at.is_none());
        assert_eq!(a.get(&id).content, "renamed");
    }
}

/// Der Server bestätigt, hat aber nur die Hälfte oder etwas anderes in richtiger Länge. Solange das so ist,
/// bleibt der verschlüsselte Ordner.
#[tokio::test]
async fn a_file_written_back_damaged_keeps_the_encrypted_copy() {
    type Damage = fn(&mut Dav, &str);
    fn garble(dav: &mut Dav, path: &str) {
        dav.files.get_mut(path).unwrap().0[0] = b'!';
    }
    fn keep_damaging(dav: &mut Dav, path: String, damage: Damage) {
        let again = path.clone();
        let hook: Hook = Box::new(move |dav| {
            damage(dav, &again);
            keep_damaging(dav, again, damage);
        });
        dav.during.insert(format!("GET {path}"), hook);
    }
    let first = encrypted_world(Server::start().await).await;
    let base = first.base();
    let note = format!("/notes/Ideas/{}.json", first.id("Fresh"));
    let image = format!("/notes-assets/{IMAGE_FRESH}");
    let cases: [(String, Damage); 4] = [
        (note.clone(), cut_in_half),
        (note, garble),
        (image.clone(), cut_in_half),
        (image, garble),
    ];
    for (path, damage) in cases {
        let world = base.world().await;
        let damaged = path.clone();
        let hook: Hook = Box::new(move |dav| damage(dav, &damaged));
        let read = format!("GET {path}");
        world.server.dav().during.insert(read, hook);
        turn_off(&world.desktop).await.unwrap();
        let writes = world.server.take_writes();
        let removed = writes.iter().position(|r| r == DELETE_NOTES).unwrap();
        let put = format!("PUT {path}");
        let puts = writes[..removed].iter().filter(|r| **r == put).count();
        assert_eq!(puts, 2, "{writes:?}");
        check_plain(&world, &path);

        let world = base.world().await;
        keep_damaging(&mut world.server.dav(), path, damage);
        let error = turn_off(&world.desktop).await.unwrap_err();
        assert!(error.contains("still incomplete"), "{error}");
        let writes = world.server.take_writes();
        assert!(!writes.contains(&DELETE_NOTES.to_string()));
        assert!(world.desktop.e2ee_status().encrypted);
    }
}

/// Der Marker eines anderen Geräts, oder er ist weg: Dann gilt die normale Sperre, und gelöscht wird nichts.
#[tokio::test]
async fn a_marker_replaced_or_removed_meanwhile_deletes_nothing() {
    let first = encrypted_world(Server::start().await).await;
    let base = first.base();
    let requests = {
        let world = base.world().await;
        turn_off(&world.desktop).await.unwrap();
        let requests = world.server.dav().requests.clone();
        requests
    };
    let removed = requests.iter().position(|r| r == DELETE_NOTES).unwrap();
    let cases = |foreign| (0..removed).map(move |n| (n, foreign));
    let cases: Vec<(usize, bool)> = [false, true].into_iter().flat_map(cases).collect();
    base.for_each(&cases, async |world, &(n, foreign)| {
        let context = format!("at {n} of {removed}, foreign: {foreign}");
        world.server.after_requests(n, move |dav| {
            if foreign {
                dav.put(MARKER, foreign_marker().0.into_bytes());
            } else {
                dav.files.remove(MARKER);
            }
        });
        turn_off(&world.desktop).await.expect_err(&context);
        let mut left = decrypted(&world.server);
        left.retain(|path, _| path != LEDGER);
        assert!(left.len() > 10, "{context}: {left:?}");
        let status = world.desktop.e2ee_status();
        assert_eq!(status.migration, None, "{context}");
        let expected = if foreign {
            "e2ee_active"
        } else {
            "e2ee_marker_gone"
        };
        assert_eq!(status.blocked.as_deref(), Some(expected), "{context}");
    });
}

/// Geht der DELETE nur halb durch, hielte jedes Gerät den Rest für den gültigen Stand und die fehlenden Notizen
/// für gelöscht.
#[tokio::test]
async fn a_failing_delete_never_leaves_half_a_folder_in_use() {
    let first = encrypted_world(Server::start().await).await;
    let base = first.base();

    // Nur die Antwort ging verloren.
    let world = base.world().await;
    world
        .server
        .dav()
        .lost
        .insert(DELETE_NOTES.to_string(), None);
    turn_off(&world.desktop).await.unwrap();
    check_plain(&world, "lost answer");

    // Ein Teil ist weg, den Rest darf der Server nicht löschen.
    let world = base.world().await;
    let half: Hook = Box::new(|dav| {
        let notes = dav
            .files
            .keys()
            .filter(|p| p.starts_with("/notes-e2ee/") && is_note_path(p));
        let half: Vec<String> = notes.step_by(2).cloned().collect();
        dav.files.retain(|p, _| !half.contains(p));
    });
    world
        .server
        .dav()
        .during
        .insert(DELETE_NOTES.to_string(), half);
    world.server.fail(DELETE_NOTES, 500);
    turn_off(&world.desktop).await.unwrap();
    check_plain(&world, "half deleted");
    everything_kept(&world, "half deleted");
    both_plain(&world, "half deleted").await;

    // Es lässt sich gar nichts löschen. Dann bleibt es an, und der nächste Versuch macht weiter.
    let world = base.world().await;
    let before = decrypted(&world.server);
    world.server.fail(DELETE_NOTES, 403);
    world.server.fail(&format!("DELETE {MARKER}"), 403);
    let error = turn_off(&world.desktop).await.unwrap_err();
    assert!(error.contains("403"), "{error}");
    assert_eq!(decrypted(&world.server), before);
    assert!(world.desktop.sync().await.gate_error.is_none());
    everything_kept(&world, "refused");
    world.server.recover();
    turn_off(&world.desktop).await.unwrap();
    check_plain(&world, "allowed again");

    // Von den verschlüsselten Bildern liest niemand mehr, das hält nichts auf.
    let world = base.world().await;
    world.server.fail("DELETE /notes-e2ee-assets/", 403);
    turn_off(&world.desktop).await.unwrap();
    check_plain(&world, "images left");
}

#[tokio::test]
async fn turning_off_in_the_app_shows_its_progress_and_finishes_by_itself() {
    let world = encrypted_world(Server::start().await).await;
    let desktop = &world.desktop;
    let events: Arc<Mutex<Vec<serde_json::Value>>> = Arc::default();
    let heard = events.clone();
    desktop.app.listen("e2ee-progress", move |event| {
        let payload = serde_json::from_str(event.payload()).unwrap();
        heard.lock().unwrap().push(payload);
    });
    crate::turn_off_encryption(desktop.handle()).await.unwrap();
    // Schon jetzt ist es zu sehen, und der Sync gilt nicht als gesperrt.
    let status = crate::e2ee_status(desktop.handle()).await.unwrap();
    if let Some(running) = status.migration {
        assert!(running.off && running.running);
        assert_eq!(status.blocked, None);
    }
    until("the end", || !desktop.e2ee_status().encrypted).await;
    let lock = desktop.app.state::<SyncLockState>();
    drop(lock.0.lock().await);
    check_plain(&world, "off");
    assert_eq!(desktop.e2ee_status(), e2ee::Status::default());

    let mut events = std::mem::take(&mut *events.lock().unwrap());
    assert_eq!(events.pop(), Some(serde_json::Value::Null));
    assert!(events
        .iter()
        .all(|e| e["off"] == true && e["running"] == true));
    assert!(events.iter().all(|e| e["error"].is_null()));
    let mut phases: Vec<&str> = events
        .iter()
        .map(|e| e["phase"].as_str().unwrap())
        .collect();
    phases.dedup();
    assert_eq!(phases, ["SOURCE", "COPY", "VERIFY", "PUBLISH"]);
    for phase in ["COPY", "VERIFY"] {
        let steps = events.iter().filter(|e| e["phase"] == phase);
        let steps: Vec<(u64, u64)> = steps
            .map(|e| (e["done"].as_u64().unwrap(), e["total"].as_u64().unwrap()))
            .collect();
        let total = steps[0].1;
        assert!(
            total > 10 && steps.iter().all(|s| s.1 == total),
            "{steps:?}"
        );
        assert!(steps.is_sorted(), "{steps:?}");
        assert_eq!(steps.last(), Some(&(total, total)), "{phase}");
    }
}

#[tokio::test]
async fn a_failure_while_turning_off_stays_until_it_is_dismissed_or_repeated() {
    let world = encrypted_world(Server::start().await).await;
    let desktop = &world.desktop;
    let put = format!("PUT /notes/{}.json", world.id("Plain"));
    world.server.fail(&put, 507);
    activity_log::clear_local(desktop.app.handle());
    let error = turn_off(desktop).await.unwrap_err();
    assert!(error.contains("507 "), "{error}");
    let halted = desktop.e2ee_status();
    let shown = halted.migration.clone().unwrap();
    assert!(shown.off && !shown.running);
    // Verschlüsselt geht es normal weiter, und von selbst versucht es niemand noch einmal.
    assert_eq!((halted.encrypted, halted.blocked), (true, None));
    assert_eq!(log_of(desktop), [Op::SyncFail]);
    world.server.take_changes();
    desktop
        .edit(world.id("Plain"), "typed after the stop")
        .await;
    crate::sync(desktop.handle()).await.unwrap();
    let written = world.server.take_writes();
    let edited = format!("PUT /notes-e2ee/{}.json", world.id("Plain"));
    assert!(written.contains(&edited), "{written:?}");
    assert!(
        !written.iter().any(|r| r.contains(" /notes/")),
        "{written:?}"
    );
    assert_eq!(desktop.e2ee_status().migration, Some(shown));

    // „Try again“, und schon die Prüfung scheitert: Dann gilt dieser Grund.
    world.server.dav().cut = Some(Cut::Before);
    let error = turn_off(desktop).await.unwrap_err();
    assert!(error.starts_with("Network error"), "{error}");
    let shown = desktop.e2ee_status().migration.unwrap();
    assert!(!shown.running);
    assert_eq!(shown.error, Some(error));
    // „Cancel“ geht auch ohne Verbindung.
    assert_eq!(cancel_in_app(desktop, NOTHING).await.unwrap(), None);
    assert_eq!(desktop.e2ee_status().migration, None);
    assert!(desktop.e2ee_status().encrypted);

    world.server.recover();
    turn_off(desktop).await.unwrap();
    check_plain(&world, "repeated");
}

/// Der Grund gehört zum alten Ziel.
#[tokio::test]
async fn a_halt_while_turning_off_is_gone_with_the_target() {
    let world = encrypted_world(Server::start().await).await;
    let desktop = &world.desktop;
    let put = format!("PUT /notes/{}.json", world.id("Plain"));
    world.server.fail(&put, 507);
    turn_off(desktop).await.unwrap_err();
    // Dasselbe Ziel, etwa mit neuem Passwort: Danach soll „Try again“ noch da sein.
    let same = credentials(world.server.http.uri(), "u", "new");
    crate::save_credentials(same.clone(), desktop.handle())
        .await
        .unwrap();
    assert!(connect(desktop, same, "notes").await.unwrap());
    assert!(desktop.e2ee_status().migration.is_some());
    crate::migrate_to_new_target(desktop.handle())
        .await
        .unwrap();
    assert_eq!(desktop.e2ee_status().migration, None);
}

#[tokio::test]
async fn cancelling_and_offline_mode_stop_turning_off() {
    let world = encrypted_world(Server::start().await).await;
    let (server, desktop) = (&world.server, &world.desktop);
    let before = decrypted(server);
    let put = format!("PUT /notes/{}.json", world.id("Plain"));

    e2ee_migration::turn_off(desktop.app.handle())
        .await
        .unwrap();
    let action = async {
        // Mit einem anderen Ziel schriebe der Abschluss dessen Stand hier hinein.
        let elsewhere = credentials("http://elsewhere".to_string(), "u", "p");
        let refused = crate::save_credentials(elsewhere, desktop.handle()).await;
        assert!(matches!(refused, Err(AppError::E2eeTurningOff)));
        let refused = crate::migrate_to_new_target(desktop.handle()).await;
        assert!(matches!(refused, Err(AppError::E2eeTurningOff)));
        // Das neue Passwort dagegen darf jederzeit hinein.
        let same = credentials(server.http.uri(), "u", "p");
        crate::save_credentials(same, desktop.handle())
            .await
            .unwrap();
        cancel_in_app(desktop, NOTHING).await
    };
    let (outcome, cancelled) = stuck_at(server, desktop, &put, action).await;
    // Der normale Sync folgt gleich.
    assert_eq!(outcome.unwrap(), SyncOutcome::Done);
    assert_eq!(cancelled.unwrap(), None);
    assert_eq!(decrypted(server), before);
    let on = e2ee::Status {
        encrypted: true,
        ..Default::default()
    };
    assert_eq!(desktop.e2ee_status(), on);

    e2ee_migration::turn_off(desktop.app.handle())
        .await
        .unwrap();
    // Was beim ersten Mal noch ankam, wird nicht noch einmal geschrieben.
    let put = format!("PUT /notes/Ideas/{}.json", world.id("List"));
    let (outcome, ()) = stuck_at(server, desktop, &put, desktop.go_offline()).await;
    assert_eq!(outcome.unwrap(), SyncOutcome::Offline);
    assert_eq!(decrypted(server), before);
    assert_eq!(desktop.e2ee_status(), on);
    let refused = crate::turn_off_encryption(desktop.handle()).await;
    assert!(matches!(refused, Err(AppError::NotConnected)));

    desktop.set_setting("offline_mode", false);
    connect_at_start(desktop, server).await;
    let lock = desktop.app.state::<SyncLockState>();
    drop(lock.0.lock().await);
    turn_off(desktop).await.unwrap();
    check_plain(&world, "online again");
    both_plain(&world, "online again").await;
}

// ── Beenden ──────────────────────────────────────────────────────────────────

#[tokio::test]
async fn quitting_waits_until_the_open_note_is_saved() {
    let app = mock_builder().build(mock_context(noop_assets())).unwrap();
    app.manage(crate::SaveReply::default());
    let handle = app.handle();
    let answer = |saved| crate::note_saved(saved, handle.state());

    for saved in [true, false] {
        let (ended, ()) =
            tokio::join!(crate::save_open_note(handle, true), async { answer(saved) });
        assert_eq!(ended, saved);
    }

    // Zweimal auf das X: Nur die letzte Anfrage beendet die App, und erst nach der Antwort.
    let (first, second, ()) = tokio::join!(
        crate::save_open_note(handle, true),
        crate::save_open_note(handle, true),
        async { answer(true) }
    );
    assert_eq!((first, second), (false, true));
}

// ── Abgebrochene Uploads ──────────────────────────────────────────────────────
//
// hacdias/webdav bis v6.0.0 leert beim PUT zuerst die alte Datei. Reißt die Verbindung ab, bleibt liegen, was
// ankam, mit neuem ETag. Regel und Gegenproben sind mit Android abgesprochen.

fn note_path(encrypted: bool, folder: Option<&str>, id: &str) -> String {
    match folder {
        _ if encrypted => format!("/notes-e2ee/{id}.json"),
        Some(folder) => format!("/notes/{folder}/{id}.json"),
        None => format!("/notes/{id}.json"),
    }
}

/// Dieses Gerät synct, und von seinem Upload dieser Datei kommen nur `n` Bytes an. `None`: alle, aber die
/// Antwort geht verloren.
async fn sync_cut_off(server: &Server, device: &Device, path: &str, n: Option<usize>) {
    server.dav().lost.insert(format!("PUT {path}"), n);
    device.sync().await;
    server.recover();
    server.take_writes();
}

fn body_of(server: &Server, path: &str) -> Vec<u8> {
    server.dav().files[path].0.clone()
}

/// A hat die Notiz geändert, beim Upload kamen nur `n` Bytes an.
async fn cut_off(encrypted: bool, n: Option<usize>) -> (Server, Device, Device, String, String) {
    let (server, a, b, id) = shared_in(encrypted, None).await;
    let path = note_path(encrypted, None, &id);
    a.edit(&id, &"from a ".repeat(100)).await;
    sync_cut_off(&server, &a, &path, n).await;
    assert_eq!(a.get(&id).sync_status, SyncStatus::Pending);
    assert!(n.is_none_or(|n| body_of(&server, &path).len() == n));
    (server, a, b, id, path)
}

#[tokio::test]
async fn an_upload_cut_off_is_repeated_and_no_conflict() {
    for encrypted in [false, true] {
        for arrived in [Some(0), Some(4), Some(500), None] {
            for way in ["at once", "restarted", "edited again"] {
                let case = format!("{way}, {arrived:?} bytes, encrypted: {encrypted}");
                let (server, mut a, b, id, path) = cut_off(encrypted, arrived).await;
                // Wer nichts geändert hat, lässt die Datei in Ruhe und behält seinen Text.
                if arrived.is_some() {
                    b.sync().await;
                    assert_eq!(server.take_writes(), [""; 0], "{case}");
                    assert_eq!(b.get(&id).content, "Note text", "{case}");
                }
                match way {
                    // Der Beweis liegt auf der Platte.
                    "restarted" => a = a.restarted(&server),
                    "edited again" => a.edit(&id, "edited again").await,
                    _ => {}
                }
                let summary = a.sync().await;
                assert_eq!(summary.conflicts_detected, 0, "{case}");
                assert_eq!(a.e2ee_status().undecryptable, 0, "{case}");
                let log = activity_log::read_tail(a.app.handle(), 200);
                assert!(log.iter().all(|e| e.op != Op::DecryptFail), "{case}");
                assert_eq!(server.take_writes()[0], format!("PUT {path}"), "{case}");
                let text = a.get(&id).content;
                assert_spared(&server, &a, &b, &id, &text, &case).await;
            }
        }
    }
}

#[tokio::test]
async fn a_moved_note_cut_off_at_its_new_place_leaves_one_file() {
    for then in [Some("Work"), Some("Home"), None] {
        let case = format!("then in {then:?}");
        let (server, a, b, id) = shared_in(false, None).await;
        a.create_folder("Work", false).await;
        a.create_folder("Home", false).await;
        a.move_to(&id, Some("Work")).await;
        let new = note_path(false, Some("Work"), &id);
        sync_cut_off(&server, &a, &new, Some(100)).await;
        assert_eq!(body_of(&server, &new).len(), 100, "{case}");
        // Bis zum nächsten Sync noch einmal verschoben, auch zurück.
        a.move_to(&id, then).await;
        assert_eq!(a.sync().await.conflicts_detected, 0, "{case}");
        assert_spared(&server, &a, &b, &id, "Note text", &case).await;
        assert_eq!(b.get(&id).folder_name.as_deref(), then, "{case}");
    }
}

#[tokio::test]
async fn an_edit_at_the_old_place_wins_against_a_move_cut_off() {
    let (server, a, b, id) = shared_in(false, None).await;
    a.create_folder("Work", false).await;
    a.move_to(&id, Some("Work")).await;
    let new = note_path(false, Some("Work"), &id);
    sync_cut_off(&server, &a, &new, Some(100)).await;
    let mut foreign = b.get(&id);
    foreign.content = "from b".to_string();
    foreign.updated_at += 1;
    let foreign = serde_json::to_vec(&foreign).unwrap();
    server
        .dav()
        .put(&note_path(false, None, &id), foreign.clone());

    a.sync().await;
    assert_eq!(a.get(&id).sync_status, SyncStatus::Conflict);
    assert_eq!(body_of(&server, &note_path(false, None, &id)), foreign);
    // Der eigene Rest steht der fremden Fassung nicht im Weg.
    a.resolve(&id, "use_server").await.unwrap();
    assert_spared(&server, &a, &b, &id, "from b", "server version").await;
}

#[tokio::test]
async fn a_note_purged_after_its_upload_was_cut_off_is_gone_everywhere() {
    for encrypted in [false, true] {
        for arrived in [Some(0), Some(500), None] {
            let case = format!("{arrived:?} bytes, encrypted: {encrypted}");
            let (server, a, b, id, _) = cut_off(encrypted, arrived).await;
            a.purge(&id).await;
            assert_gone(&server, &a, &b, &id, &case).await;
        }
    }
}

#[tokio::test]
async fn a_folder_deleted_after_an_upload_in_it_was_cut_off_keeps_the_note() {
    let (server, a, b, id) = shared_in(false, Some("Work")).await;
    a.edit(&id, "from a").await;
    let path = note_path(false, Some("Work"), &id);
    sync_cut_off(&server, &a, &path, Some(100)).await;
    a.delete_folder("Work", true).await;
    assert_spared(&server, &a, &b, &id, "from a", "folder deleted").await;
    assert_eq!(server.notes().len(), 2);
    assert!(!server.dav().dirs.contains("/notes/Work/"));
}

#[tokio::test]
async fn a_markdown_copy_cut_off_is_repeated_and_no_conflict() {
    let (server, a, _b, id) = shared_in(false, None).await;
    a.set_setting("markdown_export", true);
    a.edit(&id, "from a").await;
    let mirror = "/notes-md/Note.md";
    sync_cut_off(&server, &a, mirror, Some(20)).await;
    assert_eq!(a.get(&id).sync_status, SyncStatus::Pending);
    assert_eq!(a.sync().await.conflicts_detected, 0);
    assert_eq!(a.get(&id).sync_status, SyncStatus::Synced);
    let mirrored = String::from_utf8(body_of(&server, mirror)).unwrap();
    assert!(mirrored.ends_with("from a"), "{mirrored}");
}

/// Kein Beweis, kein Überschreiben: Es bleibt beim Konflikt, und die Datei bleibt, wie sie ist.
#[tokio::test]
async fn a_file_that_is_not_proven_to_be_the_own_upload_stays() {
    for encrypted in [false, true] {
        for found in [
            "readable foreign version",
            "part of a foreign version",
            "other key",
            "newer format",
            "shortened download",
            "server names no size",
            "nothing remembered",
        ] {
            let case = format!("{found}, encrypted: {encrypted}");
            let (server, a, b, id, path) = cut_off(encrypted, Some(500)).await;
            let own_part = body_of(&server, &path);
            let mut foreign = b.get(&id);
            foreign.content = "from b ".repeat(100);
            let foreign = serde_json::to_vec_pretty(&foreign).unwrap();
            let seal = |key: &[u8]| match encrypted {
                true => crypto::seal(key, &crypto::note_context(&id), &foreign).unwrap(),
                false => foreign.clone(),
            };
            let (_, key) = vector_marker();
            let body = match found {
                "readable foreign version" => seal(&key),
                "part of a foreign version" => seal(&key)[..500].to_vec(),
                "other key" if encrypted => seal(&[1; 32]),
                "newer format" if encrypted => {
                    let mut newer = own_part.clone();
                    newer[4] = 2;
                    newer
                }
                "other key" | "newer format" => continue,
                _ => own_part.clone(),
            };
            server.dav().put(&path, body.clone());
            match found {
                // Dort liegt mehr, als ankam: Eine heile Fassung kann genauso anfangen.
                "shortened download" => {
                    server.dav().sizes.insert(path.clone(), Some(900));
                }
                "server names no size" => {
                    server.dav().sizes.insert(path.clone(), None);
                }
                "nothing remembered" => {
                    let state = a.app.handle().store("sync_state.json").unwrap();
                    state.delete("note_unsent");
                }
                _ => {}
            }
            let mine = a.get(&id).content;
            for _ in 0..2 {
                a.sync().await;
                assert_eq!(server.take_writes(), [""; 0], "{case}");
            }
            assert_eq!(body_of(&server, &path), body, "{case}");
            assert_eq!(a.get(&id).sync_status, SyncStatus::Conflict, "{case}");
            assert_eq!(a.get(&id).content, mine, "{case}");
        }
    }
}

/// Kam eine Notiz oder ein Bild nicht an, darf der Lauf nicht als „Synced" enden. Der Rest geht trotzdem weiter.
#[tokio::test]
async fn an_upload_that_fails_is_reported_and_the_rest_goes_on() {
    for what in ["cut off", "refused", "unchecked", "image", "markdown"] {
        let (server, a, id) = plain_desktop().await;
        let other = a.write("Other", None).await;
        a.sync().await;
        let path = note_path(false, None, &id);
        match what {
            "cut off" => drop(server.dav().lost.insert(format!("PUT {path}"), Some(100))),
            "refused" => server.fail(&format!("PUT {path}"), 507),
            "unchecked" => {
                a.edit(&id, &"first ".repeat(100)).await;
                sync_cut_off(&server, &a, &path, Some(100)).await;
                server.fail(&format!("GET {path}"), 500);
            }
            "image" => {
                assets::save_asset(a.app.handle(), IMAGE, b"x").unwrap();
                server.fail(&format!("PUT /notes-assets/{IMAGE}"), 507);
            }
            _ => {
                a.set_setting("markdown_export", true);
                server.fail("PUT /notes-md/Note.md", 507);
            }
        }
        a.edit(&id, &format!("edited ![x](.assets/{IMAGE})")).await;
        a.edit(&other, "edited").await;

        let run = || crate::scheduler::run(a.app.handle(), false);
        assert!(run().await.is_err(), "{what}");
        assert_eq!(a.get(&other).sync_status, SyncStatus::Synced, "{what}");
        if what != "image" {
            assert_eq!(a.get(&id).sync_status, SyncStatus::Pending, "{what}");
            let log = activity_log::read_tail(a.app.handle(), 50);
            let failed = log
                .iter()
                .any(|e| e.op == Op::SyncFail && e.title.as_deref() == Some("Note"));
            assert!(failed, "{what}");
        }

        server.recover();
        assert_eq!(run().await.unwrap(), SyncOutcome::Done, "{what}");
        assert_eq!(a.get(&id).sync_status, SyncStatus::Synced, "{what}");
        assert!(a.sync().await.error().is_none(), "{what}");
    }
}

#[tokio::test]
async fn an_upload_cut_off_waits_while_it_cannot_be_checked() {
    for encrypted in [false, true] {
        for method in ["GET", "PROPFIND"] {
            let case = format!("{method}, encrypted: {encrypted}");
            let (server, a, b, id, path) = cut_off(encrypted, Some(500)).await;
            let part = body_of(&server, &path);
            server.fail(&format!("{method} {path}"), 500);
            a.sync().await;
            // Weder Konflikt noch Upload: Der nähme dem nächsten Lauf den Beweis.
            assert_eq!(a.get(&id).sync_status, SyncStatus::Pending, "{case}");
            assert_eq!(server.take_writes(), [""; 0], "{case}");
            assert_eq!(body_of(&server, &path), part, "{case}");
            server.recover();
            let text = a.get(&id).content;
            assert_eq!(a.sync().await.conflicts_detected, 0, "{case}");
            assert_spared(&server, &a, &b, &id, &text, &case).await;
        }
    }
}

#[tokio::test]
async fn a_foreign_version_arriving_after_the_check_is_not_overwritten() {
    for encrypted in [false, true] {
        let (server, a, b, id, path) = cut_off(encrypted, Some(500)).await;
        let foreign = b.client.note_body(&b.get(&id)).unwrap();
        let (at, body) = (path.clone(), foreign.clone());
        let arrive = move |dav: &mut Dav| {
            dav.put(&at, body);
        };
        let put = format!("PUT {path}");
        server.dav().during.insert(put, Box::new(arrive));
        a.sync().await;
        assert_eq!(a.get(&id).sync_status, SyncStatus::Conflict);
        assert_eq!(body_of(&server, &path), foreign);
    }
}

#[tokio::test]
async fn edits_on_both_devices_stay_a_conflict_after_an_upload_was_cut_off() {
    for encrypted in [false, true] {
        let (server, a, b, id, path) = cut_off(encrypted, Some(500)).await;
        let part = body_of(&server, &path);
        b.edit(&id, "from b").await;
        // B hat eine offene Änderung und sieht einen fremden Rest.
        b.sync().await;
        assert_eq!(b.get(&id).sync_status, SyncStatus::Conflict);
        assert_eq!(body_of(&server, &path), part);
        a.sync().await;
        b.sync().await;
        assert_eq!(a.get(&id).sync_status, SyncStatus::Synced);
        assert_eq!(b.get(&id).sync_status, SyncStatus::Conflict);
        assert_eq!(b.get(&id).content, "from b");
    }
}

// ── Abgerissene geteilte Dateien ───────────────────────────────────────────────
//
// `deletions.json` und `folders.json` gehören allen Geräten. Regel und Gegenproben sind mit Android abgesprochen.

fn shared_path(encrypted: bool, name: &str) -> String {
    match encrypted {
        true => format!("/notes-e2ee/{name}.json"),
        false => format!("/notes/{name}.json"),
    }
}

/// Inhalt der geteilten Datei, `None` = fehlt oder ist nicht lesbar.
fn shared_file(server: &Server, encrypted: bool, name: &str) -> Option<serde_json::Value> {
    let path = shared_path(encrypted, name);
    let body = match encrypted {
        true => decrypted(server).remove(&path).flatten()?,
        false => server.dav().files.get(&path)?.0.clone(),
    };
    serde_json::from_slice(&body).ok()
}

/// Was in der Löschliste steht, sortiert.
fn listed(server: &Server, encrypted: bool) -> Option<Vec<String>> {
    let ledger = shared_file(server, encrypted, "deletions")?;
    let ledger: DeletionLedger = serde_json::from_value(ledger).unwrap();
    let mut ids: Vec<String> = ledger.deleted_notes.into_iter().map(|r| r.id).collect();
    ids.sort();
    Some(ids)
}

/// Namen der Ordner in der geteilten Liste, sortiert. Gelöschte mit `-` davor.
fn listed_folders(server: &Server, encrypted: bool) -> Option<Vec<String>> {
    let folders = shared_file(server, encrypted, "folders")?;
    let name = |f: &serde_json::Value| match f["deleted"] == true {
        true => format!("-{}", f["name"].as_str().unwrap()),
        false => f["name"].as_str().unwrap().to_string(),
    };
    let mut names: Vec<String> = folders.as_array().unwrap().iter().map(name).collect();
    names.sort();
    Some(names)
}

fn sorted(ids: &[&String]) -> Option<Vec<String>> {
    let mut ids: Vec<String> = ids.iter().map(|id| id.to_string()).collect();
    ids.sort();
    Some(ids)
}

/// So, wie es von diesem Gerät auf den Server ginge.
fn sealed(encrypted: bool, context: &str, content: serde_json::Value) -> Vec<u8> {
    let plain = serde_json::to_vec_pretty(&content).unwrap();
    match encrypted {
        true => crypto::seal(&vector_marker().1, context, &plain).unwrap(),
        false => plain,
    }
}

/// Fünf Notizen, die beide Geräte kennen. A hat die erste endgültig gelöscht, B die zweite, und beim Eintragen
/// der dritten kamen von A nur `n` Bytes der Löschliste an.
async fn ledger_cut_off(
    encrypted: bool,
    n: Option<usize>,
) -> (Server, Device, Device, Vec<String>) {
    let (server, a, b, first) = shared_in(encrypted, None).await;
    let mut ids = vec![first];
    for title in ["Second", "Third", "Fourth"] {
        ids.push(a.write(title, None).await);
    }
    a.sync().await;
    b.sync().await;
    a.purge(&ids[0]).await;
    a.sync().await;
    b.purge(&ids[1]).await;
    b.sync().await;
    a.sync().await;
    assert_eq!(listed(&server, encrypted), sorted(&[&ids[0], &ids[1]]));
    a.purge(&ids[2]).await;
    let path = shared_path(encrypted, "deletions");
    sync_cut_off(&server, &a, &path, n).await;
    // A versucht es im selben Lauf noch einmal, aber der Server ist schon weg.
    assert!(n.is_none_or(|n| body_of(&server, &path).len() == n));
    (server, a, b, ids)
}

#[tokio::test]
async fn a_deletion_list_cut_off_loses_no_entry() {
    for encrypted in [false, true] {
        for arrived in [Some(0), Some(4), Some(200), None] {
            for way in ["at once", "restarted", "b purges first"] {
                let case = format!("{way}, {arrived:?} bytes, encrypted: {encrypted}");
                let (server, mut a, b, ids) = ledger_cut_off(encrypted, arrived).await;
                let path = shared_path(encrypted, "deletions");
                let part = body_of(&server, &path);
                let mut purged = vec![&ids[0], &ids[1], &ids[2]];
                match way {
                    "restarted" => a = a.restarted(&server),
                    "b purges first" => {
                        b.purge(&ids[3]).await;
                        b.sync().await;
                        purged.push(&ids[3]);
                        // Ein fremder Rest bleibt liegen, der Auftrag wartet.
                        if arrived.is_some() {
                            assert_eq!(body_of(&server, &path), part, "{case}");
                            assert!(!nothing_queued(&b), "{case}");
                        }
                    }
                    _ => {}
                }
                a.sync().await;
                b.sync().await;
                assert_eq!(listed(&server, encrypted), sorted(&purged), "{case}");
                a.sync().await;
                for device in [&a, &b] {
                    assert!(nothing_queued(device), "{case}");
                    for id in &purged {
                        // B sah die Datei verschwinden, als die Liste unlesbar war: im Papierkorb, nicht weg.
                        let left = device.find(id);
                        let trashed = left.as_ref().is_some_and(|n| n.trashed_at.is_some());
                        assert!(
                            left.is_none() || trashed && way == "b purges first",
                            "{case}"
                        );
                    }
                }
                server.take_writes();
                a.sync().await;
                b.sync().await;
                assert_eq!(server.take_writes(), [""; 0], "{case}");
            }
        }
    }
}

/// Reißt auch der zweite Versuch ab, gilt der Beweis noch.
#[tokio::test]
async fn a_deletion_list_cut_off_again_is_still_repaired() {
    for encrypted in [false, true] {
        for second in [Some(Cut::Before), Some(Cut::Half), Some(Cut::After), None] {
            let case = format!("{second:?}, encrypted: {encrypted}");
            let (server, a, b, ids) = ledger_cut_off(encrypted, Some(200)).await;
            let path = shared_path(encrypted, "deletions");
            match second {
                Some(cut) => {
                    let gone = move |dav: &mut Dav| dav.cut = Some(cut);
                    let put = format!("PUT {path}");
                    server.dav().during.insert(put, Box::new(gone));
                }
                None => server.fail(&format!("PUT {path}"), 500),
            }
            a.sync().await;
            server.recover();
            a.restarted(&server).sync().await;
            let all = sorted(&[&ids[0], &ids[1], &ids[2]]);
            assert_eq!(listed(&server, encrypted), all, "{case}");
            b.sync().await;
            assert!(b.find(&ids[2]).is_none(), "{case}");
        }
    }
}

/// Auch ohne offenen Auftrag: Beim Austragen einer wieder hochgeladenen Notiz riss es ab.
#[tokio::test]
async fn a_deletion_list_cut_off_while_removing_an_entry_is_repaired() {
    for encrypted in [false, true] {
        let (server, a, b, id) = shared_in(encrypted, None).await;
        let other = b.write("Other", None).await;
        b.sync().await;
        a.sync().await;
        b.purge(&other).await;
        b.sync().await;
        b.purge(&id).await;
        a.edit(&id, "from a").await;
        b.sync().await;
        let path = shared_path(encrypted, "deletions");
        sync_cut_off(&server, &a, &path, Some(100)).await;
        assert!(nothing_queued(&a));
        assert_eq!(listed(&server, encrypted), None);
        a.sync().await;
        assert_eq!(listed(&server, encrypted), sorted(&[&other]));
        assert!(b.sync().await.gate_error.is_none());
        assert_eq!(b.get(&id).content, "from a");
    }
}

/// Im Klartext fangen alle Listen gleich an: A hält den Rest von C für seinen und ersetzt ihn. Der Eintrag von B
/// steht dann nirgends mehr, bis C wiederkommt.
#[tokio::test]
async fn a_rest_mistaken_for_the_own_one_loses_no_entry() {
    for encrypted in [false, true] {
        let (server, a, b, ids) = ledger_cut_off(encrypted, Some(0)).await;
        let c = b.restarted(&server);
        let path = shared_path(encrypted, "deletions");
        // Nichts von A kam an, B trägt seinen Eintrag ein.
        let before = [&ids[0], &ids[1]].map(|id| {
            serde_json::json!({ "id": id, "deletedAt": chrono::Utc::now().timestamp_millis(), "deviceId": "x" })
        });
        let before = serde_json::json!({ "version": 1, "deletedNotes": before });
        let before = sealed(encrypted, crypto::DELETIONS, before);
        server.dav().put(&path, before);
        b.purge(&ids[3]).await;
        b.sync().await;
        let extra = c.write("From C", None).await;
        c.sync().await;
        c.purge(&extra).await;
        sync_cut_off(&server, &c, &path, Some(0)).await;

        a.sync().await;
        assert_eq!(
            listed(&server, encrypted),
            sorted(&[&ids[0], &ids[1], &ids[2]])
        );
        c.sync().await;
        let all = sorted(&[&ids[0], &ids[1], &ids[2], &ids[3], &extra]);
        assert_eq!(listed(&server, encrypted), all, "encrypted: {encrypted}");
    }
}

/// Bearbeiten schlägt Löschen auch dann, wenn der Eintrag erst beim Reparieren ankäme.
#[tokio::test]
async fn repairing_the_deletion_list_never_lists_a_living_note() {
    for encrypted in [false, true] {
        for arrived in [Some(0), Some(200), None] {
            let case = format!("{arrived:?} bytes, encrypted: {encrypted}");
            let (server, a, b, id) = shared_in(encrypted, None).await;
            b.edit(&id, "from b").await;
            a.purge(&id).await;
            let path = shared_path(encrypted, "deletions");
            sync_cut_off(&server, &a, &path, arrived.map(|n: usize| n.min(80))).await;
            assert!(copies_of(&server, &id).is_empty(), "{case}");
            b.sync().await;
            assert_spared(&server, &a, &b, &id, "from b", &case).await;
        }
    }
}

/// Ordner in der Seitenleiste, nach Namen sortiert.
async fn folder_names(device: &Device) -> Vec<String> {
    let mut names = device.folders().await;
    names.sort();
    names
}

/// Kein Beweis, kein Überschreiben. Weder A, das den Rest hinterließ, noch B mit einem offenen Auftrag.
#[tokio::test]
async fn a_deletion_list_that_is_not_proven_to_be_a_rest_stays() {
    for encrypted in [false, true] {
        for found in [
            "part of a foreign list",
            "newer version",
            "part of a newer version",
            "newer container",
            "other key",
            "plaintext",
            "no list",
            "damaged in the middle",
            "shortened download",
            "server names no size",
            "server names no etag",
            "GET fails",
            "PROPFIND fails",
        ] {
            let case = format!("{found}, encrypted: {encrypted}");
            let (server, a, b, ids) = ledger_cut_off(encrypted, Some(200)).await;
            let path = shared_path(encrypted, "deletions");
            let part = body_of(&server, &path);
            let list = |version: i32| {
                let entry =
                    serde_json::json!({ "id": "x".repeat(300), "deletedAt": 1, "deviceId": "y" });
                serde_json::json!({ "version": version, "deletedNotes": [entry] })
            };
            let body = match found {
                "part of a foreign list" => {
                    sealed(encrypted, crypto::DELETIONS, list(1))[..200].to_vec()
                }
                "newer version" => sealed(encrypted, crypto::DELETIONS, list(2)),
                "part of a newer version" if !encrypted => {
                    br#"{"version": 2, "deletedNotes": [{"id":"#.to_vec()
                }
                "part of a newer version" => continue,
                "newer container" if encrypted => {
                    let mut newer = part.clone();
                    newer[4] = 2;
                    newer
                }
                "plaintext" if encrypted => b"{\"version\":".to_vec(),
                "newer container" | "plaintext" => continue,
                "no list" => sealed(encrypted, crypto::DELETIONS, serde_json::json!("moved")),
                "damaged in the middle" if !encrypted => b"{\"version\": 1, ?? }".to_vec(),
                "damaged in the middle" => continue,
                _ => part.clone(),
            };
            server.dav().put(&path, body.clone());
            match found {
                "shortened download" => {
                    server.dav().sizes.insert(path.clone(), Some(900));
                }
                "server names no size" => {
                    server.dav().sizes.insert(path.clone(), None);
                }
                "server names no etag" => server.dav().no_etags = true,
                "GET fails" => server.fail(&format!("GET {path}"), 500),
                "PROPFIND fails" => server.fail(&format!("PROPFIND {path}"), 500),
                // Nach der Prüfung am Anfang des Laufs hat jemand die Verschlüsselung neu eingerichtet.
                "other key" if encrypted => {
                    let (marker, _) = foreign_marker();
                    let swap = move |dav: &mut Dav| {
                        dav.put(MARKER, marker.into_bytes());
                    };
                    server
                        .dav()
                        .during
                        .insert(format!("GET {path}"), Box::new(swap));
                }
                "other key" => continue,
                _ => {}
            }
            b.purge(&ids[3]).await;
            // Wie alt sie ist, zählt nur bei einem nachgewiesenen Rest.
            if found != "part of a foreign list" {
                server.dav().times.insert(path.clone(), 1);
            }
            let ledger_put = format!("PUT {path}");
            for device in [&a, &b, &a, &b] {
                device.sync().await;
                assert!(!server.take_writes().contains(&ledger_put), "{case}");
            }
            assert_eq!(body_of(&server, &path), body, "{case}");
            assert!(!nothing_queued(&a) && !nothing_queued(&b), "{case}");
        }
    }
}

/// Ob eine Notiz wieder da ist, sagt nur ein vollständiges Listing.
#[tokio::test]
async fn repairing_the_deletion_list_waits_for_a_complete_listing() {
    for encrypted in [false, true] {
        let (server, a, _b, ids) = ledger_cut_off(encrypted, Some(200)).await;
        let path = shared_path(encrypted, "deletions");
        let dir = if encrypted { "/notes-e2ee/" } else { "/notes/" };
        server.fail(&format!("PROPFIND {dir}"), 500);
        a.sync().await;
        assert_eq!(body_of(&server, &path).len(), 200, "{encrypted}");
        server.recover();
        a.sync().await;
        assert_eq!(
            listed(&server, encrypted),
            sorted(&[&ids[0], &ids[1], &ids[2]])
        );
    }
}

/// Das Gerät, von dem der Rest stammt, kommt nicht wieder. Nach der Aufbewahrungsfrist ist darin alles abgelaufen.
#[tokio::test]
async fn a_foreign_rest_of_the_deletion_list_is_replaced_once_all_its_entries_expired() {
    for encrypted in [false, true] {
        for arrived in [0, 4, 200] {
            let case = format!("{arrived} bytes, encrypted: {encrypted}");
            let (server, _a, b, ids) = ledger_cut_off(encrypted, Some(arrived)).await;
            let path = shared_path(encrypted, "deletions");
            let written =
                |days: i64| chrono::Utc::now().timestamp_millis() - days * 24 * 60 * 60 * 1000;
            b.purge(&ids[3]).await;
            server.dav().times.insert(path.clone(), written(29));
            b.sync().await;
            assert_eq!(body_of(&server, &path).len(), arrived, "{case}");
            assert!(!nothing_queued(&b), "{case}");

            server.dav().times.insert(path.clone(), written(31));
            b.sync().await;
            assert_eq!(listed(&server, encrypted), sorted(&[&ids[3]]), "{case}");
            assert!(nothing_queued(&b), "{case}");
        }
    }
}

/// Zwischen Lesen und Schreiben trägt ein anderes Gerät etwas ein.
#[tokio::test]
async fn entries_written_in_between_survive() {
    for encrypted in [false, true] {
        for first_file in [false, true] {
            let case = format!("first file: {first_file}, encrypted: {encrypted}");
            let (server, a, _b, id) = shared_in(encrypted, Some("Work")).await;
            let (ledger, folders) = (
                shared_path(encrypted, "deletions"),
                shared_path(encrypted, "folders"),
            );
            if first_file {
                server.dav().files.remove(&ledger);
                server.dav().files.remove(&folders);
            }
            let now = chrono::Utc::now().timestamp_millis();
            let list = |id: &str| {
                let entry = serde_json::json!({ "id": id, "deletedAt": now, "deviceId": "x" });
                let list = serde_json::json!({ "version": 1, "deletedNotes": [entry] });
                sealed(encrypted, crypto::DELETIONS, list)
            };
            // Diesen Eintrag trägt das andere Gerät dabei aus, die Notiz ist wieder da.
            if !first_file {
                server.dav().put(&ledger, list("revived"));
            }
            let folder = serde_json::json!([{ "name": "Foreign", "updatedAt": now }]);
            for (path, body) in [
                (&ledger, list("foreign")),
                (&folders, sealed(encrypted, crypto::FOLDERS, folder)),
            ] {
                let at = path.clone();
                let arrive = move |dav: &mut Dav| {
                    dav.put(&at, body);
                };
                server
                    .dav()
                    .during
                    .insert(format!("PUT {path}"), Box::new(arrive));
            }
            a.create_folder("Home", false).await;
            a.purge(&id).await;
            a.sync().await;
            assert!(server.dav().during.is_empty(), "{case}");
            assert_eq!(
                listed(&server, encrypted),
                sorted(&[&"foreign".to_string(), &id]),
                "{case}"
            );
            let names = listed_folders(&server, encrypted).unwrap();
            assert_eq!(names, ["Foreign", "Home", "Work"], "{case}");
            assert!(nothing_queued(&a), "{case}");
        }
    }
}

/// Nutstore lehnt jede Bedingung ab, andere kennen sie gar nicht. Geschrieben wird trotzdem.
#[tokio::test]
async fn a_server_that_refuses_every_condition_still_gets_both_files() {
    for code in [412, 400, 501] {
        let (server, a, b, id) = shared_in(false, Some("Work")).await;
        server.dav().refuses = Some(code);
        a.create_folder("Home", false).await;
        a.purge(&id).await;
        a.sync().await;
        assert_eq!(listed(&server, false), sorted(&[&id]), "{code}");
        assert_eq!(
            listed_folders(&server, false).unwrap(),
            ["Home", "Work"],
            "{code}"
        );
        b.sync().await;
        assert!(b.find(&id).is_none(), "{code}");
        assert_eq!(folder_names(&b).await, ["Home", "Work"], "{code}");
    }
}

/// A und B kennen je einen Ordner des anderen. Beim dritten kamen von A nur `n` Bytes der Ordnerliste an.
async fn folders_cut_off(encrypted: bool, n: Option<usize>) -> (Server, Device, Device) {
    let (server, a, b, _) = shared_in(encrypted, Some("Work")).await;
    b.create_folder("Home", false).await;
    b.sync().await;
    a.create_folder("Third", false).await;
    let path = shared_path(encrypted, "folders");
    sync_cut_off(&server, &a, &path, n).await;
    assert!(n.is_none_or(|n| body_of(&server, &path).len() == n));
    (server, a, b)
}

#[tokio::test]
async fn a_folder_list_cut_off_is_replaced_by_the_second_sync_of_any_device() {
    for encrypted in [false, true] {
        for arrived in [0, 4, 100] {
            for first in ["a", "b", "new device"] {
                let case = format!("{first} first, {arrived} bytes, encrypted: {encrypted}");
                let (server, a, b) = folders_cut_off(encrypted, Some(arrived)).await;
                let path = shared_path(encrypted, "folders");
                let new = Device::offline(&server);
                if encrypted {
                    let marker_url = new.client.e2ee_marker_url();
                    e2ee::save_key(new.app.handle(), &marker_url, &vector_marker().1).unwrap();
                }
                new.create_folder("Fourth", false).await;
                let device = match first {
                    "a" => &a,
                    "b" => &b,
                    _ => &new,
                };
                // Beim ersten Mal kann der Upload eines anderen Geräts noch laufen.
                device.sync().await;
                assert_eq!(body_of(&server, &path).len(), arrived, "{case}");
                device.sync().await;
                assert!(listed_folders(&server, encrypted).is_some(), "{case}");
                for device in [&a, &b, &new, &a, &b] {
                    device.sync().await;
                }
                let all = ["Fourth", "Home", "Third", "Work"];
                assert_eq!(listed_folders(&server, encrypted).unwrap(), all, "{case}");
                for device in [&a, &b, &new] {
                    assert_eq!(folder_names(device).await, all, "{case}");
                }
                server.take_writes();
                a.sync().await;
                b.sync().await;
                assert_eq!(server.take_writes(), [""; 0], "{case}");
            }
        }
    }
}

/// Wächst die Datei noch, hat sie beim nächsten Mal einen anderen ETag. Dann zählt es von vorn.
#[tokio::test]
async fn a_folder_list_that_is_still_arriving_is_left_alone() {
    for encrypted in [false, true] {
        let (server, _a, b) = folders_cut_off(encrypted, Some(10)).await;
        let path = shared_path(encrypted, "folders");
        let whole = serde_json::json!([{ "name": "Slow", "updatedAt": 5 }]);
        let whole = sealed(encrypted, crypto::FOLDERS, whole);
        for n in [10, 20, 30] {
            server.dav().put(&path, whole[..n].to_vec());
            b.sync().await;
            assert_eq!(body_of(&server, &path), whole[..n], "{encrypted}");
        }
        // Zum zweiten Mal gleich, aber kurz vor dem PUT kommt der Rest doch noch.
        let (at, body) = (path.clone(), whole.clone());
        let arrive = move |dav: &mut Dav| {
            dav.put(&at, body);
        };
        server
            .dav()
            .during
            .insert(format!("PUT {path}"), Box::new(arrive));
        b.sync().await;
        assert!(server.dav().during.is_empty());
        assert_eq!(body_of(&server, &path), whole, "{encrypted}");
        b.sync().await;
        assert_eq!(
            listed_folders(&server, encrypted).unwrap(),
            ["Home", "Slow", "Work"]
        );
    }
}

#[tokio::test]
async fn a_folder_list_that_is_not_proven_to_be_a_rest_stays() {
    for encrypted in [false, true] {
        for found in [
            "no list",
            "newer container",
            "other key",
            "plaintext",
            "damaged in the middle",
            "shortened download",
            "server names no size",
            "server names no etag",
            "GET fails",
            "PROPFIND fails",
        ] {
            let case = format!("{found}, encrypted: {encrypted}");
            let (server, a, b) = folders_cut_off(encrypted, Some(100)).await;
            let path = shared_path(encrypted, "folders");
            let part = body_of(&server, &path);
            let body = match found {
                "no list" => {
                    let newer = serde_json::json!({ "version": 2, "folders": [] });
                    sealed(encrypted, crypto::FOLDERS, newer)
                }
                "newer container" if encrypted => {
                    let mut newer = part.clone();
                    newer[4] = 2;
                    newer
                }
                "plaintext" if encrypted => b"[{\"name\":".to_vec(),
                "damaged in the middle" if !encrypted => b"[{\"name\": ??}]".to_vec(),
                "newer container" | "plaintext" | "damaged in the middle" => continue,
                _ => part.clone(),
            };
            server.dav().put(&path, body.clone());
            // Auch der Auftrag, einen Ordner zu löschen, muss warten.
            b.delete_folder("Home", true).await;
            for device in [&a, &b, &a, &b] {
                match found {
                    "shortened download" => {
                        server.dav().sizes.insert(path.clone(), Some(900));
                    }
                    "server names no size" => {
                        server.dav().sizes.insert(path.clone(), None);
                    }
                    "server names no etag" => server.dav().no_etags = true,
                    "GET fails" => server.fail(&format!("GET {path}"), 500),
                    "PROPFIND fails" => server.fail(&format!("PROPFIND {path}"), 500),
                    "other key" if encrypted => {
                        server.dav().put(MARKER, vector_marker().0);
                        let marker = foreign_marker().0.into_bytes();
                        let swap = move |dav: &mut Dav| {
                            dav.put(MARKER, marker);
                        };
                        server
                            .dav()
                            .during
                            .insert(format!("GET {path}"), Box::new(swap));
                    }
                    "other key" => break,
                    _ => {}
                }
                device.sync().await;
            }
            assert_eq!(body_of(&server, &path), body, "{case}");
            let waiting = crate::sync_queue::all_folder_tombstones(b.app.handle());
            assert_eq!(waiting, ["Home"], "{case}");
        }
    }
}

/// „Ordner löschen" trifft auf einen Rest. Der Auftrag bleibt offen, bis der Grabstein auf dem Server steht.
#[tokio::test]
async fn a_folder_deleted_while_the_list_is_cut_off_stays_deleted() {
    for encrypted in [false, true] {
        let (server, a, b) = folders_cut_off(encrypted, Some(100)).await;
        b.delete_folder("Home", true).await;
        b.sync().await;
        assert_eq!(listed_folders(&server, encrypted), None);
        for device in [&b, &a, &b, &a] {
            device.sync().await;
        }
        let names = listed_folders(&server, encrypted).unwrap();
        assert_eq!(names, ["-Home", "Third", "Work"], "encrypted: {encrypted}");
        for device in [&a, &b] {
            assert_eq!(
                folder_names(device).await,
                ["Third", "Work"],
                "encrypted: {encrypted}"
            );
        }
    }
}

/// Bild mit echtem Namen, das nur A hat, und von dessen Uploads nur `n` Bytes ankamen.
async fn image_cut_off(encrypted: bool, n: usize) -> (Server, Device, Device, String, Vec<u8>) {
    let (server, a, b, id) = shared_in(encrypted, None).await;
    let pixels = b"pixels ".repeat(100);
    let name = crate::images::content_name(&pixels, "png");
    assets::save_asset(a.app.handle(), &name, &pixels).unwrap();
    a.edit(&id, &format!("![](.assets/{name})")).await;
    let path = image_path(encrypted, &name);
    sync_cut_off(&server, &a, &path, Some(n)).await;
    assert_eq!(body_of(&server, &path).len(), n);
    (server, a, b, name, pixels)
}

fn image_path(encrypted: bool, name: &str) -> String {
    let dir = if encrypted { "notes-e2ee" } else { "notes" };
    format!("/{dir}-assets/{name}")
}

fn image_of(device: &Device, name: &str) -> Option<Vec<u8>> {
    std::fs::read(assets::asset_path(device.app.handle(), name).unwrap()).ok()
}

#[tokio::test]
async fn an_image_cut_off_is_uploaded_again_and_never_saved_by_halves() {
    for encrypted in [false, true] {
        for arrived in [0, 4, 500] {
            let case = format!("{arrived} bytes, encrypted: {encrypted}");
            let (server, a, b, name, pixels) = image_cut_off(encrypted, arrived).await;
            b.sync().await;
            assert_eq!(image_of(&b, &name), None, "{case}");
            // Eine ältere Version hat es doch gespeichert. Solange der Server nichts Besseres hat, bleibt es.
            let half = &pixels[..300];
            assets::save_asset(b.app.handle(), &name, half).unwrap();
            b.sync().await;
            assert_eq!(image_of(&b, &name).unwrap(), half, "{case}");
            assert_eq!(server.take_writes(), [""; 0], "{case}");

            a.sync().await;
            let path = image_path(encrypted, &name);
            assert_eq!(server.take_writes(), [format!("PUT {path}")], "{case}");
            b.sync().await;
            assert_eq!(image_of(&b, &name).unwrap(), pixels, "{case}");
            a.sync().await;
            b.sync().await;
            assert_eq!(server.take_writes(), [""; 0], "{case}");
        }
    }
}

#[tokio::test]
async fn an_image_that_is_not_proven_to_be_cut_off_stays() {
    for encrypted in [false, true] {
        for found in [
            "newer format",
            "other content",
            "own image damaged",
            "shortened download",
            "server names no size",
            "replaced meanwhile",
            "cannot be read",
        ] {
            let case = format!("{found}, encrypted: {encrypted}");
            let (server, a, _b, name, pixels) = image_cut_off(encrypted, 500).await;
            let path = image_path(encrypted, &name);
            let mut body = body_of(&server, &path);
            match found {
                "newer format" if encrypted => body[4] = 2,
                "newer format" => continue,
                "other content" => body[0] = b'?',
                "own image damaged" => {
                    let damaged = [&pixels[..], b"?"].concat();
                    assets::save_asset(a.app.handle(), &name, &damaged).unwrap();
                }
                "shortened download" => {
                    server.dav().sizes.insert(path.clone(), Some(600));
                }
                "server names no size" => {
                    server.dav().sizes.insert(path.clone(), None);
                }
                "cannot be read" => server.fail(&format!("GET {path}"), 500),
                _ => {}
            }
            server.dav().put(&path, body.clone());
            if found == "replaced meanwhile" {
                body = b"from another device".to_vec();
                let (at, body) = (path.clone(), body.clone());
                let arrive = move |dav: &mut Dav| {
                    dav.put(&at, body);
                };
                let put = format!("PUT {path}");
                server.dav().during.insert(put, Box::new(arrive));
            }
            a.sync().await;
            assert_eq!(body_of(&server, &path), body, "{case}");
            // Auch ein beschädigtes eigenes Bild wird nicht verworfen, ohne dass ein heiles da ist.
            assert!(image_of(&a, &name).is_some(), "{case}");
        }
    }
}

// ── Markdown-Kopien ──────────────────────────────────────────────────────────

/// Titel und wie die Datei auf dem Server heißt. Dieselben Titel wie in den Tests der Android-App
/// (simple-notes-sync#211).
const TITLES: [(&str, &str); 11] = [
    ("#test", "#test.md"),
    ("#", "#.md"),
    ("abc #1", "abc #1.md"),
    ("50%41", "50%41.md"),
    ("100%", "100%.md"),
    ("a%2Fb", "a%2Fb.md"),
    ("%2e%2e%2fnotes#x", "%2e%2e%2fnotes#x.md"),
    ("a+b", "a+b.md"),
    ("Foo (1)", "Foo (1).md"),
    ("Müller", "Müller.md"),
    ("a\tb", "a b.md"),
];

impl Server {
    /// Schreibende Anfragen an die Markdown-Kopien seit dem letzten Aufruf, mit den Namen, die auf dem
    /// Server ankommen.
    fn take_mirror_writes(&self) -> Vec<String> {
        let mut writes = self.take_writes();
        writes.retain(|w| !w.contains(" /notes/"));
        let decode = |w: &String| urlencoding::decode(w).unwrap().into_owned();
        writes.iter().map(decode).collect()
    }

    /// Die Markdown-Kopien und Ordner, mit den Namen, die sie auf dem Server haben.
    fn mirrors(&self) -> BTreeSet<String> {
        let (dirs, files) = self.contents();
        let paths = dirs.into_iter().chain(files.into_keys());
        paths
            .filter(|p| p.starts_with("/notes-md/"))
            .map(|p| urlencoding::decode(&p).unwrap().into_owned())
            .collect()
    }
}

impl Device {
    async fn rename(&self, id: &str, title: &str) {
        let mut note = self.get(id);
        note.title = title.to_string();
        tick();
        crate::save_note(note, self.handle()).await.unwrap();
    }
}

/// Ein Gerät mit Markdown-Export, einer Notiz „Note" und dem Ordner „job" mit der Notiz „Other".
async fn mirroring_desktop() -> (Server, Device, String) {
    let (server, a, id) = plain_desktop().await;
    a.set_setting("markdown_export", true);
    a.create_folder("job", false).await;
    a.write("Other", Some("job")).await;
    a.edit(&id, "mirrored").await;
    a.sync().await;
    assert_eq!(
        server.mirrors(),
        paths(["/notes-md/", "/notes-md/Note.md", "/notes-md/job/", OTHER])
    );
    server.take_writes();
    (server, a, id)
}

const OTHER: &str = "/notes-md/job/Other.md";

fn paths<const N: usize>(paths: [&str; N]) -> BTreeSet<String> {
    paths.map(str::to_string).into()
}

#[tokio::test]
async fn a_markdown_copy_has_the_name_of_its_note_whatever_the_title() {
    for folder in [None, Some("job")] {
        let (server, a, _) = mirroring_desktop().await;
        let before = server.mirrors();
        let dir = folder.map_or("/notes-md/".to_string(), |f| format!("/notes-md/{f}/"));
        for (title, name) in TITLES {
            let case = format!("{title:?} in {folder:?}");
            let copy = format!("{dir}{name}");
            let plain = format!("{dir}Plain.md");

            let id = a.write(title, folder).await;
            assert!(a.sync().await.error().is_none(), "{case}");
            assert_eq!(
                server.take_mirror_writes(),
                [format!("PUT {copy}")],
                "{case}"
            );

            a.rename(&id, "Plain").await;
            assert!(a.sync().await.error().is_none(), "{case}");
            let renamed = [format!("DELETE {copy}"), format!("PUT {plain}")];
            assert_eq!(server.take_mirror_writes(), renamed, "{case}");

            a.rename(&id, title).await;
            assert!(a.sync().await.error().is_none(), "{case}");
            let renamed = [format!("DELETE {plain}"), format!("PUT {copy}")];
            assert_eq!(server.take_mirror_writes(), renamed, "{case}");

            a.trash(&id).await;
            assert!(a.sync().await.error().is_none(), "{case}");
            assert_eq!(
                server.take_mirror_writes(),
                [format!("DELETE {copy}")],
                "{case}"
            );

            // „Markdown-Export einschalten" lädt auch den Papierkorb neu hoch.
            crate::backfill_markdown(a.handle()).await.unwrap();
            assert!(a.sync().await.error().is_none(), "{case}");
            let writes = server.take_mirror_writes();
            assert!(
                !writes.iter().any(|w| w.starts_with("DELETE")),
                "{case}: {writes:?}"
            );

            a.purge(&id).await;
            assert!(a.sync().await.error().is_none(), "{case}");
            assert_eq!(server.take_mirror_writes(), [""; 0], "{case}");
            assert_eq!(server.mirrors(), before, "{case}");
        }
    }
}

/// Der Ordner heißt wie der Anfang des Titels oder wie die Datei der Notiz.
#[tokio::test]
async fn a_folder_named_like_a_markdown_copy_survives() {
    for (title, folder) in [("job#1", "job"), ("foo", "foo.md")] {
        for rename in [false, true] {
            let case = format!("{title} next to {folder}, rename: {rename}");
            let (server, a, _) = mirroring_desktop().await;
            a.create_folder(folder, false).await;
            a.write("Inside", Some(folder)).await;
            let id = a.write(title, None).await;
            a.sync().await;
            match rename {
                true => a.rename(&id, "Plain").await,
                false => a.trash(&id).await,
            }
            assert!(a.sync().await.error().is_none(), "{case}");
            assert_eq!(a.get(&id).sync_status, SyncStatus::Synced, "{case}");
            let mirrors = server.mirrors();
            for path in [OTHER, &format!("/notes-md/{folder}/Inside.md")] {
                assert!(mirrors.contains(path), "{case}: {mirrors:?}");
            }
            assert!(!mirrors.contains("/notes-md/job#1.md"), "{case}");
        }
    }
}

#[tokio::test]
async fn a_markdown_copy_of_another_note_with_the_same_title_stays() {
    for rename in [false, true] {
        let (server, a, _) = mirroring_desktop().await;
        let first = a.write("Same", None).await;
        a.sync().await;
        let second = a.write("Same", None).await;
        a.sync().await;
        let copy = body_of(&server, "/notes-md/Same.md");
        assert!(String::from_utf8_lossy(&copy).contains(&second));
        match rename {
            true => a.rename(&first, "Plain").await,
            false => a.trash(&first).await,
        }
        a.sync().await;
        assert_eq!(body_of(&server, "/notes-md/Same.md"), copy, "{rename}");
        // Die eigene geht weg.
        a.trash(&second).await;
        a.sync().await;
        assert!(!server.mirrors().contains("/notes-md/Same.md"), "{rename}");
    }
}

/// `None`: Die Verbindung bricht ab.
const PASSING: [Option<u16>; 7] = [
    None,
    Some(401),
    Some(408),
    Some(423),
    Some(429),
    Some(500),
    Some(503),
];
const LASTING: [u16; 5] = [400, 403, 404, 414, 501];
const COPY: &str = "/notes-md/Note.md";

fn break_request(server: &Server, request: &str, code: Option<u16>) {
    match code {
        Some(code) => server.fail(request, code),
        None => drop(server.dav().lost.insert(request.to_string(), None)),
    }
}

#[tokio::test]
async fn removing_a_markdown_copy_is_repeated_while_the_error_can_pass() {
    for method in ["GET", "DELETE"] {
        for code in PASSING {
            let case = format!("{method} {code:?}");
            let (server, a, id) = mirroring_desktop().await;
            break_request(&server, &format!("{method} {COPY}"), code);
            a.trash(&id).await;
            assert!(a.sync().await.error().is_some(), "{case}");
            assert_eq!(a.get(&id).sync_status, SyncStatus::Pending, "{case}");
            server.recover();
            assert!(a.sync().await.error().is_none(), "{case}");
            assert_eq!(a.get(&id).sync_status, SyncStatus::Synced, "{case}");
            assert!(!server.mirrors().contains(COPY), "{case}");
        }
    }
}

#[tokio::test]
async fn a_markdown_copy_the_server_never_gives_up_does_not_hold_the_note() {
    for method in ["GET", "DELETE"] {
        for code in LASTING {
            let case = format!("{method} {code}");
            let (server, a, id) = mirroring_desktop().await;
            break_request(&server, &format!("{method} {COPY}"), Some(code));
            a.trash(&id).await;
            assert!(a.sync().await.error().is_none(), "{case}");
            assert_eq!(a.get(&id).sync_status, SyncStatus::Synced, "{case}");
            assert!(server.mirrors().contains(COPY), "{case}");
        }
    }
}

/// Ist `<titel>.md` schon vergeben, hängt die Android-App die ersten 8 Zeichen der ID an den Namen.
#[tokio::test]
async fn a_markdown_copy_the_phone_named_with_the_short_id_goes_too() {
    for (title, name) in [("Note", "Note"), ("a\tb#", "a%20b%23")] {
        for rename in [false, true] {
            for foreign in [false, true] {
                let case = format!("{title:?}, rename: {rename}, foreign: {foreign}");
                let (server, a, id) = mirroring_desktop().await;
                a.rename(&id, title).await;
                a.sync().await;
                let mut owner = a.get(&id);
                if foreign {
                    owner.id = uuid::Uuid::new_v4().to_string();
                }
                let copy = format!("/notes-md/{name}_{}.md", &id[..8]);
                let text = crate::markdown::generate_markdown(&owner);
                server.dav().put(&copy, text.into_bytes());
                // Der eine Name darf den anderen nicht aufhalten. Beim Umbenennen gibt es nur diesen Versuch.
                server.fail(&format!("GET /notes-md/{name}.md"), 500);
                match rename {
                    true => a.rename(&id, "Plain").await,
                    false => a.trash(&id).await,
                }
                a.sync().await;
                assert_eq!(server.dav().files.contains_key(&copy), foreign, "{case}");
                server.recover();
                assert!(a.sync().await.error().is_none(), "{case}");
                assert_eq!(a.get(&id).sync_status, SyncStatus::Synced, "{case}");
                assert_eq!(server.dav().files.contains_key(&copy), foreign, "{case}");
            }
        }
    }
}

#[tokio::test]
async fn removing_the_copy_with_the_short_id_is_repeated_too() {
    let (server, a, id) = mirroring_desktop().await;
    let copy = format!("/notes-md/Note_{}.md", &id[..8]);
    let text = body_of(&server, COPY);
    server.dav().put(&copy, text);
    server.fail(&format!("GET {copy}"), 503);
    a.trash(&id).await;
    assert!(a.sync().await.error().is_some());
    assert_eq!(a.get(&id).sync_status, SyncStatus::Pending);
    server.recover();
    assert!(a.sync().await.error().is_none());
    assert!(!server.dav().files.contains_key(&copy));
}

/// Danach kennt niemand mehr den alten Titel. Eine alte Datei zu viel ist besser als eine hängende Notiz.
#[tokio::test]
async fn renaming_tries_once_to_remove_the_old_markdown_copy() {
    for method in ["GET", "DELETE"] {
        for code in PASSING.into_iter().chain(LASTING.map(Some)) {
            // Hier ist die Datei weg, nur die Antwort fehlt.
            if (method, code) == ("DELETE", None) {
                continue;
            }
            let case = format!("{method} {code:?}");
            let (server, a, id) = mirroring_desktop().await;
            break_request(&server, &format!("{method} {COPY}"), code);
            a.rename(&id, "Plain").await;
            assert!(a.sync().await.error().is_none(), "{case}");
            assert_eq!(a.get(&id).sync_status, SyncStatus::Synced, "{case}");
            let mirrors = server.mirrors();
            assert!(mirrors.contains(COPY), "{case}");
            assert!(mirrors.contains("/notes-md/Plain.md"), "{case}");
        }
    }
}
