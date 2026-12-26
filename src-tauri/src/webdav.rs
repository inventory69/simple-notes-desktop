use crate::crypto;
use crate::error::{AppError, Result};
use crate::folders::{
    is_dot_segment, parse_folders_json, parse_folders_strict, sanitize_folder_name, FolderMeta,
};
use crate::markdown;
use crate::models::{DeletionLedger, DeletionRecord, Note};
use base64::{engine::general_purpose::STANDARD, Engine};
use regex::Regex;
use reqwest::redirect::Policy;
use reqwest::{Client, Method, RequestBuilder, Response, StatusCode, Url};
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, LazyLock};
use std::time::{Duration, Instant};

/// UUID.json Pattern – compiled once at program start
static UUID_PATTERN: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"([0-9a-fA-F]{8}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{12})\.json",
    )
    .expect("UUID pattern is valid")
});

// Die DAV-Muster nehmen jedes Namespace-Präfix oder keins, wie Androids `PropfindParser.kt`:
// `d:`/`D:` (Nextcloud, Koofr), `ns0:` (WsgiDAV), `a:` (IIS), `<href>` im Default-Namespace.

/// Regex zum Extrahieren von WebDAV `<d:href>`
static HREF_PATTERN: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)<(?:[a-z][\w.-]*:)?href>([^<]+)</(?:[a-z][\w.-]*:)?href>")
        .expect("HREF pattern is valid")
});

/// Ein einzelner `<d:response>`-Block einer PROPFIND-Antwort. Attribute am Element sind erlaubt:
/// Apache (mod_dav) schreibt `<D:response xmlns:lp1="DAV:" …>`.
static RESPONSE_BLOCK_PATTERN: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?is)<(?:[a-z][\w.-]*:)?response(?:\s[^>]*)?>(.*?)</(?:[a-z][\w.-]*:)?response>")
        .expect("response block pattern is valid")
});

/// Ordner-Marker innerhalb eines Response-Blocks, präfixunabhängig wie Android
/// (`PropfindParser.kt`): `<D:collection/>` im `resourcetype` oder `httpd/unix-directory`.
static COLLECTION_PATTERN: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)<(?:[a-z][\w.-]*:)?collection[\s/>]|httpd/unix-directory")
        .expect("collection pattern is valid")
});

/// Regex zum Extrahieren von `<d:getlastmodified>` innerhalb eines Response-Blocks (RFC1123).
static LAST_MODIFIED_PATTERN: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?is)<(?:[a-z][\w.-]*:)?getlastmodified>([^<]+)</(?:[a-z][\w.-]*:)?getlastmodified>",
    )
    .expect("getlastmodified pattern is valid")
});

/// Regex zum Extrahieren von `<d:getetag>` innerhalb eines Response-Blocks. Live-Properties
/// haben bei Apache ein eigenes Präfix (`<lp1:getetag>`).
static ETAG_PATTERN: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?is)<(?:[a-z][\w.-]*:)?getetag>([^<]+)</(?:[a-z][\w.-]*:)?getetag>")
        .expect("getetag pattern is valid")
});

/// Anfang und Ende einer PROPFIND-Antwort, um eine abgeschnittene zu erkennen ([`parse_listing`]).
static RESPONSE_START_PATTERN: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)<(?:[a-z][\w.-]*:)?response[\s/>]").expect("response start pattern is valid")
});
static MULTISTATUS_END_PATTERN: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)</(?:[a-z][\w.-]*:)?multistatus\s*>\s*$")
        .expect("multistatus end pattern is valid")
});

/// Ein `<d:propstat>`: Eigenschaften mit gemeinsamem Status.
static PROPSTAT_PATTERN: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?is)<(?:[a-z][\w.-]*:)?propstat(?:\s[^>]*)?>(.*?)</(?:[a-z][\w.-]*:)?propstat>")
        .expect("propstat pattern is valid")
});
static STATUS_OK_PATTERN: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)status(?:\s[^>]*)?>\s*HTTP/[\d.]+ 200\b").expect("status pattern is valid")
});

/// Größe in Bytes, die ein Server für eine Datei meldet.
static LENGTH_PATTERN: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)<(?:[a-z][\w.-]*:)?getcontentlength(?:\s[^>]*)?>\s*(\d+)\s*<")
        .expect("getcontentlength pattern is valid")
});

/// So lange darf eine Anfrage dauern, samt Antwort. Bilder bekommen Zeit nach Größe dazu.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);
/// Ebenso das Löschen eines ganzen Ordners: Der Server räumt darin jede Datei einzeln weg.
const REMOVE_TIMEOUT: Duration = Duration::from_secs(300);
/// Langsamste Leitung, über die ein Bild noch ankommen soll: 256 kbit/s.
const MIN_BYTES_PER_SEC: u64 = 32 * 1024;

/// HTTP-Codes, mit denen ein Server signalisiert, dass er `If-Match` nicht auswerten kann.
const PRECONDITION_UNSUPPORTED_CODES: [u16; 2] = [400, 501];

/// So oft wird eine geteilte Datei neu gelesen, wenn ein anderes Gerät dazwischenkommt. Danach der nächste Sync.
const SHARED_ATTEMPTS: usize = 3;

/// Kennung in `{sync_folder}-e2ee/e2ee.json`, **mit** Anführungszeichen: sonst sperrte eine
/// Soft-404-Seite, die den Pfad `/simple-notes-e2ee/` zurückgibt. Vertrag (beide Clients,
/// Testvektoren): `project-docs/simple-notes-sync/e2ee/slice-1.md`.
const E2EE_MARKER: &str = "\"simple-notes-e2ee\"";
const E2EE_MAX_BODY_BYTES: usize = 64 * 1024;

/// Was in einer von allen Geräten geteilten Datei steht (`folders.json`, `deletions.json`).
pub enum Shared<T> {
    Missing,
    Found(T),
    /// Nachweislich der Rest eines abgebrochenen Uploads: hacdias/webdav bis v6.0.0 leert die Datei zuerst und
    /// lässt liegen, was ankam. `modified` nach der Uhr des Servers, in ms.
    Cut {
        body: Vec<u8>,
        etag: String,
        modified: Option<i64>,
    },
}

/// Worauf das nächste PUT einer geteilten Datei aufsetzt.
#[derive(PartialEq)]
enum Base {
    Missing,
    /// ETag, falls der Server einen nennt.
    Version(Option<String>),
    /// ETag eines Rests. Den ersetzt nur, wer sicher ist, dass er noch so daliegt.
    Rest(String),
}

/// Eine Notizdatei auf dem Server, `folder` `None` = Root.
#[derive(Debug, Clone, PartialEq)]
pub struct NoteFile {
    pub id: String,
    pub folder: Option<String>,
    pub etag: Option<String>,
}

/// Alle Notizdateien auf dem Server. Eine Notiz kann mehrere haben: verschoben, und die alte Datei
/// ist noch nicht aufgeräumt.
#[derive(Debug, Default)]
pub struct Listing {
    pub files: Vec<NoteFile>,
    /// Unterordner, deren PROPFIND fehlschlug. Dann ist die Liste lückenhaft und taugt nicht für die
    /// Löscherkennung.
    pub failed: Vec<String>,
}

impl Listing {
    pub fn files_of<'a>(&'a self, id: &'a str) -> impl Iterator<Item = &'a NoteFile> {
        self.files.iter().filter(move |f| f.id == id)
    }

    /// Sicher, dass die Notiz in diesem Ordner keine Datei hat.
    pub fn lacks(&self, id: &str, folder: Option<&str>) -> bool {
        !folder.is_some_and(|f| self.failed.iter().any(|x| x == f))
            && !self.files_of(id).any(|f| f.folder.as_deref() == folder)
    }
}

/// Ergebnis der Marker-Prüfung (Android-Parität `E2eeGate.Probe`).
#[derive(Debug, PartialEq, Eq)]
pub enum E2eeProbe {
    Active,
    Inactive,
    Error,
}

/// Vertragstabelle. `body_prefix` sind höchstens die ersten 64 KiB, siehe [`push_capped`].
pub fn classify_e2ee_probe(status: u16, body_prefix: Option<&str>) -> E2eeProbe {
    match status {
        200..=299 if body_prefix.is_some_and(|b| b.contains(E2EE_MARKER)) => E2eeProbe::Active,
        200..=299 => E2eeProbe::Inactive,
        // Vorübergehend (Auth, Timeout, Rate-Limit): als INAKTIV gewertet schriebe genau dieser
        // Lauf in einen toten Ordner.
        401 | 407 | 408 | 425 | 429 => E2eeProbe::Error,
        400..=499 => E2eeProbe::Inactive,
        // 5xx und alles, was nach dem Redirect-Folgen noch 3xx ist
        _ => E2eeProbe::Error,
    }
}

/// Hängt `chunk` an `buf` an, aber nie über 64 KiB hinaus. `true` = voll, Stream schließen.
fn push_capped(buf: &mut Vec<u8>, chunk: &[u8]) -> bool {
    let room = E2EE_MAX_BODY_BYTES - buf.len();
    buf.extend_from_slice(&chunk[..chunk.len().min(room)]);
    buf.len() >= E2EE_MAX_BODY_BYTES
}

/// PROPFIND and MKCOL are not in reqwest's built-in Method constants — define them once here
/// rather than calling from_bytes().unwrap() at every call site.
static PROPFIND: LazyLock<Method> =
    LazyLock::new(|| Method::from_bytes(b"PROPFIND").expect("PROPFIND is a valid HTTP method"));
static MKCOL: LazyLock<Method> =
    LazyLock::new(|| Method::from_bytes(b"MKCOL").expect("MKCOL is a valid HTTP method"));

fn http_client(timeout: Duration, redirects: Policy) -> Result<Client> {
    Client::builder()
        .danger_accept_invalid_certs(true)
        // Ohne User-Agent blockieren viele WAFs (z.B. Cloudflare-Regel
        // `http.user_agent eq ""`) den Request am Edge mit 403.
        .user_agent(concat!("SimpleNotesDesktop/", env!("CARGO_PKG_VERSION")))
        // connect_timeout: schnelles Fehlschlagen wenn der Server nicht erreichbar ist
        // (sonst hängt "Test connection" bis zum 30s-Request-Timeout).
        .connect_timeout(Duration::from_secs(5))
        .timeout(timeout)
        // Apache schließt ruhende Verbindungen nach 5 s, so lange wartet auch der Scheduler bis
        // zum nächsten Sync. Dessen erster Request träfe sonst eine gerade geschlossene.
        .pool_idle_timeout(Duration::from_secs(2))
        .redirect(redirects)
        .build()
        .map_err(network)
}

fn network(e: impl std::fmt::Display) -> AppError {
    AppError::NetworkError(e.to_string())
}

#[derive(Clone)]
/// WebDAV Client für Server-Kommunikation
pub struct WebDavClient {
    client: Client,
    /// Zeitgrenze von `client`, Grundlage für [`Self::time_for`].
    timeout: Duration,
    base_url: String,
    auth_header: String,
    /// Sync folder name (default: "notes"). JSON stored in `/{sync_folder}/`, Markdown in `/{sync_folder}-md/`.
    sync_folder: String,
    /// Merkt sich, dass dieser Server `If-Match` nicht auswerten kann (400/501). Geteilt über
    /// alle Clones des Clients, deshalb `Arc` — der Client wird pro Sync-Lauf geklont.
    preconditions_unsupported: Arc<AtomicBool>,
    /// Masterkey eines verschlüsselten Sync-Ordners (E2EE). Gesetzt heißt: alle Notizen flach in
    /// `{sync_folder}-e2ee/`, jeder Body versiegelt, kein Markdown. Setzt nur [`Self::with_key`].
    master_key: Option<Vec<u8>>,
}

impl WebDavClient {
    /// Erstellt einen neuen WebDAV Client
    pub fn new(url: &str, username: &str, password: &str, sync_folder: &str) -> Result<Self> {
        let client = http_client(REQUEST_TIMEOUT, Policy::default())?;

        let auth = format!("{}:{}", username, password);
        let auth_header = format!("Basic {}", STANDARD.encode(auth));
        let base_url = url.trim_end_matches('/').to_string();

        // Sanitize sync folder: only allow ASCII alphanumeric, underscore, dash (Android parity).
        // Must use is_ascii_alphanumeric() — is_alphanumeric() accepts Unicode letters which
        // would produce a different path than the JS frontend's /[^a-zA-Z0-9_-]/g regex.
        let sanitized_folder = sync_folder
            .chars()
            .filter(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '-')
            .collect::<String>();
        let sync_folder = if sanitized_folder.is_empty() {
            "notes".to_string()
        } else {
            sanitized_folder.chars().take(50).collect()
        };

        Ok(Self {
            client,
            timeout: REQUEST_TIMEOUT,
            base_url,
            auth_header,
            sync_folder,
            preconditions_unsupported: Arc::new(AtomicBool::new(false)),
            master_key: None,
        })
    }

    // ── E2EE ────────────────────────────────────────────────────────────────────

    /// Derselbe Client für das verschlüsselte Layout. Nur über `e2ee::open_target`.
    pub fn with_key(&self, master_key: Vec<u8>) -> Self {
        Self {
            master_key: Some(master_key),
            ..self.clone()
        }
    }

    /// Derselbe Client für das Einschalten der Verschlüsselung, siehe [`StrictClient`].
    pub fn strict(&self) -> Result<StrictClient> {
        let client = Self {
            client: http_client(self.timeout, Policy::none())?,
            ..self.clone()
        };
        Ok(StrictClient(client, false))
    }

    /// Ebenso für das Ausschalten: Nur dieser darf auch im Klartext-Ordner schreiben und löschen.
    pub fn strict_plain(&self) -> Result<StrictClient> {
        Ok(StrictClient(self.strict()?.0, true))
    }

    pub fn encrypted(&self) -> bool {
        self.master_key.is_some()
    }

    /// Server-Verzeichnis einer Notiz aus `folder`, `None` = Wurzel. Verschlüsselt liegen alle dort,
    /// der Ordner steht dann nur im Body.
    pub fn server_folder<'a>(&self, folder: Option<&'a str>) -> Option<&'a str> {
        folder.filter(|_| !self.encrypted())
    }

    /// Adresse und Kontext der Verschlüsselung.
    fn place(&self, file: &File) -> (String, String) {
        match file {
            File::Asset(name) => (self.asset_url(name), crypto::asset_context(name)),
            File::Note(folder, id) => (
                self.note_json_url(folder.as_deref(), id),
                crypto::note_context(id),
            ),
            File::Folders => (self.folders_file_url(), crypto::FOLDERS.to_string()),
            File::Deletions => (self.deletions_file_url(), crypto::DELETIONS.to_string()),
        }
    }

    fn seal(&self, context: &str, plain: Vec<u8>) -> Result<Vec<u8>> {
        match &self.master_key {
            Some(key) => Ok(crypto::seal(key, context, &plain)?),
            None => Ok(plain),
        }
    }

    fn open(&self, context: &str, body: Vec<u8>) -> Result<Vec<u8>> {
        match &self.master_key {
            Some(key) => Ok(crypto::open(key, context, &body)?),
            None => Ok(body),
        }
    }

    // ── URL-Builder ─────────────────────────────────────────────────────────────

    /// Wurzel der Notizen, `folders.json` und `deletions.json`: `{base}/{sync_folder}/`,
    /// verschlüsselt `{base}/{sync_folder}-e2ee/`.
    fn notes_root_url(&self) -> String {
        let suffix = if self.encrypted() { "-e2ee" } else { "" };
        format!("{}/{}{}/", self.base_url, self.sync_folder, suffix)
    }

    /// JSON-URL einer Notiz: `{notes_root}/{enc(folder)/}{id}.json`
    fn note_json_url(&self, folder: Option<&str>, id: &str) -> String {
        let root = self.notes_root_url();
        match self.server_folder(folder) {
            Some(f) => format!("{}{}/{}.json", root, urlencoding::encode(f), id),
            None => format!("{}{}.json", root, id),
        }
    }

    /// Markdown-URL einer Notiz: `{base}/{sync_folder}-md/{enc(folder)/}{enc(title)}.md`
    ///
    /// Unkodiert beginnt bei `#` ein Fragment, das nie gesendet wird: aus `DELETE …/#test.md` wurde
    /// `DELETE …/`, der ganze Ordner (simple-notes-sync#211).
    fn note_md_url(&self, folder: Option<&str>, safe_title: &str) -> String {
        let safe_title = urlencoding::encode(safe_title);
        match folder {
            Some(f) => format!(
                "{}/{}-md/{}/{}.md",
                self.base_url,
                self.sync_folder,
                urlencoding::encode(f),
                safe_title
            ),
            None => format!(
                "{}/{}-md/{}.md",
                self.base_url, self.sync_folder, safe_title
            ),
        }
    }

    /// URL zum JSON-Unterverzeichnis eines Ordners: `{base}/{sync_folder}/{enc(folder)}/`. Nur im
    /// Klartext-Layout. Nie auf die verschlüsselte Wurzel abbilden, hierauf läuft auch ein DELETE.
    fn folder_json_dir_url(&self, folder: &str) -> String {
        format!(
            "{}/{}/{}/",
            self.base_url,
            self.sync_folder,
            urlencoding::encode(folder)
        )
    }

    /// URL zum Markdown-Unterverzeichnis eines Ordners: `{base}/{sync_folder}-md/{enc(folder)}/`
    fn folder_md_dir_url(&self, folder: &str) -> String {
        format!(
            "{}/{}-md/{}/",
            self.base_url,
            self.sync_folder,
            urlencoding::encode(folder)
        )
    }

    /// URL zur zentralen `folders.json`: `{notes_root}/folders.json`
    fn folders_file_url(&self) -> String {
        format!("{}folders.json", self.notes_root_url())
    }

    /// URL zum gemeinsamen Lösch-Ledger: `{notes_root}/deletions.json`
    pub fn deletions_file_url(&self) -> String {
        format!("{}deletions.json", self.notes_root_url())
    }

    /// URL zum Bild-Anhang-Verzeichnis: `{base}/{sync_folder}-assets/` — bewusst NICHT
    /// unter `{sync_folder}/`, da `extract_subdirs_from_propfind` jedes Unterverzeichnis
    /// des Notiz-Baums als Notiz-Ordner interpretiert (Alt-Client-Kompatibilität).
    /// Verschlüsselt `{base}/{sync_folder}-e2ee-assets/`: gleiche Dateinamen, sonst gälte jedes
    /// Klartextbild als schon hochgeladen.
    fn assets_dir_url(&self) -> String {
        let suffix = if self.encrypted() { "-e2ee" } else { "" };
        format!("{}/{}{}-assets/", self.base_url, self.sync_folder, suffix)
    }

    /// URL der E2EE-Markierungsdatei: `{base}/{sync_folder}-e2ee/e2ee.json`. Ein leerer
    /// `-e2ee/`-Ordner sperrt nicht, nur diese Datei.
    pub fn e2ee_marker_url(&self) -> String {
        format!("{}/{}-e2ee/e2ee.json", self.base_url, self.sync_folder)
    }

    /// URL eines einzelnen Assets: `{assets_dir}/{enc(name)}`
    fn asset_url(&self, name: &str) -> String {
        format!("{}{}", self.assets_dir_url(), urlencoding::encode(name))
    }

    // ── MKCOL-Helfer ────────────────────────────────────────────────────────────

    /// Erstellt das JSON-Unterverzeichnis und, falls `write_markdown`, das MD-Unterverzeichnis
    /// eines Ordners. Fehler (z.B. 405 Method Not Allowed wenn das Verzeichnis bereits existiert)
    /// werden ignoriert.
    pub async fn ensure_folder_dirs(&self, folder: &str, write_markdown: bool) {
        if self.encrypted() {
            return;
        }
        let _ = self
            .client
            .request(MKCOL.clone(), self.folder_json_dir_url(folder))
            .header("Authorization", &self.auth_header)
            .send()
            .await;
        if write_markdown {
            let _ = self
                .client
                .request(MKCOL.clone(), self.folder_md_dir_url(folder))
                .header("Authorization", &self.auth_header)
                .send()
                .await;
        }
    }

    /// Löscht das JSON-Unterverzeichnis und das MD-Unterverzeichnis eines Ordners.
    /// Fehler werden ignoriert (404 = bereits gelöscht, 409 = nicht leer, etc.).
    pub async fn delete_folder_dirs(&self, folder: &str) {
        // `..` löschte das ganze Verzeichnis des Nutzers, `.` alle Notizen.
        if self.encrypted() || is_dot_segment(folder) {
            return;
        }
        let _ = self
            .client
            .delete(self.folder_json_dir_url(folder))
            .header("Authorization", &self.auth_header)
            .send()
            .await;
        let _ = self
            .client
            .delete(self.folder_md_dir_url(folder))
            .header("Authorization", &self.auth_header)
            .send()
            .await;
    }

    // ── Verbindungstest & Verzeichnisse ─────────────────────────────────────────

    /// Erreichbar und angemeldet? `false` = den Sync-Ordner gibt es (noch) nicht. Schreibt nichts,
    /// Anlegen darf nur `e2ee::check_connection`.
    pub async fn folder_exists(&self) -> Result<bool> {
        let url = format!("{}/{}/", self.base_url, self.sync_folder);

        let response = self
            .client
            .request(PROPFIND.clone(), &url)
            .header("Authorization", &self.auth_header)
            .header("Depth", "0")
            .send()
            .await
            .map_err(|e| AppError::NetworkError(e.to_string()))?;

        // Auch „gibt es nicht" sagt dort ohne Anmeldung nichts über den Sync-Ordner.
        if response.status() != StatusCode::MULTI_STATUS {
            self.ensure_same_server(&url, response.url())?;
        }
        match response.status() {
            StatusCode::OK | StatusCode::MULTI_STATUS => Ok(true),
            StatusCode::UNAUTHORIZED => Err(AppError::InvalidCredentials),
            // 403 kommt meist nicht vom WebDAV-Server selbst, sondern von einem Proxy/WAF
            // davor — nicht als "Invalid credentials" ausgeben.
            StatusCode::FORBIDDEN => Err(AppError::WebDav(
                "403 Forbidden — server or a proxy/firewall in front of it rejected the request"
                    .to_string(),
            )),
            StatusCode::NOT_FOUND => Ok(false),
            status => Err(AppError::WebDav(format!(
                "Connection test failed: {}",
                status
            ))),
        }
    }

    /// Fehler, wenn die Antwort auf `asked` nach Umleitungen von einem anderen Host oder Port kam. Dorthin
    /// schickt reqwest die Anmeldung nicht mit (`remove_sensitive_headers`), und so soll es bleiben. Nur
    /// fragen, wenn die Antwort nicht taugt: Manche Server lassen Dateien woanders abholen.
    fn ensure_same_server(&self, asked: &str, answered: &Url) -> Result<()> {
        let host = |url: &Url| {
            (
                url.host_str().map(str::to_string),
                url.port_or_known_default(),
            )
        };
        if Url::parse(asked).is_ok_and(|url| host(&url) == host(answered)) {
            return Ok(());
        }
        // Nur die Adresse, eine Anfrage an eine Anmeldeseite kann Geheimes enthalten.
        let mut to = answered.clone();
        to.set_query(None);
        to.set_fragment(None);
        let _ = to.set_username("");
        let _ = to.set_password(None);
        let to = to.as_str().trim_end_matches('/');
        // `asked` kann schon normalisiert sein (`Response::url`), die Adresse aus den Einstellungen nicht.
        let base = Url::parse(&self.base_url).map_or(self.base_url.clone(), String::from);
        let place = [self.base_url.as_str(), base.trim_end_matches('/')]
            .iter()
            .find_map(|base| asked.strip_prefix(base))
            .unwrap_or(asked);
        Err(match to.strip_suffix(place.trim_end_matches('/')) {
            Some(base) => AppError::Redirected(base.to_string()),
            None => AppError::RedirectedToPage(to.to_string()),
        })
    }

    /// Liegen in `{sync_folder}-e2ee/` noch Notizen? Ausschalten löscht den ganzen Ordner. Fehlt nur
    /// der Marker, hat ihn also vermutlich jemand anders entfernt.
    pub async fn encrypted_notes_left(&self) -> Result<bool> {
        let url = format!("{}/{}-e2ee/", self.base_url, self.sync_folder);
        match self.propfind_text(&url, "1").await {
            Ok(text) => Ok(UUID_PATTERN.is_match(&text)),
            Err(AppError::FolderNotFound(_)) => Ok(false),
            Err(e) => Err(e),
        }
    }

    /// Ein GET auf die E2EE-Markierungsdatei, ohne Cache. `Some` = der Ordner ist verschlüsselt, ohne
    /// passenden Schlüssel darf der Server nicht angefasst werden. Prüffehler (401, 429, 5xx,
    /// Timeout, …) kommen als `Err`: der Sync endet dann ohne Schreibzugriff, Direktpfade lehnen ab
    /// (fail-closed).
    pub async fn fetch_e2ee_marker(&self) -> Result<Option<String>> {
        let mut response = self
            .client
            .get(self.e2ee_marker_url())
            .header("Authorization", &self.auth_header)
            .send()
            .await
            .map_err(|e| AppError::NetworkError(e.to_string()))?;
        let status = response.status();
        let body = if status.is_success() {
            // Nicht `.bytes()`: das liest unbegrenzt.
            let mut buf = Vec::new();
            while let Some(chunk) = response
                .chunk()
                .await
                .map_err(|e| AppError::NetworkError(e.to_string()))?
            {
                if push_capped(&mut buf, &chunk) {
                    break;
                }
            }
            Some(String::from_utf8_lossy(&buf).into_owned())
        } else {
            None
        };
        match classify_e2ee_probe(status.as_u16(), body.as_deref()) {
            E2eeProbe::Active => Ok(body),
            E2eeProbe::Inactive => Ok(None),
            E2eeProbe::Error
                if status == StatusCode::UNAUTHORIZED
                    || status == StatusCode::PROXY_AUTHENTICATION_REQUIRED =>
            {
                self.ensure_same_server(&self.e2ee_marker_url(), response.url())?;
                Err(AppError::InvalidCredentials)
            }
            E2eeProbe::Error => Err(AppError::WebDav(format!("E2EE check failed: {}", status))),
        }
    }

    /// Stellt sicher, dass `/{sync_folder}/` existiert; `/{sync_folder}-md/` nur wenn
    /// `write_markdown` (der Markdown-Spiegel ist ein opt-in Export, default aus).
    pub async fn ensure_directories(&self, write_markdown: bool) -> Result<()> {
        // `{sync_folder}-e2ee/` gibt es, solange der Marker darin liegt. Fehlt er, hat ein anderes
        // Gerät gerade ausgeschaltet: neu angelegt nähme er Notizen auf, die niemand mehr liest.
        if !self.encrypted() {
            let _ = self
                .client
                .request(MKCOL.clone(), self.notes_root_url())
                .header("Authorization", &self.auth_header)
                .send()
                .await;
        }

        if write_markdown && !self.encrypted() {
            let notes_md_url = format!("{}/{}-md/", self.base_url, self.sync_folder);
            let _ = self
                .client
                .request(MKCOL.clone(), &notes_md_url)
                .header("Authorization", &self.auth_header)
                .send()
                .await;
        }

        // Asset-Verzeichnis ist kein Opt-in (anders als der Markdown-Spiegel) — Bilder
        // sollen ohne zusätzliches Setting funktionieren.
        let _ = self
            .client
            .request(MKCOL.clone(), self.assets_dir_url())
            .header("Authorization", &self.auth_header)
            .send()
            .await;

        Ok(())
    }

    // ── Notiz-Listing ────────────────────────────────────────────────────────────

    /// Listet alle Notizen mit ihrer Ordner-Zuordnung.
    /// Die ETags stammen aus denselben Antworten (kein zusätzlicher Request). Ein Server ohne
    /// `getetag` liefert weiter ein vollständiges Listing, nur eben ohne Konfliktschutz.
    pub async fn list_notes_with_folders(&self) -> Result<Listing> {
        let text = self.propfind_text(&self.notes_root_url(), "1").await?;
        let mut listing = Listing {
            files: note_files(&text, None),
            failed: Vec::new(),
        };
        for folder in self.extract_subdirs_from_propfind(&text) {
            match self
                .propfind_text(&self.folder_json_dir_url(&folder), "1")
                .await
            {
                Ok(text) => listing.files.extend(note_files(&text, Some(&folder))),
                Err(e) => {
                    eprintln!("[WebDAV] PROPFIND subdir {} failed: {}", folder, e);
                    listing.failed.push(folder);
                }
            }
        }
        Ok(listing)
    }

    /// ETag einer einzelnen Notizdatei, `None` = es gibt sie nicht.
    pub async fn note_etag(&self, id: &str, folder: Option<&str>) -> Result<Option<String>> {
        match self
            .propfind_text(&self.note_json_url(folder, id), "0")
            .await
        {
            Ok(text) => Ok(parse_note_etags(&text).remove(&id.to_lowercase())),
            Err(AppError::FolderNotFound(_)) => Ok(None),
            Err(e) => Err(e),
        }
    }

    /// Server-ETags aller `{uuid}.json` in **einem** Ordner (`None` = Root).
    /// Für den Pre-Upload-Snapshot: ein PROPFIND je Ordner, in den etwas hochgeladen wird.
    pub async fn list_note_etags(&self, folder: Option<&str>) -> Result<HashMap<String, String>> {
        let url = match self.server_folder(folder) {
            Some(f) => self.folder_json_dir_url(f),
            None => self.notes_root_url(),
        };
        match self.propfind_text(&url, "1").await {
            Ok(text) => Ok(parse_note_etags(&text)),
            // Kein Ordner, keine Notizen: ein sicheres Ergebnis, kein fehlgeschlagenes Listing.
            Err(AppError::FolderNotFound(_)) => Ok(HashMap::new()),
            Err(e) => Err(e),
        }
    }

    /// Extrahiert direkte Unterordner-Namen aus einer PROPFIND-Antwort auf das Root-Verzeichnis.
    /// Je Response-Block zählt der erste `href`, Ordner erkennt `is_collection` (Android-Regel).
    /// Das verschlüsselte Layout kennt keine Unterordner.
    fn extract_subdirs_from_propfind(&self, text: &str) -> Vec<String> {
        let mut subdirs: Vec<String> = Vec::new();
        if self.encrypted() {
            return subdirs;
        }

        let collection_hrefs = RESPONSE_BLOCK_PATTERN.captures_iter(text).filter_map(|b| {
            let block = b.get(1)?.as_str();
            let href = HREF_PATTERN.captures(block)?.get(1)?.as_str().trim();
            is_collection(block, href).then_some(href)
        });

        for href in collection_hrefs {
            // URL-decode und letztes Pfadsegment ermitteln
            let decoded = decode_href(href.trim_end_matches('/'));

            let last_seg = match decoded.rsplit('/').next() {
                Some(s) if !s.is_empty() => s,
                _ => continue,
            };

            // Root-Ordner selbst und sync_folder überspringen
            if last_seg == self.sync_folder {
                continue;
            }

            // Validieren und bereinigen
            if let Some(folder_name) = sanitize_folder_name(last_seg) {
                if !subdirs.contains(&folder_name) {
                    subdirs.push(folder_name);
                }
            }
        }

        subdirs
    }

    // ── Einzel-Notiz ────────────────────────────────────────────────────────────

    /// Lädt eine einzelne Notiz aus dem angegebenen Ordner.
    /// `folder` = None → Root-Ebene; der path ist maßgebend für `note.folder_name`.
    pub async fn get_note(&self, id: &str, folder: Option<&str>) -> Result<Note> {
        self.get_note_with_etag(id, folder).await.map(|(n, _)| n)
    }

    /// Wie `get_note`, gibt zusätzlich den ETag der Antwort zurück — also die Fassung, auf der
    /// die lokale Kopie danach aufsetzt. Genau dieser Wert gehört als ETag-Basis in den Store;
    /// ein aus dem Listing nachgereichter wäre schon wieder eine andere Fassung.
    pub async fn get_note_with_etag(
        &self,
        id: &str,
        folder: Option<&str>,
    ) -> Result<(Note, Option<String>)> {
        let url = self.note_json_url(folder, id);

        let response = self
            .client
            .get(&url)
            .header("Authorization", &self.auth_header)
            .send()
            .await
            .map_err(|e| AppError::NetworkError(e.to_string()))?;

        match response.status() {
            StatusCode::OK => {
                let etag = response
                    .headers()
                    .get("etag")
                    .or_else(|| response.headers().get("oc-etag"))
                    .and_then(|v| v.to_str().ok())
                    .map(str::to_string);
                let body = response
                    .bytes()
                    .await
                    .map_err(|e| AppError::NetworkError(e.to_string()))?;
                let body = self.open(&crypto::note_context(id), body.to_vec())?;
                let mut note: Note = serde_json::from_slice(&body)
                    .map_err(|e| AppError::ParseError(e.to_string()))?;

                // Fix noteType basierend auf checklistItems (für alte Notizen ohne noteType-Feld)
                note.fix_note_type();
                note.fill_content_updated_at();

                // Pfad ist maßgebend — überschreibt was im JSON-Body steht. Verschlüsselt sagt der
                // Pfad nichts, dann gilt der Body, bereinigt wie ein Verzeichnisname (Android).
                note.folder_name = if self.encrypted() {
                    note.folder_name.as_deref().and_then(sanitize_folder_name)
                } else {
                    folder.map(str::to_owned)
                };

                Ok((note, etag))
            }
            StatusCode::NOT_FOUND => Err(AppError::NoteNotFound(id.to_string())),
            status => Err(AppError::WebDav(format!("GET failed: {}", status))),
        }
    }

    /// Speichert eine Notiz (JSON immer, Markdown nur wenn `write_markdown`), ordner-bewusst.
    ///
    /// Löscht die alte `.md`-Datei wenn der Titel geändert wurde (nur wenn der Spiegel aktiv ist).
    ///
    /// `body` kommt aus [`Self::note_body`].
    /// `if_match` = der gecachte Server-ETag, auf dem diese Änderung aufsetzt. Gibt der Server
    /// eine fremde Fassung zurück, kommt `AppError::PreconditionFailed`. Rückgabe ist der ETag
    /// der PUT-Antwort (`None`, wenn der Server keinen schickt) und, ob auch der Spiegel ankam.
    pub async fn save_note(
        &self,
        note: &Note,
        body: Vec<u8>,
        write_markdown: bool,
        if_match: Option<&str>,
    ) -> Result<(Option<String>, Result<()>)> {
        let folder = note.folder_name.as_deref();
        // Der Spiegel wäre der Klartext neben dem verschlüsselten Ordner.
        let write_markdown = write_markdown && !self.encrypted();

        // MKCOL Unterverzeichnisse, falls Notiz in einem Ordner liegt
        if let Some(f) = folder {
            self.ensure_folder_dirs(f, write_markdown).await;
        }

        if write_markdown {
            // Titel-Diff: alte .md entfernen wenn der Titel sich geändert hat.
            if let Ok(existing) = self.get_note(&note.id, folder).await {
                if existing.title != note.title {
                    // Nur ein Versuch: Nach dem PUT unten kennt niemand mehr den alten Titel.
                    if let Err(e) = self.delete_markdown(note, &existing.title).await {
                        eprintln!("[WebDAV] alte .md von {} bleibt liegen: {}", note.id, e);
                    }
                }
            }
        }

        let etag = self.save_json(note, body, if_match).await?;
        let mirror = match write_markdown {
            true => self.save_markdown(note).await,
            false => Ok(()),
        };
        Ok((etag, mirror))
    }

    /// Was von `note` auf den Server geht. Verschlüsselt ist es jedes Mal etwas anderes.
    pub fn note_body(&self, note: &Note) -> Result<Vec<u8>> {
        let json =
            serde_json::to_string_pretty(note).map_err(|e| AppError::ParseError(e.to_string()))?;
        self.seal(&crypto::note_context(&note.id), json.into_bytes())
    }

    /// Der ETag von `file`, wenn dort nur ein Anfang von `sent` liegt oder alles davon: Reißt die
    /// Verbindung ab, lässt hacdias/webdav bis v6.0.0 liegen, was ankam. `None` = nicht bewiesen.
    pub async fn etag_if_sent(&self, file: &NoteFile, sent: &[u8]) -> Result<Option<String>> {
        let url = self.note_json_url(file.folder.as_deref(), &file.id);
        self.etag_if(&url, |found| sent.starts_with(found)).await
    }

    /// Dasselbe für ein Bild, von dem hier die richtige Fassung liegt und dort eine kürzere.
    /// Verschlüsselt fehlt der Vergleich, dafür ist unser Format immer genau gleich viel länger.
    pub async fn etag_if_cut_asset(&self, name: &str, bytes: &[u8]) -> Result<Option<String>> {
        let whole = self.sealed_len(bytes.len());
        self.etag_if(&self.asset_url(name), |found| {
            (found.len() as u64) < whole
                && match self.encrypted() {
                    true => crypto::starts_like_ours(found),
                    false => bytes.starts_with(found),
                }
        })
        .await
    }

    /// So groß ist eine Datei mit `plain` Bytes Inhalt auf dem Server.
    pub fn sealed_len(&self, plain: usize) -> u64 {
        let more = if self.encrypted() {
            crypto::MIN_SEALED_BYTES
        } else {
            0
        };
        (plain + more) as u64
    }

    /// ETag der Datei, wenn sie vollständig gelesen ist und `proof` für ihre rohen Bytes gilt. Die Länge
    /// muss zu der im Listing passen: Ein verkürzter Download beweist nichts, und eine Datei, die gerade
    /// wächst, gehört jemandem.
    async fn etag_if(&self, url: &str, proof: impl Fn(&[u8]) -> bool) -> Result<Option<String>> {
        let listed = match self.propfind_text(url, "0").await {
            Ok(text) => text,
            Err(AppError::FolderNotFound(_)) => return Ok(None),
            Err(e) => return Err(e),
        };
        let etag = ETAG_PATTERN
            .captures(&listed)
            .map(|c| c[1].trim().to_string());
        let size = LENGTH_PATTERN
            .captures(&listed)
            .and_then(|c| c[1].parse().ok());
        let (Some(etag), Some(size)) = (etag.filter(|e| !e.is_empty()), size) else {
            return Ok(None);
        };
        let started = Instant::now();
        let request = self
            .client
            .get(url)
            .header("Authorization", &self.auth_header)
            .timeout(self.time_for(size));
        let response = request.send().await.map_err(network)?;
        match response.status() {
            StatusCode::OK => {}
            StatusCode::NOT_FOUND => return Ok(None),
            status => return Err(AppError::WebDav(format!("GET failed: {status}"))),
        }
        let found = self.read_body(response, started).await?;
        Ok((found.len() == size && proof(&found)).then_some(etag))
    }

    async fn save_json(
        &self,
        note: &Note,
        body: Vec<u8>,
        if_match: Option<&str>,
    ) -> Result<Option<String>> {
        let url = self.note_json_url(note.folder_name.as_deref(), &note.id);

        #[cfg(debug_assertions)]
        eprintln!("[WebDAV] PUT JSON: {}", url);

        // `If-Match` ist nur die zweite Reihe — hacdias/webdav wertet Write-Preconditions erst ab
        // v6 aus, ältere antworten mit 201. Der eigentliche Schutz ist
        // der ETag-Vergleich vor dem Upload (sync_engine::is_stale_against_server).
        let mut precondition = if_match
            .map(str::trim)
            .filter(|e| !e.is_empty() && !self.preconditions_unsupported.load(Ordering::Relaxed))
            .map(to_if_match_value);

        loop {
            let mut req = self
                .client
                .put(&url)
                .header("Authorization", &self.auth_header)
                .header("Content-Type", "application/json");
            if let Some(p) = &precondition {
                req = req.header("If-Match", p.as_str());
            }

            let response = req
                .body(body.clone())
                .send()
                .await
                .map_err(|e| AppError::NetworkError(e.to_string()))?;

            let status = response.status();
            if status.is_success() {
                // Nextcloud schickt bei 201 keinen `ETag`, wohl aber `OC-ETag` mit demselben
                // Wert, den ein späteres PROPFIND als `getetag` liefert.
                return Ok(response
                    .headers()
                    .get("etag")
                    .or_else(|| response.headers().get("oc-etag"))
                    .and_then(|v| v.to_str().ok())
                    .map(str::to_string));
            }
            let unsupported = match &precondition {
                Some(p) => {
                    PRECONDITION_UNSUPPORTED_CODES.contains(&status.as_u16())
                        || (status == StatusCode::PRECONDITION_FAILED
                            && self.still_lists_etag(note, p).await)
                }
                None => false,
            };
            if status == StatusCode::PRECONDITION_FAILED && !unsupported {
                return Err(AppError::PreconditionFailed);
            }
            if unsupported {
                // Der Server kann die Precondition nicht auswerten. Einmal ohne wiederholen und
                // für diese Verbindung merken — ein dauerhaft blockierter Upload wäre schlimmer
                // als der fehlende Konfliktschutz.
                eprintln!(
                    "[WebDAV] Server lehnt If-Match ab ({}) — Wiederholung ohne Precondition",
                    status
                );
                self.preconditions_unsupported
                    .store(true, Ordering::Relaxed);
                precondition = None;
                continue;
            }

            let error_body = response.text().await.unwrap_or_default();
            return Err(AppError::WebDav(format!(
                "PUT JSON failed: {} - {}",
                status, error_body
            )));
        }
    }

    /// Meldet der Server nach einem `412` im Listing noch genau den ETag, den das `If-Match`
    /// trug? Dann hat niemand sonst geschrieben, der Server wertet die Precondition nur falsch
    /// aus — Nutstore (坚果云) lehnt so jedes `If-Match` ab (Android-Parität #182). Kostet einen
    /// PROPFIND, nur im 412-Fall und danach nie wieder (Flag). Schlägt das Listing fehl, bleibt
    /// es ein Konflikt.
    async fn still_lists_etag(&self, note: &Note, sent: &str) -> bool {
        match self.list_note_etags(note.folder_name.as_deref()).await {
            Ok(etags) => etags_match(etags.get(&note.id).map(String::as_str), Some(sent)),
            Err(e) => {
                eprintln!("[WebDAV] Nachprüfung nach 412 fehlgeschlagen: {}", e);
                false
            }
        }
    }

    /// Löscht die Markdown-Kopien, die `note` unter `title` hat. Die Android-App hängt die ersten 8 Zeichen
    /// der ID an, wenn der Name schon vergeben ist, und räumt so eine Kopie nicht weg, wenn hier gelöscht wird.
    async fn delete_markdown(&self, note: &Note, title: &str) -> Result<()> {
        let name = sanitize_filename(title, &note.id);
        let short_id: String = note.id.chars().take(8).collect();
        let plain = self.delete_markdown_copy(note, &name).await;
        let suffixed = self
            .delete_markdown_copy(note, &format!("{name}_{short_id}"))
            .await;
        plain.and(suffixed)
    }

    /// Löscht `{name}.md`, aber nur, wenn die ID von `note` darin steht. Unter demselben Namen kann die Kopie
    /// einer anderen Notiz liegen oder ein Ordner, etwa `foo.md`.
    ///
    /// `Err` heißt: später noch einmal. Alles andere ist erledigt, auch wenn die Datei liegen bleibt, sonst
    /// hinge die Notiz an einem Namen, den der Server nie annimmt. Dieselbe Regel hat die Android-App.
    async fn delete_markdown_copy(&self, note: &Note, name: &str) -> Result<()> {
        let url = self.note_md_url(note.folder_name.as_deref(), name);
        let mut found = self.markdown_request(Method::GET, &url).await?;
        if !found.status().is_success() {
            return Ok(());
        }
        // Die ID steht am Anfang, und unter dem Namen kann etwas Großes liegen.
        let mut start = Vec::new();
        while let Some(chunk) = found.chunk().await.map_err(network)? {
            if push_capped(&mut start, &chunk) {
                break;
            }
        }
        if markdown::frontmatter_id(&String::from_utf8_lossy(&start)) == Some(note.id.as_str()) {
            self.markdown_request(Method::DELETE, &url).await?;
        }
        Ok(())
    }

    /// `Err` nur bei Fehlern, die vorübergehen: Netz, 401, 408, 423 (gesperrt), 429 und 5xx. Ein 501 geht
    /// nicht vorbei, der Server kann es dann einfach nicht.
    async fn markdown_request(&self, method: Method, url: &str) -> Result<Response> {
        let request = self.client.request(method.clone(), url);
        let request = request.header("Authorization", &self.auth_header);
        let response = request.send().await.map_err(network)?;
        match response.status().as_u16() {
            401 | 408 | 423 | 429 | 500 | 502..=599 => Err(AppError::WebDav(format!(
                "{method} Markdown failed: {}",
                response.status()
            ))),
            _ => Ok(response),
        }
    }

    async fn save_markdown(&self, note: &Note) -> Result<()> {
        // Getrashte Notizen haben keinen Markdown-Export (Android-Parität): .md löschen statt PUT.
        if note.trashed_at.is_some() {
            return self.delete_markdown(note, &note.title).await;
        }

        // Bild-Referenzen sind eine App-interne Konvention (`.assets/<name>`, von jeder App
        // selbst aufgelöst) — für externe Markdown-Viewer auf einen echten relativen Pfad
        // zum Geschwister-Ordner `{sync_folder}-assets/` umschreiben. Tiefe hängt davon ab,
        // ob die Notiz in einem Unterordner liegt (ein Verzeichnis-Level mehr).
        let asset_prefix = if note.folder_name.is_some() {
            "../../"
        } else {
            "../"
        };
        let markdown_content = markdown::generate_markdown(note).replace(
            "](.assets/",
            &format!("]({}{}-assets/", asset_prefix, self.sync_folder),
        );
        let safe_title = sanitize_filename(&note.title, &note.id);
        let url = self.note_md_url(note.folder_name.as_deref(), &safe_title);

        let response = self
            .client
            .put(&url)
            .header("Authorization", &self.auth_header)
            .header("Content-Type", "text/markdown; charset=utf-8")
            .body(markdown_content)
            .send()
            .await
            .map_err(|e| AppError::NetworkError(e.to_string()))?;

        if !response.status().is_success() {
            return Err(AppError::WebDav(format!(
                "PUT Markdown failed: {} for note {}",
                response.status(),
                note.id
            )));
        }

        Ok(())
    }

    // ── Ordner-Metadaten ────────────────────────────────────────────────────────

    /// Lädt `folders.json`.
    pub async fn read_folders_meta(&self) -> Result<Shared<Vec<FolderMeta>>> {
        Ok(self.read_shared(&File::Folders, parse_folders).await?.0)
    }

    /// Eine geteilte Datei vor dem Schreiben lesen. Alles Unklare ist ein Fehler, denn wer es für „leer" hält,
    /// überschreibt die Einträge der anderen Geräte.
    async fn read_shared<T>(
        &self,
        file: &File,
        parse: impl Fn(&[u8]) -> Result<T>,
    ) -> Result<(Shared<T>, Base)> {
        let (url, context) = self.place(file);
        let request = self.client.get(&url);
        let request = request.header("Authorization", &self.auth_header);
        let response = request.send().await.map_err(network)?;
        match response.status() {
            StatusCode::OK => {}
            StatusCode::NOT_FOUND => return Ok((Shared::Missing, Base::Missing)),
            status => return Err(AppError::WebDav(format!("GET {url} failed: {status}"))),
        }
        let etag = response.headers().get("etag");
        let etag = etag.and_then(|v| v.to_str().ok()).map(str::to_string);
        let body = response.bytes().await.map_err(network)?.to_vec();
        let content = self.open(&context, body.clone());
        let error = match content.and_then(|plain| parse(&plain)) {
            Ok(found) => return Ok((Shared::Found(found), Base::Version(etag))),
            Err(error) => error,
        };
        match self.cut_off(&url, &body, etag.as_deref(), &error).await? {
            Some((etag, modified)) => {
                let base = Base::Rest(etag.clone());
                let rest = Shared::Cut {
                    body,
                    etag,
                    modified,
                };
                Ok((rest, base))
            }
            None => Err(error),
        }
    }

    /// Ist `body` nachweislich der Rest eines abgebrochenen Uploads, egal von wem? Dann ETag und Änderungszeit der
    /// Datei. Ein verkürzter Download, ein anderer Schlüssel und ein neueres Format sind keiner (gleiche
    /// Regel wie Android).
    async fn cut_off(
        &self,
        url: &str,
        body: &[u8],
        etag: Option<&str>,
        error: &AppError,
    ) -> Result<Option<(String, Option<i64>)>> {
        let half = match error {
            AppError::Crypto(_) => crypto::starts_like_ours(body),
            AppError::ParseError(_) if !self.encrypted() => {
                serde_json::from_slice::<serde::de::IgnoredAny>(body).is_err_and(|e| e.is_eof())
            }
            _ => false,
        };
        if !half {
            return Ok(None);
        }
        let listed = self.propfind_text(url, "0").await?;
        let size = LENGTH_PATTERN.captures(&listed);
        let size = size.and_then(|c| c[1].parse::<usize>().ok());
        let now = ETAG_PATTERN.captures(&listed);
        let now = now.map(|c| c[1].trim().to_string());
        let Some(now) = now.filter(|now| !now.is_empty()) else {
            return Ok(None);
        };
        if size != Some(body.len()) || etag.is_some_and(|e| !etags_match(Some(e), Some(&now))) {
            return Ok(None);
        }
        if let Some(key) = &self.master_key {
            // Erst jetzt: Seit dem Anfang des Laufs kann jemand die Verschlüsselung neu eingerichtet haben.
            let marker = self.fetch_e2ee_marker().await?;
            let marker = marker.and_then(|text| crypto::Marker::parse(&text).ok());
            if marker.is_none_or(|m| m.verify(key).is_err()) {
                return Ok(None);
            }
        }
        Ok(Some((now, last_modified(&listed))))
    }

    /// Geteilte Datei lesen, ändern und zurückschreiben. Kam ein anderes Gerät dazwischen, noch einmal von vorn,
    /// außer dort lag ein Rest: Dann schreibt es gerade selbst.
    /// `change` macht aus dem Gefundenen die neuen Bytes, `None` = nichts zu schreiben.
    pub async fn update_shared<T>(
        &self,
        file: &File,
        parse: impl Fn(&[u8]) -> Result<T>,
        mut change: impl FnMut(Shared<T>) -> Result<Option<Vec<u8>>>,
    ) -> Result<()> {
        let mut refused = None;
        for _ in 0..SHARED_ATTEMPTS {
            let (found, base) = self.read_shared(file, &parse).await?;
            let Some(body) = change(found)? else {
                return Ok(());
            };
            // Abgelehnt, obwohl sich nichts geändert hat: Der Server wertet Bedingungen falsch aus (Nutstore
            // immer, Apache in der ersten Sekunde nach dem Schreiben). Dann wie früher ohne.
            // ponytail: Dort bleiben Millisekunden, in denen ein anderes Gerät dazwischenkommt.
            let condition = (refused.as_ref() != Some(&base)).then_some(&base);
            match self.put_shared(file, body, condition).await {
                Err(AppError::PreconditionFailed) if !matches!(base, Base::Rest(_)) => {
                    refused = Some(base);
                }
                done => return done,
            }
        }
        Err(AppError::PreconditionFailed)
    }

    async fn put_shared(&self, file: &File, body: Vec<u8>, base: Option<&Base>) -> Result<()> {
        let (url, _) = self.place(file);
        let condition = match base {
            Some(Base::Rest(etag)) => Some(("If-Match", to_if_match_value(etag))),
            _ if self.preconditions_unsupported.load(Ordering::Relaxed) => None,
            Some(Base::Missing) => Some(("If-None-Match", "*".to_string())),
            Some(Base::Version(Some(etag))) => Some(("If-Match", to_if_match_value(etag))),
            Some(Base::Version(None)) | None => None,
        };
        let mut request = self
            .client
            .put(&url)
            .header("Authorization", &self.auth_header)
            .header("Content-Type", "application/json");
        if let Some((name, value)) = &condition {
            request = request.header(*name, value);
        }
        let status = request.body(body).send().await.map_err(network)?.status();
        let refused = status == StatusCode::PRECONDITION_FAILED
            || PRECONDITION_UNSUPPORTED_CODES.contains(&status.as_u16());
        match status {
            s if s.is_success() => Ok(()),
            _ if refused && condition.is_some() => Err(AppError::PreconditionFailed),
            s => Err(AppError::WebDav(format!("PUT {url} failed: {s}"))),
        }
    }

    /// Von allen Geräten geteilte Datei lesen, `None` bei 404. Jeder andere Fehler muss beim
    /// Aufrufer ankommen: wer ihn für „leer" hält, überschreibt die Einträge der anderen Geräte.
    /// Das gilt genauso für eine Datei, die sich nicht entschlüsseln lässt.
    async fn get_shared_file(&self, url: &str, context: &str) -> Result<Option<String>> {
        let resp = self
            .client
            .get(url)
            .header("Authorization", &self.auth_header)
            .send()
            .await
            .map_err(|e| AppError::NetworkError(e.to_string()))?;
        if resp.status() == StatusCode::NOT_FOUND {
            return Ok(None);
        }
        if !resp.status().is_success() {
            return Err(AppError::WebDav(format!(
                "GET {} failed: {}",
                url,
                resp.status()
            )));
        }
        if !self.encrypted() {
            let text = resp.text().await;
            return text
                .map(Some)
                .map_err(|e| AppError::NetworkError(e.to_string()));
        }
        let body = resp
            .bytes()
            .await
            .map_err(|e| AppError::NetworkError(e.to_string()))?;
        let plain = self.open(context, body.to_vec())?;
        String::from_utf8(plain)
            .map(Some)
            .map_err(|e| AppError::ParseError(e.to_string()))
    }

    /// Read-Modify-Write für `folders.json`. `mutation` erhält die aktuelle Liste und gibt die veränderte zurück.
    /// Einen Rest ersetzt es nur, wenn er den ETag `replaces` hat, siehe [`crate::sync_engine::folders_rest`].
    pub async fn write_folders_meta_merged(
        &self,
        replaces: Option<&str>,
        mutation: impl Fn(Vec<FolderMeta>) -> Vec<FolderMeta>,
    ) -> Result<()> {
        self.update_shared(&File::Folders, parse_folders, |found| {
            let existing = match found {
                Shared::Found(folders) => folders,
                Shared::Missing => Vec::new(),
                Shared::Cut { etag, .. } if replaces == Some(&etag) => Vec::new(),
                Shared::Cut { .. } => return Err(incomplete("folders.json")),
            };
            let json = serde_json::to_vec_pretty(&mutation(existing));
            let json = json.map_err(|e| AppError::ParseError(e.to_string()))?;
            self.seal(crypto::FOLDERS, json).map(Some)
        })
        .await
    }

    // ── Lösch-Ledger ────────────────────────────────────────────────────────────

    /// Lädt `deletions.json`, `None` bei 404. Unlesbar ist ein Fehler. Geschrieben wird sie nur in [`crate::ledger`].
    pub async fn read_deletions_strict(&self) -> Result<Option<DeletionLedger>> {
        self.get_shared_file(&self.deletions_file_url(), crypto::DELETIONS)
            .await?
            .map(|text| parse_deletions(text.as_bytes()))
            .transpose()
    }

    /// So steht `ledger` auf dem Server. Verschlüsselt ist es jedes Mal etwas anderes.
    pub fn deletions_body(&self, ledger: &DeletionLedger) -> Result<Vec<u8>> {
        let json = serde_json::to_vec_pretty(ledger);
        let json = json.map_err(|e| AppError::ParseError(e.to_string()))?;
        self.seal(crypto::DELETIONS, json)
    }

    /// Gegenstück zu [`Self::deletions_body`].
    pub fn open_deletions(&self, body: Vec<u8>) -> Result<DeletionLedger> {
        parse_deletions(&self.open(crypto::DELETIONS, body)?)
    }

    /// Löscht eine Notiz-JSON per ID und Ordner-Pfad ohne vollständiges Note-Objekt.
    /// 404 gilt als Erfolg — Datei ist bereits nicht mehr vorhanden.
    /// Wird von der Sync-Queue beim Drain verwendet.
    pub async fn delete_note_by_id_folder(&self, id: &str, folder: Option<&str>) -> Result<()> {
        let json_url = self.note_json_url(folder, id);
        let resp = self
            .client
            .delete(&json_url)
            .header("Authorization", &self.auth_header)
            .send()
            .await
            .map_err(|e| AppError::NetworkError(e.to_string()))?;

        match resp.status() {
            s if s.is_success() || s == StatusCode::NOT_FOUND => Ok(()),
            s => Err(AppError::WebDav(format!(
                "DELETE {} fehlgeschlagen: {}",
                id, s
            ))),
        }
    }

    // ── Bild-Anhänge ────────────────────────────────────────────────────────────

    /// So lange dürfen `bytes` Bytes eines Bildes unterwegs sein.
    fn time_for(&self, bytes: usize) -> Duration {
        self.timeout + Duration::from_secs(bytes as u64 / MIN_BYTES_PER_SEC)
    }

    /// Inhalt einer Antwort ohne eigene Zeitgrenze. Die Frist zählt ab `started`.
    async fn read_body(&self, mut response: Response, started: Instant) -> Result<Vec<u8>> {
        let mut body = Vec::new();
        loop {
            let left = self.time_for(body.len()).saturating_sub(started.elapsed());
            let chunk = tokio::time::timeout(left, response.chunk()).await;
            match chunk.map_err(network)?.map_err(network)? {
                Some(chunk) => body.extend_from_slice(&chunk),
                None => return Ok(body),
            }
        }
    }

    /// Lädt ein Asset vom Server (`{sync_folder}-assets/{name}`).
    pub async fn get_asset(&self, name: &str) -> Result<Vec<u8>> {
        let url = self.asset_url(name);
        let started = Instant::now();
        let request = self
            .client
            .get(&url)
            .header("Authorization", &self.auth_header)
            // Die Größe steht erst in der Antwort. Die Frist wächst deshalb mit dem, was schon da ist.
            .timeout(Duration::MAX)
            .send();
        let response = tokio::time::timeout(self.timeout, request)
            .await
            .map_err(network)?
            .map_err(network)?;

        match response.status() {
            StatusCode::OK => {
                let body = self.read_body(response, started).await?;
                // Vor dem Speichern: Ciphertext im lokalen Bilderordner bliebe dort für immer.
                self.open(&crypto::asset_context(name), body)
            }
            StatusCode::NOT_FOUND => Err(AppError::WebDav(format!("Asset not found: {}", name))),
            status => Err(AppError::WebDav(format!(
                "GET asset failed: {} for {}",
                status, name
            ))),
        }
    }

    /// Lädt ein Asset hoch. Assets sind immutable (content-addressed) — ein PUT auf einen
    /// bereits vorhandenen Namen überschreibt lediglich mit identischen Bytes.
    /// `replaces`: Statt einer kaputten Datei mit diesem ETag, siehe [`Self::etag_if_cut_asset`].
    pub async fn put_asset(
        &self,
        name: &str,
        bytes: &[u8],
        mime: &str,
        replaces: Option<&str>,
    ) -> Result<()> {
        let url = self.asset_url(name);
        let mut request = self.client.put(&url);
        // ponytail: Wer `If-Match` immer ablehnt (Nutstore), behält das kaputte Bild. Erst lösen, wenn es
        // dort vorkommt.
        if let Some(etag) = replaces {
            request = request.header("If-Match", to_if_match_value(etag));
        }
        let response = request
            .header("Authorization", &self.auth_header)
            .header("Content-Type", mime)
            .timeout(self.time_for(bytes.len()))
            .body(self.seal(&crypto::asset_context(name), bytes.to_vec())?)
            .send()
            .await
            .map_err(|e| AppError::NetworkError(e.to_string()))?;

        if !response.status().is_success() {
            return Err(AppError::WebDav(format!(
                "PUT asset failed: {} for {}",
                response.status(),
                name
            )));
        }
        Ok(())
    }

    /// Löscht ein Asset. 404 gilt als Erfolg (bereits nicht mehr vorhanden).
    pub async fn delete_asset(&self, name: &str) -> Result<()> {
        let url = self.asset_url(name);
        let response = self
            .client
            .delete(&url)
            .header("Authorization", &self.auth_header)
            .send()
            .await
            .map_err(|e| AppError::NetworkError(e.to_string()))?;

        match response.status() {
            s if s.is_success() || s == StatusCode::NOT_FOUND => Ok(()),
            s => Err(AppError::WebDav(format!(
                "DELETE asset failed: {} for {}",
                s, name
            ))),
        }
    }

    /// Listet alle Assets auf dem Server mit ihrer Änderungszeit (Unix ms, `None` falls
    /// `getlastmodified` fehlt oder nicht parsbar ist — solche Assets sweept die GC nie). Dazu ihre
    /// Größe, soweit der Server sie nennt.
    /// Best-effort: Server-/Verzeichnis-Fehler liefern eine leere Liste statt eines Err
    /// (Asset-Sync ist ein optionaler Zusatzschritt, kein sync-kritischer Pfad).
    pub async fn list_server_assets(&self) -> Result<ServerAssets> {
        let url = self.assets_dir_url();
        let text = match self.propfind_text(&url, "1").await {
            Ok(t) => t,
            Err(e) => {
                eprintln!("[assets] PROPFIND {} fehlgeschlagen: {}", url, e);
                return Ok(Default::default());
            }
        };

        Ok((parse_server_assets(&text), parse_asset_sizes(&text)))
    }

    // ── Interner PROPFIND-Helfer ─────────────────────────────────────────────────

    fn propfind(&self, url: &str, depth: &str) -> RequestBuilder {
        let body = r#"<?xml version="1.0" encoding="utf-8"?>
<d:propfind xmlns:d="DAV:">
  <d:prop>
    <d:displayname/>
    <d:getcontenttype/>
    <d:resourcetype/>
    <d:getlastmodified/>
    <d:getcontentlength/>
    <d:getetag/>
  </d:prop>
</d:propfind>"#;

        self.client
            .request(PROPFIND.clone(), url)
            .header("Authorization", &self.auth_header)
            .header("Depth", depth)
            .header("Content-Type", "application/xml")
            .body(body)
    }

    async fn propfind_text(&self, url: &str, depth: &str) -> Result<String> {
        let response = self.propfind(url, depth).send().await.map_err(network)?;

        if response.status() == StatusCode::NOT_FOUND {
            return Err(AppError::FolderNotFound(url.to_string()));
        }
        if !response.status().is_success() && response.status() != StatusCode::MULTI_STATUS {
            return Err(AppError::WebDav(format!(
                "PROPFIND failed: {}",
                response.status()
            )));
        }

        response
            .text()
            .await
            .map_err(|e| AppError::NetworkError(e.to_string()))
    }
}

// ── Strenger Zugriff ────────────────────────────────────────────────────────

/// Verzeichnis, das ein [`StrictClient`] anlegt oder listet, je nach Layout des Clients.
#[derive(Clone, Copy)]
pub enum Dir {
    Notes,
    Assets,
}

/// Eintrag aus einem strengen Listing.
#[derive(Debug, PartialEq)]
pub struct Entry {
    pub name: String,
    pub is_dir: bool,
    pub etag: Option<String>,
    /// Letzte Änderung in ms, nach der Uhr des Servers.
    pub modified: Option<i64>,
    pub size: Option<u64>,
}

/// Eine Datei des Sync-Ordners. Die Reihenfolge ist die beim Kopieren: Bilder vor den Notizen, die sie
/// zeigen, die Löschliste zuletzt.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum File {
    Asset(String),
    /// Ordner und ID. Verschlüsselt immer ohne Ordner, dort liegen alle in der Wurzel.
    Note(Option<String>, String),
    Folders,
    Deletions,
}

/// Zugriff für das Ein- und Ausschalten der Verschlüsselung (Android: `WebDavClient.forMigration`). Dort ist
/// die Antwort ein Beweis, „frei" oder „leer" kostet sonst Notizen. Der normale Sync darf raten, die
/// Leser in [`WebDavClient`] bleiben deshalb nachsichtig.
///
/// Hier gilt: `None` heißt 404 und nichts anderes, `Ok` heißt eindeutig, alles Übrige ist ein Fehler.
/// Umleitungen folgt der Client nicht. Ein PUT landete sonst anderswo oder würde zum GET, dessen 200
/// wie Erfolg aussieht.
///
/// Das zweite Feld erlaubt Änderungen im Klartext-Ordner, siehe [`WebDavClient::strict_plain`].
pub struct StrictClient(WebDavClient, bool);

impl StrictClient {
    /// Antwort nur mit einem Code aus `accept`. 404 kommt als `FolderNotFound`, keine Antwort als
    /// `NetworkError`: Dann ist offen, ob der Server die Anfrage noch ausgeführt hat.
    async fn send(&self, what: &str, request: RequestBuilder, accept: &[u16]) -> Result<Response> {
        let response = request.send().await.map_err(network)?;
        let status = response.status();
        if accept.contains(&status.as_u16()) {
            return Ok(response);
        }
        let location = response.headers().get("location");
        let location = location.map(|l| String::from_utf8_lossy(l.as_bytes()));
        if let (true, Some(to)) = (status.is_redirection(), &location) {
            if let Ok(to) = response.url().join(to) {
                self.0.ensure_same_server(response.url().as_str(), &to)?;
            }
        }
        let target = location.map(|to| format!(" to {to}"));
        Err(match status {
            StatusCode::NOT_FOUND => AppError::FolderNotFound(what.to_string()),
            StatusCode::UNAUTHORIZED => AppError::InvalidCredentials,
            StatusCode::PRECONDITION_FAILED => AppError::PreconditionFailed,
            _ => AppError::WebDav(format!("{what}: {status}{}", target.unwrap_or_default())),
        })
    }

    fn dir_url(&self, dir: Dir) -> String {
        match dir {
            Dir::Notes => self.0.notes_root_url(),
            Dir::Assets => self.0.assets_dir_url(),
        }
    }

    /// Text von `e2ee.json`, wie er dort steht: auch abgeschnitten oder eine Fehlerseite mit 200.
    /// Der Aufrufer vergleicht ihn mit dem eigenen.
    pub async fn marker(&self) -> Result<Option<String>> {
        let request = self
            .0
            .client
            .get(self.0.e2ee_marker_url())
            .header("Authorization", &self.0.auth_header);
        let mut response = match self.send("GET e2ee.json", request, &[200]).await {
            Err(AppError::FolderNotFound(_)) => return Ok(None),
            response => response?,
        };
        let mut body = Vec::new();
        while let Some(chunk) = response.chunk().await.map_err(network)? {
            if push_capped(&mut body, &chunk) {
                return Err(AppError::WebDav("e2ee.json is too large".to_string()));
            }
        }
        String::from_utf8(body)
            .map(Some)
            .map_err(|e| AppError::ParseError(e.to_string()))
    }

    /// Schreibt den Marker, aber nie über einen vorhandenen (`PreconditionFailed`). `Ok` heißt, er
    /// steht Zeichen für Zeichen dort.
    pub async fn create_marker(&self, text: &str) -> Result<()> {
        self.put_marker(text, |put| put.header("If-None-Match", "*"))
            .await
    }

    /// Ersetzt, was dort liegt. Nur für den eigenen Marker, der abgeschnitten ankam. `Ok` wie bei
    /// [`Self::create_marker`].
    // ponytail: ohne `If-Match`, das werten nicht alle Server aus. Zwischen Lesen und Schreiben bleibt
    // ein kleines Fenster.
    pub async fn rewrite_marker(&self, text: &str) -> Result<()> {
        self.put_marker(text, |put| put).await
    }

    async fn put_marker(
        &self,
        text: &str,
        condition: impl FnOnce(RequestBuilder) -> RequestBuilder,
    ) -> Result<()> {
        let request = self
            .0
            .client
            .put(self.0.e2ee_marker_url())
            .header("Authorization", &self.0.auth_header)
            .header("Content-Type", "application/json")
            .body(text.to_string());
        let request = condition(request);
        // 202 und 207 bestätigen den Schreibvorgang nicht (Android-Parität).
        self.send("PUT e2ee.json", request, &[200, 201, 204])
            .await?;
        if self.marker().await?.as_deref() != Some(text) {
            let error = "e2ee.json on the server differs from what was written";
            return Err(AppError::WebDav(error.to_string()));
        }
        Ok(())
    }

    /// `Ok` heißt: Dieser Aufruf hat das Verzeichnis angelegt. Legen zwei Geräte es gleichzeitig an,
    /// bekommt genau eines 201.
    pub async fn create_dir(&self, dir: Dir) -> Result<()> {
        let url = self.dir_url(dir);
        let request = self
            .0
            .client
            .request(MKCOL.clone(), &url)
            .header("Authorization", &self.0.auth_header);
        self.send(&format!("MKCOL {url}"), request, &[201]).await?;
        Ok(())
    }

    /// Löscht ein verschlüsseltes Verzeichnis samt Inhalt in einem DELETE. Schon weg ist auch recht.
    pub async fn remove_dir(&self, dir: Dir) -> Result<()> {
        let url = self.dir_url(dir);
        // Im Klartext-Layout wären das alle Notizen.
        if !self.0.encrypted() {
            return Err(AppError::WebDav(format!("Refused to delete {url}")));
        }
        let request = self
            .0
            .client
            .delete(&url)
            .header("Authorization", &self.0.auth_header)
            .timeout(REMOVE_TIMEOUT);
        // 207 heißt: Ein Teil ist noch da.
        self.gone(&url, request).await
    }

    /// Nur der Marker. Danach hält jedes Gerät an.
    pub async fn remove_marker(&self) -> Result<()> {
        self.delete(&self.0.e2ee_marker_url()).await
    }

    /// Unterordner im Klartext-Layout. Gibt es ihn schon, ist das auch recht (405).
    pub async fn create_folder(&self, folder: &str) -> Result<()> {
        let url = self.0.folder_json_dir_url(folder);
        self.ensure_writable(&url)?;
        let request = self
            .0
            .client
            .request(MKCOL.clone(), &url)
            .header("Authorization", &self.0.auth_header);
        self.send(&format!("MKCOL {url}"), request, &[201, 405])
            .await?;
        Ok(())
    }

    /// Löscht den Unterordner, falls nichts mehr darin liegt.
    pub async fn remove_empty_folder(&self, folder: &str) -> Result<()> {
        let url = self.0.folder_json_dir_url(folder);
        match self.list_url(&url).await? {
            Some(entries) if entries.is_empty() => self.delete(&url).await,
            _ => Ok(()),
        }
    }

    /// Beim Einschalten bleibt der Klartext, wie er ist.
    fn ensure_writable(&self, url: &str) -> Result<()> {
        if self.0.encrypted() || self.1 {
            return Ok(());
        }
        Err(AppError::WebDav(format!("Refused to change {url}")))
    }

    async fn delete(&self, url: &str) -> Result<()> {
        self.ensure_writable(url)?;
        let request = self
            .0
            .client
            .delete(url)
            .header("Authorization", &self.0.auth_header);
        self.gone(url, request).await
    }

    async fn gone(&self, url: &str, request: RequestBuilder) -> Result<()> {
        match self
            .send(&format!("DELETE {url}"), request, &[200, 204])
            .await
        {
            Ok(_) | Err(AppError::FolderNotFound(_)) => Ok(()),
            Err(e) => Err(e),
        }
    }

    /// Alles in `dir`, ohne `dir` selbst.
    pub async fn list(&self, dir: Dir) -> Result<Option<Vec<Entry>>> {
        self.list_url(&self.dir_url(dir)).await
    }

    async fn list_url(&self, url: &str) -> Result<Option<Vec<Entry>>> {
        let request = self.0.propfind(url, "1");
        let response = match self.send(&format!("PROPFIND {url}"), request, &[207]).await {
            Err(AppError::FolderNotFound(_)) => return Ok(None),
            response => response?,
        };
        parse_listing(url, &response.text().await.map_err(network)?).map(Some)
    }

    /// Alle Notizdateien samt Unterordnern. Ist einer davon nicht lesbar, ist es die ganze Liste nicht.
    pub async fn list_notes(&self) -> Result<Option<Vec<NoteFile>>> {
        let folders = self.list_folders().await?;
        Ok(folders.map(|folders| {
            let folders = folders.iter();
            let files =
                folders.flat_map(|(folder, entries)| note_entries(entries, folder.as_deref()));
            files.map(|(file, _)| file).collect()
        }))
    }

    /// Die Wurzel (`None`) und ihre Unterordner mit allem, was darin liegt.
    pub async fn list_folders(&self) -> Result<Option<Vec<(Option<String>, Vec<Entry>)>>> {
        let Some(root) = self.list(Dir::Notes).await? else {
            return Ok(None);
        };
        let mut folders = Vec::new();
        for dir in root.iter().filter(|e| e.is_dir && !self.0.encrypted()) {
            // Versteckte Ordner legt der Server an, dort sucht auch der normale Sync nicht.
            let Some(folder) = sanitize_folder_name(&dir.name) else {
                continue;
            };
            let entries = if folder == dir.name {
                self.list_url(&self.0.folder_json_dir_url(&folder)).await?
            } else {
                None
            };
            let entries = entries.ok_or_else(|| AppError::FolderNotFound(dir.name.clone()))?;
            folders.push((Some(folder), entries));
        }
        folders.insert(0, (None, root));
        Ok(Some(folders))
    }

    /// Notiz aus [`Self::list_notes`]. `ParseError` heißt: Die Datei ist da, aber nicht diese Notiz.
    pub async fn note(&self, file: &NoteFile) -> Result<Note> {
        let note = self.0.get_note(&file.id, file.folder.as_deref()).await?;
        if !note.id.eq_ignore_ascii_case(&file.id) {
            let error = format!("{}.json contains {}", file.id, note.id);
            return Err(AppError::ParseError(error));
        }
        Ok(note)
    }

    /// `folders.json`, ein Fehler auch dann, wenn nur ein Eintrag unlesbar ist.
    pub async fn folders(&self) -> Result<Option<Vec<FolderMeta>>> {
        let url = self.0.folders_file_url();
        let text = self.0.get_shared_file(&url, crypto::FOLDERS).await?;
        let unreadable = || AppError::ParseError("folders.json is not readable".to_string());
        text.map(|t| parse_folders_strict(&t).ok_or_else(unreadable))
            .transpose()
    }

    pub async fn deletions(&self) -> Result<Option<DeletionLedger>> {
        self.0.read_deletions_strict().await
    }

    /// Entschlüsselter Inhalt. `Crypto` heißt: Die Datei ist da, aber unlesbar, etwa halb angekommen.
    pub async fn read(&self, file: &File) -> Result<Option<Vec<u8>>> {
        let (url, context) = self.0.place(file);
        let started = Instant::now();
        let request = self
            .0
            .client
            .get(&url)
            .header("Authorization", &self.0.auth_header)
            .timeout(Duration::MAX);
        let what = format!("GET {url}");
        let response = self.send(&what, request, &[200]);
        let response = tokio::time::timeout(self.0.timeout, response).await;
        let response = match response.map_err(network)? {
            Err(AppError::FolderNotFound(_)) => return Ok(None),
            response => response?,
        };
        let body = self.0.read_body(response, started).await?;
        self.0.open(&context, body).map(Some)
    }

    /// Löscht eine Datei. Schon weg ist auch recht.
    pub async fn remove(&self, file: &File) -> Result<()> {
        self.delete(&self.0.place(file).0).await
    }

    /// Schreibt oder ersetzt eine Datei. Ob alles ankam, sagt erst [`Self::read`].
    pub async fn write(&self, file: &File, content: Vec<u8>) -> Result<()> {
        let (url, context) = self.0.place(file);
        self.ensure_writable(&url)?;
        let content = self.0.seal(&context, content)?;
        let request = self
            .0
            .client
            .put(&url)
            .header("Authorization", &self.0.auth_header)
            .header("Content-Type", "application/octet-stream")
            .timeout(self.0.time_for(content.len()))
            .body(content);
        // 202 und 207 bestätigen den Schreibvorgang nicht (Android-Parität).
        self.send(&format!("PUT {url}"), request, &[200, 201, 204])
            .await?;
        Ok(())
    }
}

/// Die Notizdateien unter den Einträgen von `folder`, je mit dem Eintrag selbst.
pub fn note_entries<'a>(entries: &'a [Entry], folder: Option<&str>) -> Vec<(NoteFile, &'a Entry)> {
    let notes = entries.iter().filter(|e| !e.is_dir).filter_map(|e| {
        let id = UUID_PATTERN.captures(&e.name)?;
        let file = NoteFile {
            id: id[1].to_string(),
            folder: folder.map(str::to_string),
            etag: e.etag.clone(),
        };
        (id[0] == e.name).then_some((file, e))
    });
    notes.collect()
}

fn last_modified(props: &str) -> Option<i64> {
    let found = LAST_MODIFIED_PATTERN.captures(props)?;
    let time = chrono::DateTime::parse_from_rfc2822(found[1].trim()).ok()?;
    Some(time.timestamp_millis())
}

/// Einträge der PROPFIND-Antwort auf `dir`, ohne `dir` selbst. [`note_files`] und
/// [`parse_server_assets`] übergehen, was sie nicht verstehen. Hier ist jede Lücke ein Fehler: Die
/// Antwort muss vollständig sein, `dir` genau einmal nennen und jeden Eintrag lesbar melden (Android:
/// `PropfindParser`, `strict`).
fn parse_listing(dir: &str, text: &str) -> Result<Vec<Entry>> {
    let unusable = |why: &str| AppError::WebDav(format!("Unusable listing of {dir}: {why}"));
    let base = Url::parse(dir).map_err(|e| unusable(&e.to_string()))?;
    let root = path_segments(&base).ok_or_else(|| unusable("address"))?;

    let blocks: Vec<_> = RESPONSE_BLOCK_PATTERN.captures_iter(text).collect();
    if !MULTISTATUS_END_PATTERN.is_match(text)
        || RESPONSE_START_PATTERN.find_iter(text).count() != blocks.len()
    {
        return Err(unusable("incomplete or not WebDAV"));
    }
    let mut entries = Vec::new();
    let mut own = 0;
    for block in &blocks {
        // Server schreiben denselben Pfad absolut, mit Host oder mit `//`.
        let href = HREF_PATTERN.captures(&block[1]);
        let href = href.map_or(String::new(), |c| c[1].trim().replace("&amp;", "&"));
        let url = base.join(&href).ok().filter(|_| !href.is_empty());
        let path = url
            .and_then(|u| path_segments(&u))
            .ok_or_else(|| unusable("entry without a valid address"))?;
        let props: String = PROPSTAT_PATTERN
            .captures_iter(&block[1])
            .filter(|c| STATUS_OK_PATTERN.is_match(&c[1]))
            .map(|c| c[1].to_string())
            .collect();
        // Ein Ordner, der als Datei gälte, wäre eine Lücke: Niemand sähe hinein.
        let is_dir = COLLECTION_PATTERN.is_match(&props);
        if props.is_empty() || (href.ends_with('/') && !is_dir) {
            return Err(unusable("entry without properties"));
        }
        match path.strip_prefix(root.as_slice()) {
            Some([]) if is_dir => own += 1,
            Some([name]) => entries.push(Entry {
                name: name.clone(),
                is_dir,
                etag: ETAG_PATTERN
                    .captures(&props)
                    .map(|c| c[1].trim().to_string())
                    .filter(|e| !e.is_empty()),
                modified: last_modified(&props),
                size: LENGTH_PATTERN
                    .captures(&props)
                    .and_then(|c| c[1].parse().ok()),
            }),
            _ => return Err(unusable("entry from elsewhere")),
        }
    }
    if own != 1 {
        return Err(unusable("the folder itself is missing"));
    }
    Ok(entries)
}

/// Dekodierte Segmente eines Pfads. `None`, wenn ein unkodiertes `?` oder `#` ihn abschneidet.
fn path_segments(url: &Url) -> Option<Vec<String>> {
    if url.query().is_some() || url.fragment().is_some() {
        return None;
    }
    let segments = url.path_segments()?.filter(|s| !s.is_empty());
    segments
        .map(|s| urlencoding::decode(s).ok().map(|s| s.into_owned()))
        .collect()
}

/// Der Rest eines Uploads, den dieses Gerät (noch) nicht ersetzen darf.
pub fn incomplete(file: &str) -> AppError {
    AppError::ParseError(format!(
        "{file} is incomplete, waiting for the other device"
    ))
}

fn parse_folders(json: &[u8]) -> Result<Vec<FolderMeta>> {
    let unreadable = |e: &dyn std::fmt::Display| AppError::ParseError(format!("folders.json: {e}"));
    // Keine Liste: ein anderes Format, das hier niemand überschreiben darf.
    serde_json::from_slice::<Vec<serde::de::IgnoredAny>>(json).map_err(|e| unreadable(&e))?;
    let text = std::str::from_utf8(json).map_err(|e| unreadable(&e))?;
    Ok(parse_folders_json(text))
}

pub fn parse_deletions(json: &[u8]) -> Result<DeletionLedger> {
    let ledger: DeletionLedger = serde_json::from_slice(json)
        .map_err(|e| AppError::ParseError(format!("deletions.json: {e}")))?;
    // Kein `ParseError`: Ein neueres Format ist nicht kaputt, und niemand darf es ersetzen.
    if ledger.version > 1 {
        let version = ledger.version;
        return Err(AppError::WebDav(format!(
            "deletions.json has version {version}, please update the app"
        )));
    }
    Ok(ledger)
}

/// Fügt einen Lösch-Eintrag in ein Ledger ein, dedupliziert nach id (neuestes
/// `deleted_at` gewinnt) und bereinigt Einträge älter als `retention_ms`.
pub fn merge_deletion(
    mut ledger: DeletionLedger,
    id: &str,
    device_id: &str,
    now: i64,
    retention_ms: i64,
) -> DeletionLedger {
    ledger.version = 1;
    if let Some(pos) = ledger.deleted_notes.iter().position(|r| r.id == id) {
        if ledger.deleted_notes[pos].deleted_at >= now {
            // Vorhandener Eintrag ist neuer oder gleich alt → nur bereinigen
            ledger
                .deleted_notes
                .retain(|r| now - r.deleted_at <= retention_ms);
            return ledger;
        }
        ledger.deleted_notes.remove(pos);
    }
    ledger.deleted_notes.push(DeletionRecord {
        id: id.to_string(),
        deleted_at: now,
        device_id: device_id.to_string(),
    });
    ledger
        .deleted_notes
        .retain(|r| now - r.deleted_at <= retention_ms);
    ledger
}

/// Vergleicht zwei ETags formattolerant: `W/"abc"`, `"abc"` und `abc` gelten als gleich.
///
/// Derselbe Server liefert denselben Wert im PUT-`ETag`-Header anders als im PROPFIND-`getetag`.
/// Ohne die Normalisierung gäbe das Phantom-Konflikte. `None` matcht nie — „kein ETag" ist keine
/// Aussage über Gleichheit. Android-Parität: `etagsMatch`.
pub fn etags_match(a: Option<&str>, b: Option<&str>) -> bool {
    match (a, b) {
        (Some(a), Some(b)) => normalize_etag(a) == normalize_etag(b),
        _ => false,
    }
}

/// Nextcloud kodiert die Quotes im PROPFIND als `&quot;`, in der PUT-Antwort nicht.
fn normalize_etag(etag: &str) -> &str {
    etag.trim()
        .trim_start_matches("W/")
        .trim_start_matches("w/")
        .trim_start_matches("&quot;")
        .trim_end_matches("&quot;")
        .trim_matches('"')
}

/// Formt einen gespeicherten ETag zu einem gültigen `If-Match`-Wert.
/// Gespeichert wird der rohe Server-Wert — mit Quotes, ohne, oder als schwacher Tag (`W/"abc"`).
/// `If-Match` verlangt einen starken, gequoteten Entity-Tag.
fn to_if_match_value(etag: &str) -> String {
    format!("\"{}\"", normalize_etag(etag))
}

/// Klartext eines `href`. Apache und hacdias/webdav lassen `&` im Pfad stehen, im XML steht dann
/// `&amp;`: Ohne die Umwandlung hieße der Ordner „A & B" hier „A &amp; B" und wäre nicht lesbar.
fn decode_href(href: &str) -> String {
    let href = href.replace("&amp;", "&");
    match urlencoding::decode(&href) {
        Ok(decoded) => decoded.into_owned(),
        Err(_) => href,
    }
}

/// Ist dieser Response-Block ein Verzeichnis? `/` am `href`-Ende **oder** Ordner-Marker im Block
/// (Android-Parität; Koofr schickt Ordner ohne `/` am Ende).
fn is_collection(block: &str, href: &str) -> bool {
    href.ends_with('/') || COLLECTION_PATTERN.is_match(block)
}

/// Notizdateien aus der PROPFIND-Antwort auf `folder`.
fn note_files(text: &str, folder: Option<&str>) -> Vec<NoteFile> {
    let mut etags = parse_note_etags(text);
    let decoded = urlencoding::decode(text).unwrap_or_else(|_| text.into());
    let mut files: Vec<NoteFile> = Vec::new();
    for cap in UUID_PATTERN
        .captures_iter(&decoded)
        .chain(UUID_PATTERN.captures_iter(text))
    {
        let id = cap[1].to_lowercase();
        if !files.iter().any(|f| f.id == id) {
            files.push(NoteFile {
                etag: etags.remove(&id),
                folder: folder.map(str::to_owned),
                id,
            });
        }
    }
    files
}

/// Sammelt `{uuid}.json` → ETag aus den Response-Blöcken einer PROPFIND-Antwort.
/// Reine Funktion (wie `parse_server_assets`), damit sie ohne Server testbar ist.
fn parse_note_etags(text: &str) -> HashMap<String, String> {
    let mut result = HashMap::new();
    for block_cap in RESPONSE_BLOCK_PATTERN.captures_iter(text) {
        let block = &block_cap[1];
        let Some(href_cap) = HREF_PATTERN.captures(block) else {
            continue;
        };
        let href = href_cap[1].trim();
        let decoded = decode_href(href);
        let Some(id) = UUID_PATTERN.captures(&decoded).map(|c| c[1].to_lowercase()) else {
            continue;
        };
        let Some(etag) = ETAG_PATTERN
            .captures(block)
            .map(|c| c[1].trim().to_string())
            .filter(|e| !e.is_empty())
        else {
            continue;
        };
        result.insert(id, etag);
    }
    result
}

/// Namen mit Änderungszeit, und Größen nach Namen.
type ServerAssets = (Vec<(String, Option<i64>)>, HashMap<String, u64>);

/// Parst die Response-Blöcke einer PROPFIND-Antwort auf `{sync_folder}-assets/` in
/// (Dateiname, mtime-in-ms) Paare. Reine Funktion, unabhängig von `WebDavClient` testbar.
fn parse_server_assets(text: &str) -> Vec<(String, Option<i64>)> {
    asset_blocks(text)
        .map(|(name, block)| (name, last_modified(block)))
        .collect()
}

fn parse_asset_sizes(text: &str) -> HashMap<String, u64> {
    let sizes = asset_blocks(text).filter_map(|(name, block)| {
        let size = LENGTH_PATTERN.captures(block)?;
        Some((name, size[1].parse().ok()?))
    });
    sizes.collect()
}

/// Name und Response-Block je Datei.
fn asset_blocks(text: &str) -> impl Iterator<Item = (String, &str)> {
    RESPONSE_BLOCK_PATTERN
        .captures_iter(text)
        .filter_map(|found| {
            let block = found.get(1)?.as_str();
            let href = HREF_PATTERN.captures(block)?.get(1)?.as_str().trim();
            if is_collection(block, href) {
                return None; // das Verzeichnis selbst
            }
            let decoded = decode_href(href);
            let name = decoded.rsplit('/').next().filter(|s| !s.is_empty())?;
            Some((name.to_string(), block))
        })
}

fn sanitize_filename(title: &str, id: &str) -> String {
    let sanitized: String = title
        .chars()
        .map(|c| match c {
            '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|' => '_',
            // Etwa ein Tab. Kodiert käme er wirklich in den Dateinamen.
            _ if c.is_control() => ' ',
            _ => c,
        })
        .collect::<String>()
        .trim()
        .to_string();

    if sanitized.is_empty() {
        format!("untitled-{}", &id[..8.min(id.len())])
    } else {
        sanitized
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Helper: run the sync-folder sanitization logic extracted from WebDavClient::new
    fn sanitize_sync_folder(input: &str) -> String {
        let sanitized: String = input
            .chars()
            .filter(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '-')
            .collect();
        if sanitized.is_empty() {
            "notes".to_string()
        } else {
            sanitized.chars().take(50).collect()
        }
    }

    #[test]
    fn test_sanitize_sync_folder() {
        // Normal cases
        assert_eq!(sanitize_sync_folder("notes"), "notes");
        assert_eq!(sanitize_sync_folder("my-notes"), "my-notes");
        assert_eq!(sanitize_sync_folder("my_notes"), "my_notes");
        assert_eq!(sanitize_sync_folder("Notes123"), "Notes123");
        // Empty → default
        assert_eq!(sanitize_sync_folder(""), "notes");
        assert_eq!(sanitize_sync_folder("!!!"), "notes");
        // Non-ASCII must be stripped (not passed through as Unicode alphanumeric)
        assert_eq!(sanitize_sync_folder("café"), "caf");
        assert_eq!(sanitize_sync_folder("Nötig"), "Ntig");
        assert_eq!(sanitize_sync_folder("📝notes"), "notes");
        // Spaces and slashes stripped
        assert_eq!(sanitize_sync_folder("my notes"), "mynotes");
        assert_eq!(sanitize_sync_folder("my/notes"), "mynotes");
        // Max 50 chars enforced
        let long = "a".repeat(60);
        assert_eq!(sanitize_sync_folder(&long).len(), 50);
    }

    #[test]
    fn test_sanitize_filename() {
        let id = "abcdef12-0000-0000-0000-000000000000";
        assert_eq!(sanitize_filename("Normal Title", id), "Normal Title");
        assert_eq!(sanitize_filename("With/Slash", id), "With_Slash");
        assert_eq!(sanitize_filename("Test:Colon", id), "Test_Colon");
        assert_eq!(sanitize_filename("Multi<>Special", id), "Multi__Special");
        assert_eq!(sanitize_filename("  Trimmed  ", id), "Trimmed");
        assert_eq!(sanitize_filename("a\tb\nc\u{7f}", id), "a b c");
        assert_eq!(sanitize_filename("\t", id), "untitled-abcdef12");
        assert_eq!(sanitize_filename("", id), "untitled-abcdef12");
        assert_eq!(sanitize_filename("   ", id), "untitled-abcdef12");
    }

    // ── Folder URL-Builder Tests ─────────────────────────────────────────────────
    // Prüft dass die URL-Builder das korrekte %20-Encoding für Leerzeichen liefern
    // (Android verwendet URLEncoder…replace("+","%20")).

    fn make_client() -> WebDavClient {
        WebDavClient {
            client: Client::builder()
                .danger_accept_invalid_certs(true)
                .build()
                .unwrap(),
            timeout: REQUEST_TIMEOUT,
            base_url: "http://server".to_string(),
            auth_header: "Basic dGVzdA==".to_string(),
            sync_folder: "notes".to_string(),
            preconditions_unsupported: Arc::new(AtomicBool::new(false)),
            master_key: None,
        }
    }

    #[test]
    fn test_encrypted_layout_is_flat_and_next_to_the_plain_folder() {
        let c = make_client().with_key(vec![0; 32]);
        assert_eq!(
            c.note_json_url(Some("Work"), "abc-123"),
            "http://server/notes-e2ee/abc-123.json"
        );
        assert_eq!(
            c.folders_file_url(),
            "http://server/notes-e2ee/folders.json"
        );
        assert_eq!(
            c.deletions_file_url(),
            "http://server/notes-e2ee/deletions.json"
        );
        assert_eq!(
            c.asset_url("a.png"),
            "http://server/notes-e2ee-assets/a.png"
        );
        // Marker und Klartext-Nachbarn hängen nie am Layout.
        assert_eq!(c.e2ee_marker_url(), make_client().e2ee_marker_url());
        assert_eq!(
            c.folder_json_dir_url("Work"),
            make_client().folder_json_dir_url("Work")
        );
        let listing = r#"<d:response><d:href>/notes-e2ee/</d:href><d:resourcetype><d:collection/></d:resourcetype></d:response>
<d:response><d:href>/notes-e2ee/Work/</d:href><d:resourcetype><d:collection/></d:resourcetype></d:response>"#;
        assert!(c.extract_subdirs_from_propfind(listing).is_empty());
    }

    #[test]
    fn test_note_json_url_root() {
        let c = make_client();
        let url = c.note_json_url(None, "abc-123");
        assert_eq!(url, "http://server/notes/abc-123.json");
    }

    #[test]
    fn test_note_json_url_folder() {
        let c = make_client();
        let url = c.note_json_url(Some("Work"), "abc-123");
        assert_eq!(url, "http://server/notes/Work/abc-123.json");
    }

    #[test]
    fn test_note_json_url_folder_with_space() {
        let c = make_client();
        let url = c.note_json_url(Some("My Folder"), "abc-123");
        // Space must be encoded as %20 (not +)
        assert!(url.contains("%20"), "space must be %20-encoded: {}", url);
        assert_eq!(url, "http://server/notes/My%20Folder/abc-123.json");
    }

    #[test]
    fn test_note_md_url_root() {
        let c = make_client();
        let url = c.note_md_url(None, "My Note");
        assert_eq!(url, "http://server/notes-md/My%20Note.md");
    }

    #[test]
    fn test_note_md_url_folder() {
        let c = make_client();
        let url = c.note_md_url(Some("Work"), "My Note");
        assert_eq!(url, "http://server/notes-md/Work/My%20Note.md");
    }

    #[test]
    fn test_folder_json_dir_url() {
        let c = make_client();
        assert_eq!(c.folder_json_dir_url("Work"), "http://server/notes/Work/");
        // Space → %20
        assert_eq!(
            c.folder_json_dir_url("My Folder"),
            "http://server/notes/My%20Folder/"
        );
    }

    #[test]
    fn test_folder_md_dir_url() {
        let c = make_client();
        assert_eq!(c.folder_md_dir_url("Work"), "http://server/notes-md/Work/");
    }

    #[test]
    fn test_folders_file_url() {
        let c = make_client();
        assert_eq!(c.folders_file_url(), "http://server/notes/folders.json");
    }

    #[test]
    fn test_assets_dir_url() {
        let c = make_client();
        assert_eq!(c.assets_dir_url(), "http://server/notes-assets/");
    }

    #[test]
    fn test_asset_url_encodes_name() {
        let c = make_client();
        assert_eq!(
            c.asset_url("abc1234567890def.webp"),
            "http://server/notes-assets/abc1234567890def.webp"
        );
    }

    // ── parse_server_assets ─────────────────────────────────────────────────────

    // ── ETag-Helfer ─────────────────────────────────────────────────────────────────────────

    #[test]
    fn test_etags_match_ignores_weak_prefix_and_quotes() {
        assert!(etags_match(Some("W/\"abc123\""), Some("\"abc123\"")));
        assert!(etags_match(Some("\"abc123\""), Some("abc123")));
        assert!(etags_match(Some(" \"abc\" "), Some("abc")));
        assert!(etags_match(Some("w/\"abc\""), Some("W/abc")));
        assert!(etags_match(Some("&quot;abc&quot;"), Some("\"abc\"")));
    }

    #[test]
    fn test_etags_match_different_values() {
        assert!(!etags_match(Some("\"abc\""), Some("\"def\"")));
    }

    #[test]
    fn test_etags_match_none_never_matches() {
        // „Kein ETag" ist keine Aussage über Gleichheit — auch nicht None == None.
        assert!(!etags_match(None, Some("\"abc\"")));
        assert!(!etags_match(Some("\"abc\""), None));
        assert!(!etags_match(None, None));
    }

    #[test]
    fn test_to_if_match_value_always_strong_and_quoted() {
        assert_eq!(to_if_match_value("W/\"abc\""), "\"abc\"");
        assert_eq!(to_if_match_value("abc"), "\"abc\"");
        assert_eq!(to_if_match_value("W/&quot;abc&quot;"), "\"abc\"");
        assert_eq!(to_if_match_value(" \"abc\" "), "\"abc\"");
    }

    #[test]
    fn test_parse_note_etags_maps_uuid_to_etag() {
        let xml = r#"<?xml version="1.0"?>
<d:multistatus xmlns:d="DAV:">
  <d:response>
    <d:href>/notes/</d:href>
    <d:propstat><d:prop><d:getetag>"dir"</d:getetag></d:prop></d:propstat>
  </d:response>
  <d:response>
    <d:href>/notes/AAAAAAAA-BBBB-CCCC-DDDD-EEEEEEEEEEEE.json</d:href>
    <d:propstat><d:prop><d:getetag>W/"abc123"</d:getetag></d:prop></d:propstat>
  </d:response>
  <d:response>
    <d:href>/notes/11111111-2222-3333-4444-555555555555.json</d:href>
    <d:propstat><d:prop><d:getlastmodified>Mon, 01 Jan 2024 00:00:00 GMT</d:getlastmodified></d:prop></d:propstat>
  </d:response>
</d:multistatus>"#;
        let map = parse_note_etags(xml);
        // Verzeichnis-Block enthält keine UUID → kein Eintrag; ID wird lowercased.
        assert_eq!(map.len(), 1);
        assert_eq!(
            map.get("aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee")
                .map(|s| s.as_str()),
            Some("W/\"abc123\"")
        );
    }

    #[test]
    fn test_parse_note_etags_url_encoded_and_apache_namespace() {
        let xml = r#"<D:multistatus xmlns:D="DAV:">
  <D:response>
    <D:href>/notes/Mein%20Ordner/11111111-2222-3333-4444-555555555555.json</D:href>
    <D:propstat><D:prop><lp1:getetag>"deadbeef"</lp1:getetag></D:prop></D:propstat>
  </D:response>
</D:multistatus>"#;
        let map = parse_note_etags(xml);
        assert_eq!(
            map.get("11111111-2222-3333-4444-555555555555")
                .map(|s| s.as_str()),
            Some("\"deadbeef\"")
        );
    }

    #[test]
    fn test_parse_note_etags_empty_body() {
        assert!(parse_note_etags("").is_empty());
    }

    #[test]
    fn test_parse_server_assets_extracts_name_and_mtime() {
        let body = r#"<?xml version="1.0"?>
<d:multistatus xmlns:d="DAV:">
  <d:response>
    <d:href>/dav/notes-assets/</d:href>
  </d:response>
  <d:response>
    <d:href>/dav/notes-assets/abc123.webp</d:href>
    <d:propstat><d:prop>
      <d:getlastmodified>Wed, 04 Feb 2026 10:25:29 GMT</d:getlastmodified>
    </d:prop></d:propstat>
  </d:response>
</d:multistatus>"#;
        let assets = parse_server_assets(body);
        assert_eq!(assets.len(), 1, "directory entry itself must be skipped");
        assert_eq!(assets[0].0, "abc123.webp");
        assert!(assets[0].1.is_some());
    }

    #[test]
    fn test_parse_server_assets_missing_mtime_is_none() {
        let body = r#"<d:response><d:href>/dav/notes-assets/no-mtime.png</d:href></d:response>"#;
        let assets = parse_server_assets(body);
        assert_eq!(assets.len(), 1);
        assert_eq!(assets[0].1, None);
    }

    #[test]
    fn test_parse_server_assets_empty_body() {
        assert!(parse_server_assets("").is_empty());
    }

    #[test]
    fn test_extract_subdirs_skips_root_and_uuid_files() {
        let c = make_client();
        // Simulate a PROPFIND response with hrefs
        let propfind_body = r#"<?xml version="1.0"?>
<d:multistatus xmlns:d="DAV:">
  <d:response>
    <d:href>/dav/notes/</d:href>
  </d:response>
  <d:response>
    <d:href>/dav/notes/11111111-1111-1111-1111-111111111111.json</d:href>
  </d:response>
  <d:response>
    <d:href>/dav/notes/folders.json</d:href>
  </d:response>
  <d:response>
    <d:href>/dav/notes/Work/</d:href>
  </d:response>
  <d:response>
    <d:href>/dav/notes/My%20Notes/</d:href>
  </d:response>
</d:multistatus>"#;

        let subdirs = c.extract_subdirs_from_propfind(propfind_body);
        assert_eq!(
            subdirs.len(),
            2,
            "should find Work and My Notes: {:?}",
            subdirs
        );
        assert!(subdirs.contains(&"Work".to_string()));
        assert!(subdirs.contains(&"My Notes".to_string()));
    }

    #[test]
    fn test_extract_subdirs_deduplicates() {
        let c = make_client();
        let body = r#"
<d:response><d:href>/dav/notes/Work/</d:href></d:response>
<d:response><d:href>/dav/notes/Work/</d:href></d:response>
"#;
        let subdirs = c.extract_subdirs_from_propfind(body);
        assert_eq!(subdirs.len(), 1);
    }

    // Echte Koofr-Antworten (Issue #10, 04.10.2026): Ordner-hrefs ohne `/` am Ende, als
    // Ordner erkennbar nur an `<D:collection/>`. Leere Live-Properties stehen in einem
    // zweiten `404`-propstat.
    const KOOFR_PROPFIND_ROOT: &str = r#"<?xml version="1.0" encoding="UTF-8"?><D:multistatus xmlns:D="DAV:"><D:response><D:href>/dav/Koofr/notes</D:href><D:propstat><D:prop><D:displayname>notes</D:displayname><D:resourcetype><D:collection xmlns:D="DAV:"/></D:resourcetype><D:getlastmodified>Sun, 04 Oct 2026 15:54:17 GMT</D:getlastmodified></D:prop><D:status>HTTP/1.1 200 OK</D:status></D:propstat><D:propstat><D:prop><D:getcontenttype></D:getcontenttype><D:getetag></D:getetag></D:prop><D:status>HTTP/1.1 404 Not Found</D:status></D:propstat></D:response><D:response><D:href>/dav/Koofr/notes/folders.json</D:href><D:propstat><D:prop><D:displayname>folders.json</D:displayname><D:getcontenttype>application/json</D:getcontenttype><D:resourcetype></D:resourcetype><D:getlastmodified>Sun, 04 Oct 2026 15:54:21 GMT</D:getlastmodified><D:getetag>"18db5e92cbb866803c"</D:getetag></D:prop><D:status>HTTP/1.1 200 OK</D:status></D:propstat></D:response><D:response><D:href>/dav/Koofr/notes/ideas</D:href><D:propstat><D:prop><D:displayname>ideas</D:displayname><D:resourcetype><D:collection xmlns:D="DAV:"/></D:resourcetype><D:getlastmodified>Sun, 04 Oct 2026 15:54:18 GMT</D:getlastmodified></D:prop><D:status>HTTP/1.1 200 OK</D:status></D:propstat><D:propstat><D:prop><D:getcontenttype></D:getcontenttype><D:getetag></D:getetag></D:prop><D:status>HTTP/1.1 404 Not Found</D:status></D:propstat></D:response></D:multistatus>"#;

    const KOOFR_PROPFIND_IDEAS: &str = r#"<?xml version="1.0" encoding="UTF-8"?><D:multistatus xmlns:D="DAV:"><D:response><D:href>/dav/Koofr/notes/ideas</D:href><D:propstat><D:prop><D:displayname>ideas</D:displayname><D:resourcetype><D:collection xmlns:D="DAV:"/></D:resourcetype><D:getlastmodified>Sun, 04 Oct 2026 15:54:18 GMT</D:getlastmodified></D:prop><D:status>HTTP/1.1 200 OK</D:status></D:propstat><D:propstat><D:prop><D:getcontenttype></D:getcontenttype><D:getetag></D:getetag></D:prop><D:status>HTTP/1.1 404 Not Found</D:status></D:propstat></D:response><D:response><D:href>/dav/Koofr/notes/ideas/f58d47ad-5b35-456c-841b-eed400b74b6b.json</D:href><D:propstat><D:prop><D:displayname>f58d47ad-5b35-456c-841b-eed400b74b6b.json</D:displayname><D:getcontenttype>application/json</D:getcontenttype><D:resourcetype></D:resourcetype><D:getlastmodified>Sun, 04 Oct 2026 15:54:21 GMT</D:getlastmodified><D:getetag>"18db5e92edb1e900ef"</D:getetag></D:prop><D:status>HTTP/1.1 200 OK</D:status></D:propstat></D:response></D:multistatus>"#;

    #[test]
    fn test_extract_subdirs_koofr() {
        let c = make_client();
        assert_eq!(
            c.extract_subdirs_from_propfind(KOOFR_PROPFIND_ROOT),
            vec!["ideas".to_string()]
        );
    }

    #[test]
    fn test_parse_note_etags_koofr() {
        let map = parse_note_etags(KOOFR_PROPFIND_IDEAS);
        assert_eq!(map.len(), 1);
        assert_eq!(
            map.get("f58d47ad-5b35-456c-841b-eed400b74b6b")
                .map(|s| s.as_str()),
            Some("\"18db5e92edb1e900ef\"")
        );
    }

    #[test]
    fn test_extract_subdirs_collection_without_slash() {
        let c = make_client();
        let body = r#"<d:multistatus xmlns:d="DAV:">
<d:response><d:href>/dav/notes</d:href><d:propstat><d:prop><d:resourcetype><d:collection/></d:resourcetype></d:prop></d:propstat></d:response>
<d:response><d:href>/dav/notes/Work</d:href><d:propstat><d:prop><d:resourcetype><d:collection/></d:resourcetype></d:prop></d:propstat></d:response>
<d:response><d:href>/dav/notes/Old</d:href><d:propstat><d:prop><d:getcontenttype>httpd/unix-directory</d:getcontenttype></d:prop></d:propstat></d:response>
</d:multistatus>"#;
        assert_eq!(
            c.extract_subdirs_from_propfind(body),
            vec!["Work".to_string(), "Old".to_string()]
        );
    }

    #[test]
    fn test_extract_subdirs_files_never_folders() {
        let c = make_client();
        let body = r#"<d:multistatus xmlns:d="DAV:">
<d:response><d:href>/dav/notes/folders.json</d:href><d:propstat><d:prop><d:resourcetype/><d:getcontenttype>application/json</d:getcontenttype></d:prop></d:propstat></d:response>
<d:response><d:href>/dav/notes/11111111-1111-1111-1111-111111111111.json</d:href><d:propstat><d:prop><d:resourcetype></d:resourcetype></d:prop></d:propstat></d:response>
</d:multistatus>"#;
        assert!(c.extract_subdirs_from_propfind(body).is_empty());
    }

    #[test]
    fn test_parse_server_assets_koofr_skips_directory() {
        // Echte Koofr-Antwort auf `notes-assets/` mit einer Datei.
        let body = r#"<?xml version="1.0" encoding="UTF-8"?><D:multistatus xmlns:D="DAV:"><D:response><D:href>/dav/Koofr/notes-assets</D:href><D:propstat><D:prop><D:displayname>notes-assets</D:displayname><D:resourcetype><D:collection xmlns:D="DAV:"/></D:resourcetype><D:getlastmodified>Sun, 04 Oct 2026 15:56:48 GMT</D:getlastmodified></D:prop><D:status>HTTP/1.1 200 OK</D:status></D:propstat><D:propstat><D:prop><D:getcontenttype></D:getcontenttype><D:getetag></D:getetag></D:prop><D:status>HTTP/1.1 404 Not Found</D:status></D:propstat></D:response><D:response><D:href>/dav/Koofr/notes-assets/abc123.webp</D:href><D:propstat><D:prop><D:displayname>abc123.webp</D:displayname><D:getcontenttype>image/webp</D:getcontenttype><D:resourcetype></D:resourcetype><D:getlastmodified>Sun, 04 Oct 2026 16:31:09 GMT</D:getlastmodified><D:getetag>"18db6094f2de86004"</D:getetag></D:prop><D:status>HTTP/1.1 200 OK</D:status></D:propstat></D:response></D:multistatus>"#;
        let assets = parse_server_assets(body);
        assert_eq!(
            assets.len(),
            1,
            "directory entry must be skipped: {assets:?}"
        );
        assert_eq!(assets[0].0, "abc123.webp");
    }

    // Echte Antworten fremder Server (04.10.2026). Apache 2.4.69 (mod_dav) setzt Namespaces an
    // `<D:response xmlns:lp1=…>` und gibt Live-Properties als `lp1:` aus, WsgiDAV 4.3.5 nimmt
    // `ns0:` als Präfix und liefert ETags ohne Quotes.
    const APACHE_PROPFIND_ROOT: &str = r#"<?xml version="1.0" encoding="utf-8"?>
<D:multistatus xmlns:D="DAV:" xmlns:ns0="DAV:">
<D:response xmlns:lp1="DAV:" xmlns:lp2="http://apache.org/dav/props/" xmlns:g0="DAV:">
<D:href>/dav/notes/</D:href>
<D:propstat>
<D:prop>
<D:getcontenttype>httpd/unix-directory</D:getcontenttype>
<lp1:resourcetype><D:collection/></lp1:resourcetype>
<lp1:getlastmodified>Sun, 04 Oct 2026 16:37:00 GMT</lp1:getlastmodified>
<lp1:getetag>"50-65d065fe81930"</lp1:getetag>
</D:prop>
<D:status>HTTP/1.1 200 OK</D:status>
</D:propstat>
<D:propstat>
<D:prop>
<g0:displayname/>
</D:prop>
<D:status>HTTP/1.1 404 Not Found</D:status>
</D:propstat>
</D:response>
<D:response xmlns:lp1="DAV:" xmlns:lp2="http://apache.org/dav/props/" xmlns:g0="DAV:">
<D:href>/dav/notes/folders.json</D:href>
<D:propstat>
<D:prop>
<D:getcontenttype>application/json</D:getcontenttype>
<lp1:resourcetype/>
<lp1:getlastmodified>Sun, 04 Oct 2026 16:37:00 GMT</lp1:getlastmodified>
<lp1:getetag>"55-65d065fe81930"</lp1:getetag>
</D:prop>
<D:status>HTTP/1.1 200 OK</D:status>
</D:propstat>
<D:propstat>
<D:prop>
<g0:displayname/>
</D:prop>
<D:status>HTTP/1.1 404 Not Found</D:status>
</D:propstat>
</D:response>
<D:response xmlns:lp1="DAV:" xmlns:lp2="http://apache.org/dav/props/" xmlns:g0="DAV:">
<D:href>/dav/notes/ideas/</D:href>
<D:propstat>
<D:prop>
<D:getcontenttype>httpd/unix-directory</D:getcontenttype>
<lp1:resourcetype><D:collection/></lp1:resourcetype>
<lp1:getlastmodified>Sun, 04 Oct 2026 16:36:06 GMT</lp1:getlastmodified>
<lp1:getetag>"3c-65d065cac94d4"</lp1:getetag>
</D:prop>
<D:status>HTTP/1.1 200 OK</D:status>
</D:propstat>
<D:propstat>
<D:prop>
<g0:displayname/>
</D:prop>
<D:status>HTTP/1.1 404 Not Found</D:status>
</D:propstat>
</D:response>
</D:multistatus>"#;

    const APACHE_PROPFIND_IDEAS: &str = r#"<?xml version="1.0" encoding="utf-8"?>
<D:multistatus xmlns:D="DAV:" xmlns:ns0="DAV:">
<D:response xmlns:lp1="DAV:" xmlns:lp2="http://apache.org/dav/props/" xmlns:g0="DAV:">
<D:href>/dav/notes/ideas/</D:href>
<D:propstat>
<D:prop>
<D:getcontenttype>httpd/unix-directory</D:getcontenttype>
<lp1:resourcetype><D:collection/></lp1:resourcetype>
<lp1:getlastmodified>Sun, 04 Oct 2026 16:34:36 GMT</lp1:getlastmodified>
<lp1:getetag>W/"3c-65d0657523f23"</lp1:getetag>
</D:prop>
<D:status>HTTP/1.1 200 OK</D:status>
</D:propstat>
<D:propstat>
<D:prop>
<g0:displayname/>
</D:prop>
<D:status>HTTP/1.1 404 Not Found</D:status>
</D:propstat>
</D:response>
<D:response xmlns:lp1="DAV:" xmlns:lp2="http://apache.org/dav/props/" xmlns:g0="DAV:">
<D:href>/dav/notes/ideas/aaaaaaaa-1111-2222-3333-444444444444.json</D:href>
<D:propstat>
<D:prop>
<D:getcontenttype>application/json</D:getcontenttype>
<lp1:resourcetype/>
<lp1:getlastmodified>Sun, 04 Oct 2026 16:34:36 GMT</lp1:getlastmodified>
<lp1:getetag>W/"ea-65d0657523f23"</lp1:getetag>
</D:prop>
<D:status>HTTP/1.1 200 OK</D:status>
</D:propstat>
<D:propstat>
<D:prop>
<g0:displayname/>
</D:prop>
<D:status>HTTP/1.1 404 Not Found</D:status>
</D:propstat>
</D:response>
</D:multistatus>"#;

    const APACHE_PROPFIND_ASSETS: &str = r#"<?xml version="1.0" encoding="utf-8"?>
<D:multistatus xmlns:D="DAV:" xmlns:ns0="DAV:">
<D:response xmlns:lp1="DAV:" xmlns:lp2="http://apache.org/dav/props/" xmlns:g0="DAV:">
<D:href>/dav/notes-assets/</D:href>
<D:propstat>
<D:prop>
<D:getcontenttype>httpd/unix-directory</D:getcontenttype>
<lp1:resourcetype><D:collection/></lp1:resourcetype>
<lp1:getlastmodified>Sun, 04 Oct 2026 16:36:06 GMT</lp1:getlastmodified>
<lp1:getetag>"3c-65d065cacdf0c"</lp1:getetag>
</D:prop>
<D:status>HTTP/1.1 200 OK</D:status>
</D:propstat>
<D:propstat>
<D:prop>
<g0:displayname/>
</D:prop>
<D:status>HTTP/1.1 404 Not Found</D:status>
</D:propstat>
</D:response>
<D:response xmlns:lp1="DAV:" xmlns:lp2="http://apache.org/dav/props/" xmlns:g0="DAV:">
<D:href>/dav/notes-assets/pic1.png</D:href>
<D:propstat>
<D:prop>
<D:getcontenttype>image/png</D:getcontenttype>
<lp1:resourcetype/>
<lp1:getlastmodified>Sun, 04 Oct 2026 16:36:06 GMT</lp1:getlastmodified>
<lp1:getetag>"7b-65d065cac3714"</lp1:getetag>
</D:prop>
<D:status>HTTP/1.1 200 OK</D:status>
</D:propstat>
<D:propstat>
<D:prop>
<g0:displayname/>
</D:prop>
<D:status>HTTP/1.1 404 Not Found</D:status>
</D:propstat>
</D:response>
</D:multistatus>"#;

    const WSGIDAV_PROPFIND_ROOT: &str = r#"<?xml version="1.0" encoding="utf-8" ?>
<ns0:multistatus xmlns:ns0="DAV:"><ns0:response><ns0:href>/notes/</ns0:href><ns0:propstat><ns0:prop><ns0:displayname>notes</ns0:displayname><ns0:resourcetype><ns0:collection /></ns0:resourcetype><ns0:getlastmodified>Sun, 04 Oct 2026 16:36:06 GMT</ns0:getlastmodified></ns0:prop><ns0:status>HTTP/1.1 200 OK</ns0:status></ns0:propstat><ns0:propstat><ns0:prop><ns0:getcontenttype /><ns0:getetag /></ns0:prop><ns0:status>HTTP/1.1 404 Not Found</ns0:status></ns0:propstat></ns0:response><ns0:response><ns0:href>/notes/folders.json</ns0:href><ns0:propstat><ns0:prop><ns0:displayname>folders.json</ns0:displayname><ns0:getcontenttype>application/json</ns0:getcontenttype><ns0:resourcetype /><ns0:getlastmodified>Sun, 04 Oct 2026 16:36:06 GMT</ns0:getlastmodified><ns0:getetag>1095-1791131766-60</ns0:getetag></ns0:prop><ns0:status>HTTP/1.1 200 OK</ns0:status></ns0:propstat></ns0:response><ns0:response><ns0:href>/notes/ideas/</ns0:href><ns0:propstat><ns0:prop><ns0:displayname>ideas</ns0:displayname><ns0:resourcetype><ns0:collection /></ns0:resourcetype><ns0:getlastmodified>Sun, 04 Oct 2026 16:36:06 GMT</ns0:getlastmodified></ns0:prop><ns0:status>HTTP/1.1 200 OK</ns0:status></ns0:propstat><ns0:propstat><ns0:prop><ns0:getcontenttype /><ns0:getetag /></ns0:prop><ns0:status>HTTP/1.1 404 Not Found</ns0:status></ns0:propstat></ns0:response></ns0:multistatus>"#;

    const WSGIDAV_PROPFIND_IDEAS: &str = r#"<?xml version="1.0" encoding="utf-8" ?>
<ns0:multistatus xmlns:ns0="DAV:"><ns0:response><ns0:href>/notes/ideas/</ns0:href><ns0:propstat><ns0:prop><ns0:displayname>ideas</ns0:displayname><ns0:resourcetype><ns0:collection /></ns0:resourcetype><ns0:getlastmodified>Sun, 04 Oct 2026 16:36:06 GMT</ns0:getlastmodified></ns0:prop><ns0:status>HTTP/1.1 200 OK</ns0:status></ns0:propstat><ns0:propstat><ns0:prop><ns0:getcontenttype /><ns0:getetag /></ns0:prop><ns0:status>HTTP/1.1 404 Not Found</ns0:status></ns0:propstat></ns0:response><ns0:response><ns0:href>/notes/ideas/bbbbbbbb-1111-2222-3333-444444444444.json</ns0:href><ns0:propstat><ns0:prop><ns0:displayname>bbbbbbbb-1111-2222-3333-444444444444.json</ns0:displayname><ns0:getcontenttype>application/json</ns0:getcontenttype><ns0:resourcetype /><ns0:getlastmodified>Sun, 04 Oct 2026 16:36:06 GMT</ns0:getlastmodified><ns0:getetag>1096-1791131766-235</ns0:getetag></ns0:prop><ns0:status>HTTP/1.1 200 OK</ns0:status></ns0:propstat></ns0:response></ns0:multistatus>"#;

    const WSGIDAV_PROPFIND_ASSETS: &str = r#"<?xml version="1.0" encoding="utf-8" ?>
<ns0:multistatus xmlns:ns0="DAV:"><ns0:response><ns0:href>/notes-assets/</ns0:href><ns0:propstat><ns0:prop><ns0:displayname>notes-assets</ns0:displayname><ns0:resourcetype><ns0:collection /></ns0:resourcetype><ns0:getlastmodified>Sun, 04 Oct 2026 16:36:06 GMT</ns0:getlastmodified></ns0:prop><ns0:status>HTTP/1.1 200 OK</ns0:status></ns0:propstat><ns0:propstat><ns0:prop><ns0:getcontenttype /><ns0:getetag /></ns0:prop><ns0:status>HTTP/1.1 404 Not Found</ns0:status></ns0:propstat></ns0:response><ns0:response><ns0:href>/notes-assets/pic1.png</ns0:href><ns0:propstat><ns0:prop><ns0:displayname>pic1.png</ns0:displayname><ns0:getcontenttype>image/png</ns0:getcontenttype><ns0:resourcetype /><ns0:getlastmodified>Sun, 04 Oct 2026 16:36:06 GMT</ns0:getlastmodified><ns0:getetag>1098-1791131766-123</ns0:getetag></ns0:prop><ns0:status>HTTP/1.1 200 OK</ns0:status></ns0:propstat></ns0:response></ns0:multistatus>"#;

    #[test]
    fn test_extract_subdirs_apache_and_wsgidav() {
        let c = make_client();
        assert_eq!(
            c.extract_subdirs_from_propfind(APACHE_PROPFIND_ROOT),
            vec!["ideas".to_string()]
        );
        assert_eq!(
            c.extract_subdirs_from_propfind(WSGIDAV_PROPFIND_ROOT),
            vec!["ideas".to_string()]
        );
    }

    #[test]
    fn test_parse_note_etags_apache_and_wsgidav() {
        let apache = parse_note_etags(APACHE_PROPFIND_IDEAS);
        assert_eq!(
            apache
                .get("aaaaaaaa-1111-2222-3333-444444444444")
                .map(|s| s.as_str()),
            Some("W/\"ea-65d0657523f23\"")
        );
        let wsgidav = parse_note_etags(WSGIDAV_PROPFIND_IDEAS);
        assert_eq!(
            wsgidav
                .get("bbbbbbbb-1111-2222-3333-444444444444")
                .map(|s| s.as_str()),
            Some("1096-1791131766-235")
        );
    }

    #[test]
    fn test_parse_server_assets_apache_and_wsgidav() {
        for body in [APACHE_PROPFIND_ASSETS, WSGIDAV_PROPFIND_ASSETS] {
            let assets = parse_server_assets(body);
            assert_eq!(assets.len(), 1, "{assets:?}");
            assert_eq!(assets[0].0, "pic1.png");
            assert!(assets[0].1.is_some(), "mtime must parse: {assets:?}");
        }
    }

    // Android parst auch den Default-Namespace ohne Präfix (`PropfindParserTest`).
    #[test]
    fn test_propfind_default_namespace() {
        let c = make_client();
        let body = r#"<multistatus xmlns="DAV:">
<response><href>/dav/notes/</href><propstat><prop><resourcetype><collection/></resourcetype></prop></propstat></response>
<response><href>/dav/notes/Work/</href><propstat><prop><resourcetype><collection/></resourcetype></prop></propstat></response>
<response><href>/dav/notes/11111111-2222-3333-4444-555555555555.json</href><propstat><prop><resourcetype/><getetag>"e1"</getetag></prop></propstat></response>
</multistatus>"#;
        assert_eq!(
            c.extract_subdirs_from_propfind(body),
            vec!["Work".to_string()]
        );
        assert_eq!(
            parse_note_etags(body)
                .get("11111111-2222-3333-4444-555555555555")
                .map(|s| s.as_str()),
            Some("\"e1\"")
        );
    }

    // ── merge_deletion Tests ─────────────────────────────────────────────────────

    fn make_ledger(records: &[(&str, i64)]) -> crate::models::DeletionLedger {
        crate::models::DeletionLedger {
            version: 1,
            deleted_notes: records
                .iter()
                .map(|(id, deleted_at)| crate::models::DeletionRecord {
                    id: id.to_string(),
                    deleted_at: *deleted_at,
                    device_id: "tauri-test".to_string(),
                })
                .collect(),
        }
    }

    #[test]
    fn test_merge_deletion_adds_new_entry() {
        let ledger = DeletionLedger::default();
        let result = merge_deletion(ledger, "id-a", "tauri-x", 1000, 30_000);
        assert_eq!(result.deleted_notes.len(), 1);
        assert_eq!(result.deleted_notes[0].id, "id-a");
        assert_eq!(result.deleted_notes[0].deleted_at, 1000);
        assert_eq!(result.version, 1);
    }

    #[test]
    fn test_merge_deletion_dedup_keeps_newest() {
        // Existing entry at t=500, new entry at t=1000 → replace with newer
        let ledger = make_ledger(&[("id-a", 500)]);
        let result = merge_deletion(ledger, "id-a", "tauri-x", 1000, 100_000);
        assert_eq!(result.deleted_notes.len(), 1);
        assert_eq!(result.deleted_notes[0].deleted_at, 1000);
    }

    #[test]
    fn test_merge_deletion_dedup_keeps_existing_if_newer() {
        // Existing entry at t=2000, new entry at t=1000 → keep existing (newer)
        let ledger = make_ledger(&[("id-a", 2000)]);
        let result = merge_deletion(ledger, "id-a", "tauri-x", 1000, 100_000);
        assert_eq!(result.deleted_notes.len(), 1);
        assert_eq!(result.deleted_notes[0].deleted_at, 2000);
    }

    #[test]
    fn test_merge_deletion_prunes_expired() {
        // now=100_000, retention=30_000 → entries with deleted_at < 70_000 must be dropped
        let ledger = make_ledger(&[("old", 60_000), ("recent", 80_000)]);
        let result = merge_deletion(ledger, "new", "tauri-x", 100_000, 30_000);
        let ids: Vec<&str> = result.deleted_notes.iter().map(|r| r.id.as_str()).collect();
        assert!(!ids.contains(&"old"), "expired entry must be pruned");
        assert!(ids.contains(&"recent"));
        assert!(ids.contains(&"new"));
    }

    #[test]
    fn test_append_deletions_batch_merges_all_ids() {
        // Simuliert den Kern von append_deletions: mehrere IDs in einem Schritt mergen
        let ledger = DeletionLedger::default();
        let ids = ["id-a", "id-b", "id-c"];
        let now = 5000i64;
        let retention = 100_000i64;

        let mut result = ledger;
        for id in &ids {
            result = merge_deletion(result, id, "tauri-x", now, retention);
        }

        assert_eq!(result.deleted_notes.len(), 3);
        assert!(result.deleted_notes.iter().any(|r| r.id == "id-a"));
        assert!(result.deleted_notes.iter().any(|r| r.id == "id-b"));
        assert!(result.deleted_notes.iter().any(|r| r.id == "id-c"));
        assert!(result.deleted_notes.iter().all(|r| r.deleted_at == now));
    }

    #[test]
    fn test_remove_deletions_removes_matching_ids() {
        let ledger = make_ledger(&[("id-a", 1000), ("id-b", 2000), ("id-c", 3000)]);
        let to_remove = vec!["id-a".to_string(), "id-c".to_string()];
        let set: std::collections::HashSet<String> = to_remove.into_iter().collect();
        let mut result = ledger;
        result.deleted_notes.retain(|r| !set.contains(&r.id));
        assert_eq!(result.deleted_notes.len(), 1);
        assert_eq!(result.deleted_notes[0].id, "id-b");
    }

    #[test]
    fn test_remove_deletions_noop_on_empty_list() {
        let ledger = make_ledger(&[("id-a", 1000)]);
        let set: std::collections::HashSet<String> = std::collections::HashSet::new();
        let mut result = ledger;
        result.deleted_notes.retain(|r| !set.contains(&r.id));
        assert_eq!(
            result.deleted_notes.len(),
            1,
            "empty removal set must leave ledger unchanged"
        );
    }

    #[test]
    fn test_remove_deletions_unknown_id_is_noop() {
        let ledger = make_ledger(&[("id-a", 1000), ("id-b", 2000)]);
        let set: std::collections::HashSet<String> = vec!["id-z".to_string()].into_iter().collect();
        let mut result = ledger;
        result.deleted_notes.retain(|r| !set.contains(&r.id));
        assert_eq!(
            result.deleted_notes.len(),
            2,
            "removing unknown id must not change ledger"
        );
    }

    #[test]
    fn test_append_deletions_deduplicates_existing() {
        // Vorhandene Einträge werden korrekt dedupliziert (neuestes deleted_at gewinnt)
        let ledger = make_ledger(&[("id-a", 1000), ("id-b", 2000)]);
        let ids = ["id-a", "id-c"]; // id-a aktualisieren, id-c neu hinzufügen
        let now = 3000i64;
        let retention = 100_000i64;

        let mut result = ledger;
        for id in &ids {
            result = merge_deletion(result, id, "tauri-x", now, retention);
        }

        // id-a: aktualisiert auf 3000 (neuer als 1000)
        // id-b: unverändert 2000
        // id-c: neu mit 3000
        assert_eq!(result.deleted_notes.len(), 3);
        let a = result
            .deleted_notes
            .iter()
            .find(|r| r.id == "id-a")
            .unwrap();
        assert_eq!(
            a.deleted_at, 3000,
            "id-a muss auf neueren Wert aktualisiert werden"
        );
        let b = result
            .deleted_notes
            .iter()
            .find(|r| r.id == "id-b")
            .unwrap();
        assert_eq!(b.deleted_at, 2000, "id-b muss unverändert bleiben");
        let c = result
            .deleted_notes
            .iter()
            .find(|r| r.id == "id-c")
            .unwrap();
        assert_eq!(c.deleted_at, 3000, "id-c muss neu hinzugefügt werden");
    }

    #[test]
    fn test_merge_deletion_prune_only_on_same_id_newer_existing() {
        // id-a already has a newer entry; only pruning should happen, no duplicate added
        let ledger = make_ledger(&[("id-a", 5000), ("old", 0)]);
        let result = merge_deletion(ledger, "id-a", "tauri-x", 1000, 100_000);
        // id-a kept with deleted_at=5000 (newer), "old" may be pruned if expired (0 < 100_000-100_000=0? no, 100_000-0=100_000 > 100_000 false, so "old" survives here)
        let a = result
            .deleted_notes
            .iter()
            .find(|r| r.id == "id-a")
            .unwrap();
        assert_eq!(a.deleted_at, 5000, "newer existing entry must be preserved");
        assert_eq!(
            result
                .deleted_notes
                .iter()
                .filter(|r| r.id == "id-a")
                .count(),
            1,
            "no duplicate"
        );
    }

    // ── E2EE-Gate (Slice 1): Testvektoren aus project-docs/.../e2ee/slice-1.md ────

    /// Body wie aus dem Stream: in 4-KiB-Stücken über `push_capped`, dann verlustbehaftet dekodiert.
    fn capped_body(body: &str) -> String {
        let mut buf = Vec::new();
        for chunk in body.as_bytes().chunks(4096) {
            if push_capped(&mut buf, chunk) {
                break;
            }
        }
        String::from_utf8_lossy(&buf).into_owned()
    }

    #[test]
    fn test_classify_e2ee_probe_contract_vectors() {
        use E2eeProbe::*;
        let k = E2EE_MARKER;
        let at_limit = format!("{}{}", " ".repeat(65_517), k);
        let over_limit = format!("{}{}", " ".repeat(65_518), k);
        let bodies: [(u16, &str, E2eeProbe); 9] = [
            (200, r#"{"format":"simple-notes-e2ee","version":1}"#, Active), // 1
            (200, r#"{"format":"simple-notes-e2ee","#, Active),             // 2
            (207, r#"{"format":"simple-notes-e2ee"}"#, Active),             // 3
            (200, &at_limit, Active),                                       // 4
            (200, &over_limit, Inactive),                                   // 5
            (200, "", Inactive),                                            // 6
            (200, "<html><body>Login</body></html>", Inactive),             // 7
            (
                200,
                "<html>Not found: /simple-notes-e2ee/e2ee.json</html>",
                Inactive,
            ), // 8
            (200, r#"{"format":"simple-notes"}"#, Inactive),                // 9
        ];
        for (i, (status, body, expected)) in bodies.into_iter().enumerate() {
            let got = classify_e2ee_probe(status, Some(&capped_body(body)));
            assert_eq!(got, expected, "vector {}", i + 1);
        }
        // 10–14: Body egal, auch mit Kennung
        let by_status: [(&[u16], E2eeProbe); 5] = [
            (&[404, 410], Inactive),
            (&[400, 403, 405, 409, 418], Inactive),
            (&[401, 407, 408, 425, 429], Error),
            (&[500, 502, 503], Error),
            (&[301, 302, 307], Error),
        ];
        for (statuses, expected) in by_status {
            for &status in statuses {
                assert_eq!(classify_e2ee_probe(status, None), expected, "{}", status);
                assert_eq!(classify_e2ee_probe(status, Some(k)), expected, "{}", status);
            }
        }
    }

    #[test]
    fn test_e2ee_marker_url_uses_sanitized_folder() {
        assert_eq!(
            make_client().e2ee_marker_url(),
            "http://server/notes-e2ee/e2ee.json"
        );
        let c = WebDavClient::new("http://server/dav/", "u", "p", "my notes!").unwrap();
        assert_eq!(
            c.e2ee_marker_url(),
            "http://server/dav/mynotes-e2ee/e2ee.json"
        );
    }

    // ── HTTP-Schicht gegen einen Mock-Server ────────────────────────────────────

    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    const MARKER_PATH: &str = "/notes-e2ee/e2ee.json";

    async fn mock_marker(server: &MockServer, response: ResponseTemplate) {
        Mock::given(method("GET"))
            .and(path(MARKER_PATH))
            .respond_with(response)
            .expect(1)
            .mount(server)
            .await;
    }

    async fn probe(response: ResponseTemplate) -> Result<bool> {
        let server = MockServer::start().await;
        mock_marker(&server, response).await;
        let client = WebDavClient::new(&server.uri(), "u", "p", "notes").unwrap();
        client.fetch_e2ee_marker().await.map(|m| m.is_some())
        // `expect(1)` wird beim Drop des Servers geprüft: genau ein Request, kein Retry.
    }

    #[tokio::test]
    async fn test_e2ee_marker_inactive_responses() {
        assert!(!probe(ResponseTemplate::new(404)).await.unwrap());
        assert!(!probe(ResponseTemplate::new(403)).await.unwrap());
        assert!(
            !probe(ResponseTemplate::new(200).set_body_string("<html>Login</html>"))
                .await
                .unwrap()
        );
        let over_limit = format!("{}{}", " ".repeat(65_518), E2EE_MARKER);
        assert!(
            !probe(ResponseTemplate::new(200).set_body_string(over_limit))
                .await
                .unwrap()
        );
    }

    #[tokio::test]
    async fn test_e2ee_marker_present() {
        let body = r#"{"format":"simple-notes-e2ee","version":1}"#;
        assert!(probe(ResponseTemplate::new(200).set_body_string(body))
            .await
            .unwrap());
        let at_limit = format!("{}{}", " ".repeat(65_517), E2EE_MARKER);
        assert!(probe(ResponseTemplate::new(200).set_body_string(at_limit))
            .await
            .unwrap());
    }

    #[tokio::test]
    async fn test_e2ee_marker_errors() {
        assert!(matches!(
            probe(ResponseTemplate::new(401)).await,
            Err(AppError::InvalidCredentials)
        ));
        assert!(matches!(
            probe(ResponseTemplate::new(429)).await,
            Err(AppError::WebDav(_))
        ));
        assert!(matches!(
            probe(ResponseTemplate::new(500)).await,
            Err(AppError::WebDav(_))
        ));
        // 15: keine Antwort (Port 1 nimmt nichts an)
        let unreachable = WebDavClient::new("http://127.0.0.1:1", "u", "p", "notes").unwrap();
        assert!(matches!(
            unreachable.fetch_e2ee_marker().await,
            Err(AppError::NetworkError(_))
        ));
    }

    // ── Umleitung auf einen anderen Host oder Port ──────────────────────────────

    /// Antworten auf den Verbindungstest und die Marker-Prüfung, wenn `{server}/dav/…` mit `code` nach `to`
    /// führt und dort alles `answer` bekommt. `to` steht vor dem Pfad unter `/dav`.
    async fn redirected(code: u16, to: &str, answer: u16) -> [String; 2] {
        let (old, new) = (MockServer::start().await, MockServer::start().await);
        Mock::given(wiremock::matchers::any())
            .respond_with(ResponseTemplate::new(answer).set_body_string(LOGIN))
            .mount(&new)
            .await;
        let target = format!("{}{to}", new.uri());
        Mock::given(wiremock::matchers::any())
            .respond_with(move |req: &wiremock::Request| {
                let rest = req.url.path().strip_prefix("/dav").unwrap();
                let to = match target.contains('?') {
                    true => target.clone(),
                    false => format!("{target}{rest}"),
                };
                ResponseTemplate::new(code).insert_header("Location", to)
            })
            .mount(&old)
            .await;

        let client = WebDavClient::new(&format!("{}/dav/", old.uri()), "u", "p", "notes").unwrap();
        let test = match client.folder_exists().await {
            Ok(found) => format!("{found}"),
            Err(e) => e.to_string(),
        };
        let marker = match client.fetch_e2ee_marker().await {
            Ok(marker) => format!("{marker:?}"),
            Err(e) => e.to_string(),
        };
        let arrived = new.received_requests().await.unwrap();
        assert_eq!(arrived.len(), 2);
        for request in arrived {
            let secret = request.headers.get("Authorization");
            assert!(secret.is_none(), "the password went to the new address");
        }
        [test, marker].map(|text| text.replace(&new.uri(), "NEW"))
    }

    /// reqwest lässt die Anmeldung dann weg. Dass sie dort fehlt, heißt nicht, dass sie falsch ist.
    #[tokio::test]
    async fn test_a_redirect_to_another_server_is_named() {
        for code in [301, 302, 307, 308] {
            let moved = "The server redirects to NEW/files.";
            assert_eq!(redirected(code, "/files", 401).await, [moved, moved]);
        }
        let page = "The server redirects to a different page, NEW/login.";
        assert_eq!(redirected(302, "/login?rd=x", 401).await, [page, page]);
    }

    #[tokio::test]
    async fn test_a_redirect_only_matters_if_the_new_address_does_not_answer() {
        // Ohne Anmeldung ging das schon immer, und Bilder oder Notizen holt mancher Server per Umleitung ab.
        assert_eq!(redirected(301, "", 207).await, ["true", "None"]);
        // „Kein Ordner" oder eine Anmeldeseite von dort sagt nichts über den Sync-Ordner.
        for answer in [200, 403, 404, 405] {
            let [test, _] = redirected(301, "", answer).await;
            assert_eq!(test, "The server redirects to NEW.", "{answer}");
        }
    }

    /// Auf demselben Host geht die Anmeldung mit, dort ist 401 wirklich ein falsches Passwort.
    #[tokio::test]
    async fn test_a_redirect_on_the_same_server_keeps_the_login() {
        let server = MockServer::start().await;
        Mock::given(wiremock::matchers::path_regex("^/notes"))
            .respond_with(ResponseTemplate::new(301).insert_header("Location", "/dav/"))
            .mount(&server)
            .await;
        Mock::given(path("/dav/"))
            .and(wiremock::matchers::basic_auth("u", "right"))
            .respond_with(ResponseTemplate::new(207))
            .mount(&server)
            .await;
        Mock::given(path("/dav/"))
            .respond_with(ResponseTemplate::new(401))
            .with_priority(9)
            .mount(&server)
            .await;
        let client = |password| WebDavClient::new(&server.uri(), "u", password, "notes").unwrap();
        assert!(client("right").folder_exists().await.unwrap());
        for result in [
            client("wrong").folder_exists().await.map(drop),
            client("wrong").fetch_e2ee_marker().await.map(drop),
        ] {
            assert!(matches!(result, Err(AppError::InvalidCredentials)));
        }
    }

    // ── Strenger Zugriff (StrictClient) ─────────────────────────────────────────

    const LOGIN: &str = "<html><body>Login</body></html>";

    /// Server, der auf alles gleich antwortet, und ein strenger Client dafür. Nach einer
    /// Umleitung steht hinter `/gone` nichts und hinter `/login` eine Seite mit 200.
    async fn strict_against(response: ResponseTemplate) -> (MockServer, StrictClient) {
        let server = MockServer::start().await;
        for (target, code) in [("/gone", 404), ("/login", 200)] {
            Mock::given(path(target))
                .respond_with(ResponseTemplate::new(code).set_body_string(LOGIN))
                .mount(&server)
                .await;
        }
        Mock::given(wiremock::matchers::any())
            .respond_with(response)
            .mount(&server)
            .await;
        let client = WebDavClient::new(&server.uri(), "u", "p", "notes").unwrap();
        (server, client.strict().unwrap())
    }

    /// Kein Beweis für irgendetwas: jedes Mal Halt, nie „leer" oder „frei".
    #[tokio::test]
    async fn test_strict_stops_at_every_unclear_answer() {
        let mut answers: Vec<(String, ResponseTemplate)> = Vec::new();
        for code in [
            400, 401, 403, 405, 409, 410, 423, 429, 500, 502, 503, 504, 507,
        ] {
            answers.push((code.to_string(), ResponseTemplate::new(code)));
        }
        for code in [301, 302, 303, 307, 308] {
            for target in ["/gone", "/login"] {
                let response = ResponseTemplate::new(code).insert_header("Location", target);
                answers.push((format!("{code} to {target}"), response));
            }
        }
        for (code, body) in [(200, LOGIN), (202, ""), (204, ""), (207, LOGIN), (207, "")] {
            let response = ResponseTemplate::new(code).set_body_string(body);
            answers.push((format!("{code} {body:?}"), response));
        }
        for (name, response) in answers {
            let (_server, client) = strict_against(response).await;
            match client.marker().await {
                Err(_) => {}
                // Der Aufrufer vergleicht den Text. „Kein Marker" ist es jedenfalls nicht.
                Ok(text) => assert_eq!((name.as_str(), text.as_deref()), HTML_MARKER),
            }
            assert!(client.create_marker("{}").await.is_err(), "PUT: {name}");
            assert!(client.rewrite_marker("{}").await.is_err(), "PUT: {name}");
            for dir in [Dir::Notes, Dir::Assets] {
                assert!(client.create_dir(dir).await.is_err(), "MKCOL: {name}");
                assert!(client.list(dir).await.is_err(), "PROPFIND: {name}");
            }
            assert!(client.list_notes().await.is_err(), "notes: {name}");
            let file = NoteFile {
                id: "id".to_string(),
                folder: None,
                etag: None,
            };
            assert!(client.note(&file).await.is_err(), "note: {name}");
            assert!(client.folders().await.is_err(), "folders.json: {name}");
            assert!(client.deletions().await.is_err(), "deletions.json: {name}");
        }
    }

    const HTML_MARKER: (&str, Option<&str>) =
        ("200 \"<html><body>Login</body></html>\"", Some(LOGIN));

    #[tokio::test]
    async fn test_strict_only_404_means_missing() {
        let (_server, client) = strict_against(ResponseTemplate::new(404)).await;
        assert_eq!(client.marker().await.unwrap(), None);
        assert_eq!(client.list(Dir::Notes).await.unwrap(), None);
        assert_eq!(client.list(Dir::Assets).await.unwrap(), None);
        assert_eq!(client.list_notes().await.unwrap(), None);
        assert_eq!(client.folders().await.unwrap(), None);
        assert!(client.deletions().await.unwrap().is_none());
        // Schreiben ins Leere ist auch bei 404 kein Erfolg.
        assert!(client.create_dir(Dir::Notes).await.is_err());
        assert!(client.create_marker("{}").await.is_err());
    }

    #[tokio::test]
    async fn test_strict_removes_only_encrypted_folders() {
        let codes = [
            202, 207, 301, 400, 401, 403, 405, 409, 412, 423, 429, 500, 503,
        ];
        for (code, removed) in [(200, true), (204, true), (404, true)]
            .into_iter()
            .chain(codes.map(|c| (c, false)))
        {
            let (server, plain) = strict_against(ResponseTemplate::new(code)).await;
            let encrypted = plain.0.with_key(Vec::new()).strict().unwrap();
            for dir in [Dir::Notes, Dir::Assets] {
                assert_eq!(encrypted.remove_dir(dir).await.is_ok(), removed, "{code}");
                assert!(plain.remove_dir(dir).await.is_err(), "{code}");
            }
            let sent = server.received_requests().await.unwrap();
            let sent: Vec<&str> = sent.iter().map(|r| r.url.path()).collect();
            assert_eq!(sent, ["/notes-e2ee/", "/notes-e2ee-assets/"]);
        }
    }

    /// Genannt wird die Adresse für die Einstellungen, nicht die der einzelnen Datei.
    #[tokio::test]
    async fn test_strict_redirect_names_the_server() {
        let id = "bdcd3b2f-1aaa-4276-a4e6-23f23806b1e4";
        let to = format!("https://new.example/notes/{id}.json");
        let moved = ResponseTemplate::new(302).insert_header("Location", to.as_str());
        let (_server, client) = strict_against(moved).await;
        let plain = client.0.strict_plain().unwrap();
        let file = File::Note(None, id.to_string());
        let error = plain.write(&file, Vec::new()).await.unwrap_err();
        assert_eq!(
            error.to_string(),
            "The server redirects to https://new.example."
        );
    }

    #[tokio::test]
    async fn test_strict_errors_name_the_cause() {
        let moved = ResponseTemplate::new(301).insert_header("Location", "https://new.example/");
        let (_server, client) = strict_against(moved).await;
        assert!(matches!(
            client.marker().await,
            Err(AppError::RedirectedToPage(to)) if to == "https://new.example"
        ));

        // Auf demselben Server ist die Adresse in den Einstellungen nicht das Problem.
        let moved = ResponseTemplate::new(301).insert_header("Location", "/login");
        let (_server, client) = strict_against(moved).await;
        let error = client.marker().await.unwrap_err().to_string();
        assert!(error.contains("301") && error.contains("/login"));

        let (_server, client) = strict_against(ResponseTemplate::new(401)).await;
        assert!(matches!(
            client.create_dir(Dir::Notes).await,
            Err(AppError::InvalidCredentials)
        ));

        // Keine Antwort ist etwas anderes als ein Nein: Der Ordner kann entstanden sein.
        let unreachable = WebDavClient::new("http://127.0.0.1:1", "u", "p", "notes").unwrap();
        assert!(matches!(
            unreachable.strict().unwrap().create_dir(Dir::Notes).await,
            Err(AppError::NetworkError(_))
        ));
    }

    #[tokio::test]
    async fn test_strict_marker_is_read_completely() {
        // Eine halbe Datei nach einem abgebrochenen PUT ist da, nur eben halb.
        for body in ["", r#"{"format":"simple-no"#] {
            let (_server, client) =
                strict_against(ResponseTemplate::new(200).set_body_string(body)).await;
            assert_eq!(client.marker().await.unwrap().as_deref(), Some(body));
        }
        let huge = " ".repeat(E2EE_MAX_BODY_BYTES);
        let (_server, client) =
            strict_against(ResponseTemplate::new(200).set_body_string(huge)).await;
        assert!(client.marker().await.is_err());
        let (_server, client) =
            strict_against(ResponseTemplate::new(200).set_body_bytes(vec![0xff, 0xfe])).await;
        assert!(client.marker().await.is_err());
    }

    fn entry(name: &str, is_dir: bool, etag: Option<&str>) -> Entry {
        Entry {
            name: name.to_string(),
            is_dir,
            etag: etag.map(str::to_string),
            modified: None,
            size: None,
        }
    }

    #[test]
    fn test_parse_listing_real_servers() {
        let note = "aaaaaaaa-1111-2222-3333-444444444444.json";
        let cases = [
            (
                "https://app.koofr.net/dav/Koofr/notes/",
                KOOFR_PROPFIND_ROOT,
                vec![
                    entry("folders.json", false, Some("\"18db5e92cbb866803c\"")),
                    entry("ideas", true, None),
                ],
            ),
            (
                "http://server/dav/notes/",
                APACHE_PROPFIND_ROOT,
                vec![
                    entry("folders.json", false, Some("\"55-65d065fe81930\"")),
                    entry("ideas", true, Some("\"3c-65d065cac94d4\"")),
                ],
            ),
            (
                "http://server/dav/notes/ideas/",
                APACHE_PROPFIND_IDEAS,
                vec![entry(note, false, Some("W/\"ea-65d0657523f23\""))],
            ),
            (
                "http://server/notes/",
                WSGIDAV_PROPFIND_ROOT,
                vec![
                    entry("folders.json", false, Some("1095-1791131766-60")),
                    entry("ideas", true, None),
                ],
            ),
            (
                "http://server/notes-assets/",
                WSGIDAV_PROPFIND_ASSETS,
                vec![entry("pic1.png", false, Some("1098-1791131766-123"))],
            ),
        ];
        for (dir, body, expected) in cases {
            let mut found = parse_listing(dir, body).unwrap();
            for entry in &mut found {
                assert!(entry.modified.is_some(), "{dir}");
                (entry.modified, entry.size) = (None, None);
            }
            assert_eq!(found, expected, "{dir}");
        }
    }

    /// Apache mit eigenem Präfix, Nextcloud ohne, IIS mit Typangabe.
    #[test]
    fn test_parse_listing_reads_time_and_size() {
        for (open, close) in [("lp1:", "lp1:"), ("d:", "d:"), ("D:", "D:")] {
            for types in ["", " xmlns:b=\"urn:uuid:c2f41010/\" b:dt=\"int\""] {
                let props = format!(
                    "<d:resourcetype/><{open}getcontentlength{types}>1234</{close}getcontentlength>\
                     <{open}getlastmodified>Sun, 04 Oct 2026 15:54:21 GMT</{close}getlastmodified>"
                );
                let body = format!(
                    "<d:multistatus xmlns:d=\"DAV:\"><d:response><d:href>/notes/</d:href>\
                     <d:propstat><d:prop><d:resourcetype><d:collection/></d:resourcetype></d:prop>\
                     <d:status>HTTP/1.1 200 OK</d:status></d:propstat></d:response>\
                     <d:response><d:href>/notes/a.png</d:href><d:propstat><d:prop>{props}</d:prop>\
                     <d:status>HTTP/1.1 200 OK</d:status></d:propstat></d:response></d:multistatus>"
                );
                let found = parse_listing("http://server/notes/", &body).unwrap();
                assert_eq!(found[0].size, Some(1234), "{open}{types}");
                assert_eq!(found[0].modified, Some(1_791_129_261_000), "{open}");
            }
        }
    }

    /// Nur das Ausschalten darf im Klartext-Ordner etwas ändern.
    #[tokio::test]
    async fn test_strict_changes_plaintext_only_with_permission() {
        let (server, plain) = strict_against(ResponseTemplate::new(204)).await;
        let note = File::Note(Some("A & B".to_string()), "id".to_string());
        assert!(plain.write(&note, b"{}".to_vec()).await.is_err());
        assert!(plain.remove(&note).await.is_err());
        assert!(plain.create_folder("A & B").await.is_err());
        assert!(server.received_requests().await.unwrap().is_empty());

        let writer = plain.0.strict_plain().unwrap();
        writer.write(&note, b"{}".to_vec()).await.unwrap();
        writer.remove(&note).await.unwrap();
        // Alle Notizen auf einmal löscht auch er nicht.
        assert!(writer.remove_dir(Dir::Notes).await.is_err());
        assert!(writer.remove_dir(Dir::Assets).await.is_err());
        let sent = server.received_requests().await.unwrap();
        let sent: Vec<&str> = sent.iter().map(|r| r.url.path()).collect();
        assert_eq!(sent, ["/notes/A%20%26%20B/id.json"; 2]);
    }

    /// Antwort auf `/dav/notes/`, `extra` sind weitere `<d:response>`.
    fn multistatus(extra: &str) -> String {
        format!(
            r#"<d:multistatus xmlns:d="DAV:"><d:response><d:href>/dav/notes/</d:href><d:propstat><d:prop><d:resourcetype><d:collection/></d:resourcetype></d:prop><d:status>HTTP/1.1 200 OK</d:status></d:propstat></d:response>{extra}</d:multistatus>"#
        )
    }

    fn file(href: &str, status: &str) -> String {
        format!(
            "<d:response><d:href>{href}</d:href><d:propstat><d:prop><d:resourcetype/>\
             <d:getetag>\"e\"</d:getetag></d:prop><d:status>HTTP/1.1 {status}</d:status>\
             </d:propstat></d:response>"
        )
    }

    #[test]
    fn test_parse_listing_accepts_every_spelling_of_a_path() {
        let parse = |extra: &str| parse_listing("http://server/dav/notes/", &multistatus(extra));
        assert_eq!(parse("").unwrap(), []);
        for (href, name) in [
            ("/dav/notes/a.json", "a.json"),
            ("https://proxy.example/dav//notes/a.json", "a.json"),
            ("/dav/notes/A%20&amp;%20B", "A & B"),
            ("/dav/notes/Grüße%20%231", "Grüße #1"),
        ] {
            let found = parse(&file(href, "200 OK")).unwrap();
            assert_eq!(found, [entry(name, false, Some("\"e\""))], "{href}");
        }
    }

    #[test]
    fn test_parse_listing_refuses_gaps() {
        let dir = "http://server/dav/notes/";
        let good = multistatus(&file("/dav/notes/a.json", "200 OK"));
        assert_eq!(parse_listing(dir, &good).unwrap().len(), 1);

        let own = multistatus("");
        let own_block = &own[own.find("<d:response>").unwrap()..own.find("</d:multi").unwrap()];
        let cases = [
            ("no answer", String::new()),
            ("html", LOGIN.to_string()),
            ("cut off", good.replace("</d:multistatus>", "")),
            ("cut off in an entry", good[..good.len() - 40].to_string()),
            (
                "damaged entry",
                good.replace("</d:response></d:multi", "</d:multi"),
            ),
            ("no entry at all", own.replace(own_block, "")),
            ("own folder missing", good.replace(own_block, "")),
            ("own folder twice", multistatus(own_block)),
            ("own folder is a file", own.replace("<d:collection/>", "")),
            (
                "a folder of unknown type",
                multistatus(&file("/dav/notes/Work/", "200 OK")),
            ),
            ("another folder", good.replace("/dav/", "/other/")),
            (
                "a stranger",
                multistatus(&file("/dav/other/a.json", "200 OK")),
            ),
            (
                "too deep",
                multistatus(&file("/dav/notes/b/a.json", "200 OK")),
            ),
            (
                "no href",
                good.replace("<d:href>/dav/notes/a.json</d:href>", ""),
            ),
            (
                "no status",
                good.replace("<d:status>HTTP/1.1 200 OK</d:status>", ""),
            ),
            (
                "unreadable entry",
                multistatus(&file("/dav/notes/a.json", "403 Forbidden")),
            ),
            (
                "broken entry",
                multistatus(&file("/dav/notes/a.json", "500 Error")),
            ),
            (
                "cut off by #",
                multistatus(&file("/dav/notes/a#b.json", "200 OK")),
            ),
        ];
        for (name, body) in cases {
            assert!(parse_listing(dir, &body).is_err(), "{name}");
        }
    }

    #[tokio::test]
    async fn test_strict_note_list_has_no_gaps() {
        const ID: &str = "aaaaaaaa-1111-2222-3333-444444444444";
        let folder = |name: &str| {
            file(&format!("/dav/notes/{name}/"), "200 OK").replace(
                "<d:resourcetype/>",
                "<d:resourcetype><d:collection/></d:resourcetype>",
            )
        };
        // Antworten auf `/dav/notes/` mit diesen Einträgen und auf `/dav/notes/Work/` mit `work`.
        let list = |root: String, work: ResponseTemplate| async move {
            let server = MockServer::start().await;
            let root = ResponseTemplate::new(207).set_body_string(multistatus(&root));
            for (at, response) in [("/dav/notes/", root), ("/dav/notes/Work/", work)] {
                let mock = Mock::given(path(at)).respond_with(response);
                mock.mount(&server).await;
            }
            let url = format!("{}/dav", server.uri());
            let client = WebDavClient::new(&url, "u", "p", "notes").unwrap();
            client.strict().unwrap().list_notes().await
        };
        let in_work = || {
            let body = multistatus(&file(&format!("/dav/notes/Work/{ID}.json"), "200 OK"));
            let body = body.replace(
                "<d:href>/dav/notes/</d:href>",
                "<d:href>/dav/notes/Work/</d:href>",
            );
            ResponseTemplate::new(207).set_body_string(body)
        };
        let root = file("/dav/notes/folders.json", "200 OK")
            + &file(&format!("/dav/notes/{ID}.json"), "200 OK")
            + &file(&format!("/dav/notes/{ID}.json.bak"), "200 OK");

        // Versteckte Ordner legt der Server an (`.DAV`), kein Client sieht darin Notizen.
        let files = list(root.clone() + &folder("Work") + &folder(".DAV"), in_work()).await;
        let note = |folder: Option<&str>| NoteFile {
            id: ID.to_string(),
            folder: folder.map(str::to_string),
            etag: Some("\"e\"".to_string()),
        };
        assert_eq!(files.unwrap().unwrap(), [note(None), note(Some("Work"))]);

        // Ein Unterordner fehlt, scheitert oder hat einen Namen, den der Sync nicht adressiert.
        for code in [301, 403, 404, 423, 500] {
            let files = list(root.clone() + &folder("Work"), ResponseTemplate::new(code)).await;
            assert!(files.is_err(), "{code}");
        }
        assert!(list(root + &folder("a%3Ab"), in_work()).await.is_err());
    }

    #[tokio::test]
    async fn test_strict_folders_json_is_complete_or_an_error() {
        let read = |body: &'static str| async move {
            let response = ResponseTemplate::new(200).set_body_string(body);
            strict_against(response).await.1.folders().await
        };
        assert_eq!(read("[]").await.unwrap(), Some(Vec::new()));
        let both = read(r#"[{"name":"Work","updatedAt":5},"Old"]"#).await;
        assert_eq!(both.unwrap().unwrap().len(), 2);
        for body in [
            "",
            "{}",
            r#"{"error":"busy"}"#,
            r#"[{"name":"Work","#,
            r#"[{"name":"Work"},{"color":"red"}]"#,
            r#"[{"name":"Work"},7]"#,
        ] {
            assert!(read(body).await.is_err(), "{body}");
        }
    }

    // ── Zeitgrenze für Bilder ───────────────────────────────────────────────────

    #[test]
    fn test_image_time_limit_grows_with_the_size() {
        let client = make_client();
        assert_eq!(client.time_for(0), REQUEST_TIMEOUT);
        // 10 MB über 2 Mbit/s brauchen 40 s, über 0,5 Mbit/s 160 s.
        assert!(client.time_for(10_000_000).as_secs() > 160);
        assert!(client.time_for(10_000_000).as_secs() < 600);
    }

    /// Client mit so kurzer Zeitgrenze, dass sich das Warten testen lässt.
    fn impatient(url: &str) -> WebDavClient {
        let timeout = std::time::Duration::from_secs(1);
        WebDavClient {
            client: http_client(timeout, Policy::default()).unwrap(),
            timeout,
            ..WebDavClient::new(url, "u", "p", "notes").unwrap()
        }
    }

    #[tokio::test]
    async fn test_a_large_image_may_upload_longer_than_other_requests() {
        let server = MockServer::start().await;
        let slow = ResponseTemplate::new(201).set_delay(std::time::Duration::from_millis(1500));
        Mock::given(method("PUT"))
            .respond_with(slow)
            .mount(&server)
            .await;
        let client = impatient(&server.uri());
        let large = vec![7; 2 * MIN_BYTES_PER_SEC as usize];
        client
            .put_asset("a.png", &large, "image/png", None)
            .await
            .unwrap();
        // Ein kleines Bild und eine Notiz warten nicht länger als bisher.
        let small = client.put_asset("a.png", b"small", "image/png", None).await;
        assert!(matches!(small, Err(AppError::NetworkError(_))));
        let note = Note::new("Note".to_string(), "dev".to_string());
        let body = client.note_body(&note).unwrap();
        assert!(client.save_note(&note, body, false, None).await.is_err());
        // Beim Kopieren in den verschlüsselten Ordner gilt dasselbe.
        let strict = client.with_key(vec![7; 32]).strict().unwrap();
        let file = File::Asset("a.png".to_string());
        strict.write(&file, large).await.unwrap();
        let small = strict.write(&file, b"small".to_vec()).await;
        assert!(matches!(small, Err(AppError::NetworkError(_))));
    }

    /// Schickt sofort `first` Bytes eines Bildes mit `total` Bytes, den Rest nach `pause`.
    async fn slow_image(first: usize, total: usize, pause: u64) -> String {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let _ = socket.read(&mut [0; 4096]).await;
            let head = format!("HTTP/1.1 200 OK\r\nContent-Length: {total}\r\n\r\n");
            let _ = socket.write_all(head.as_bytes()).await;
            let _ = socket.write_all(&vec![7; first]).await;
            tokio::time::sleep(std::time::Duration::from_millis(pause)).await;
            let _ = socket.write_all(&vec![7; total - first]).await;
        });
        url
    }

    #[tokio::test]
    async fn test_a_large_image_may_download_longer_but_never_hangs() {
        let second = MIN_BYTES_PER_SEC as usize;
        let url = slow_image(2 * second, 3 * second, 1500).await;
        let image = impatient(&url).get_asset("a.png").await.unwrap();
        assert_eq!(image, vec![7; 3 * second]);
        let url = slow_image(2 * second, 3 * second, 1500).await;
        let strict = impatient(&url).strict().unwrap();
        let image = strict.read(&File::Asset("a.png".to_string())).await;
        assert_eq!(image.unwrap(), Some(vec![7; 3 * second]));

        // Kommt nichts mehr, endet es nach der gewöhnlichen Frist, egal wie groß das Bild ist.
        let url = slow_image(10, 100 * second, 60_000).await;
        let started = std::time::Instant::now();
        let stalled = impatient(&url).get_asset("a.png").await;
        assert!(matches!(stalled, Err(AppError::NetworkError(_))));
        assert!(started.elapsed().as_secs() < 5);
    }
}
