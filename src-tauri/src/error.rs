use thiserror::Error;

/// Alle möglichen App-Fehler
#[derive(Debug, Error)]
pub enum AppError {
    /// WebDAV-Operation fehlgeschlagen
    #[error("WebDAV error: {0}")]
    WebDav(String),

    /// Verzeichnis fehlt auf dem Server (PROPFIND 404)
    #[error("WebDAV folder not found: {0}")]
    FolderNotFound(String),

    /// Keine Verbindung zum Server
    #[error("Not connected to server")]
    NotConnected,

    /// Notiz nicht gefunden
    #[error("Note not found: {0}")]
    NoteNotFound(String),

    /// Konflikt, aber die andere Fassung gibt es inzwischen nicht mehr.
    #[error("This note is no longer on the server. Keep your version to upload it again.")]
    GoneFromServer,

    /// Parsing-Fehler (JSON, YAML, etc.)
    #[error("Parse error: {0}")]
    ParseError(String),

    /// Storage-Fehler (Credentials, Settings)
    #[error("Storage error: {0}")]
    StorageError(String),

    /// Ungültige Credentials
    #[error("Invalid credentials")]
    InvalidCredentials,

    /// Der Server leitet auf einen anderen Host oder Port um, die Anmeldung geht dorthin nicht mit. Genannt
    /// wird die Adresse, die in die Einstellungen gehört.
    #[error("The server redirects to {0}.")]
    Redirected(String),

    /// Ebenso, aber zu etwas anderem als dem Sync-Ordner, etwa einer Anmeldeseite.
    #[error("The server redirects to a different page, {0}.")]
    RedirectedToPage(String),

    /// Netzwerk-Fehler
    #[error("Network error: {0}")]
    NetworkError(String),

    /// `If-Match` abgelehnt (HTTP 412) — auf dem Server steht eine fremde Fassung.
    /// Eigene Variante, damit der Sync daraus einen Konflikt machen kann, statt am
    /// Fehlertext zu raten.
    #[error("Precondition failed: server copy has changed")]
    PreconditionFailed,

    /// Sync-Ordner ist verschlüsselt, hier fehlt der passende Schlüssel. Kein Fehler, sondern der
    /// Normalfall auf einem weiteren Gerät: Passphrase eingeben ([`crate::e2ee::join`]).
    #[error("Sync paused: this sync folder is end-to-end encrypted. Enter the passphrase or the recovery code to sync on this computer. Until then, nothing on the server is changed and your notes stay on this computer.")]
    E2eeBlocked,

    /// Dieses Gerät verschlüsselt den Ordner, aber `e2ee.json` ist weg: anderswo ausgeschaltet, oder
    /// jemand hat die Datei gelöscht. Nie von selbst auf Klartext zurückfallen.
    #[error("Sync paused: this computer encrypts this sync folder, but its encryption file e2ee.json is missing on the server. Nothing on the server is changed and your notes stay on this computer.")]
    E2eeMarkerGone,

    #[error("Sync paused: this sync folder uses a newer encryption format. Update Simple Notes Desktop to sync. Until then, nothing on the server is changed and your notes stay on this computer.")]
    E2eeNewerVersion,

    /// Dieses Gerät schaltet die Verschlüsselung gerade ein ([`crate::e2ee_migration`]).
    #[error("Sync paused: this computer is still encrypting this sync folder. To change the server, the username or the sync folder, cancel that first. Your notes stay on this computer.")]
    E2eeMigrating,

    #[error("Wrong passphrase or recovery code.")]
    E2eeWrongSecret,

    /// Die Löschliste schreibt das erste Gerät als letzte Datei. Ohne sie fehlen noch Notizen.
    #[error("The other device hasn't finished encrypting yet. Try again later.")]
    E2eeNotReady,

    #[error("These notes on the server can't be decrypted: {0}. Nothing was changed.")]
    E2eeUnreadable(String),

    #[error("The encryption file is back on the server, so this sync folder is still encrypted. Nothing was changed.")]
    E2eeStillOn,

    // Einschalten ([`crate::e2ee_migration`]). `{0}` nennt die Betroffenen in Anführungszeichen.
    #[error("This sync folder already has an encryption file.")]
    E2eeAlreadyOn,

    /// `{sync_folder}-e2ee/` oder `-e2ee-assets/` ohne Marker. Löschen nur nach Rückfrage.
    #[error("There is already an encrypted folder on the server. It may be left over from before, or another device is turning on encryption right now.")]
    E2eeLeftover,

    #[error("Resolve the conflicts in these notes first: {0}.")]
    E2eeConflicts(String),

    #[error("These files on the server can't be read: {0}.")]
    E2eeSourceUnreadable(String),

    #[error("These notes show images that are neither on this computer nor on the server: {0}.")]
    E2eeImagesMissing(String),

    /// Marker oder Ordner des Auftrags sind weg. Neu beginnen ist gefahrlos, hier ist nichts umgestellt.
    #[error("The encrypted folder on the server was removed or replaced. Cancel, then turn on encryption again.")]
    E2eeTargetGone,

    #[error("Encryption is being turned on for another server, username or sync folder. Enter that one again to continue or to cancel.")]
    E2eeOtherTarget,

    #[error("The encrypted copy is complete and other devices may already use it. It can't be cancelled any more.")]
    E2eeCancelTooLate,

    // Ausschalten
    #[error("These notes are not uploaded yet: {0}. Sync first, then try again.")]
    E2eeNotUploaded(String),

    #[error("Another device keeps changing notes. Try again in a moment.")]
    E2eeBusy,

    #[error("Encryption is being turned off. Wait until that is done, or cancel it first.")]
    E2eeTurningOff,

    /// Der Auftrag ist unlesbar, und auf dem Server liegt eine unfertige Kopie. Löschen nur nach Rückfrage.
    #[error("There is an unfinished encrypted copy on the server. It may be from this computer, or another device is turning on encryption right now.")]
    E2eeUnproven,

    #[error("A folder named \"{0}\" already exists. Upper and lower case count as the same name.")]
    FolderExists(String),

    /// Nicht zu entschlüsseln: falscher Schlüssel, vertauschte oder beschädigte Datei.
    #[error("Encryption error: {0}")]
    Crypto(#[from] crate::crypto::CryptoError),

    /// Ungültiges Timestamp-Format
    #[allow(dead_code)]
    #[error("Invalid timestamp: {0}")]
    InvalidTimestamp(String),

    /// Dateisystem-/Öffnen-Fehler (z.B. .ics-Export)
    #[error("File error: {0}")]
    Io(String),

    /// Bild-Decode-/Encode-Fehler (Foto einfügen)
    #[error("Image error: {0}")]
    Image(String),
}

impl AppError {
    /// Grund einer E2EE-Sperre, wie Android ihn speichert und protokolliert. `None` = andere Fehler.
    pub fn e2ee_why(&self) -> Option<&'static str> {
        match self {
            Self::E2eeBlocked => Some("e2ee_active"),
            Self::E2eeMarkerGone => Some("e2ee_marker_gone"),
            Self::E2eeNewerVersion => Some("e2ee_newer_version"),
            Self::E2eeMigrating => Some("e2ee_migrating"),
            _ => None,
        }
    }
}

/// Serialisierung für Tauri (Fehler als String)
impl serde::Serialize for AppError {
    fn serialize<S>(&self, serializer: S) -> std::result::Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        serializer.serialize_str(&self.to_string())
    }
}

/// Result-Alias für einfacheres Error Handling
pub type Result<T> = std::result::Result<T, AppError>;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_error_display() {
        let err = AppError::NotConnected;
        assert_eq!(err.to_string(), "Not connected to server");
    }

    #[test]
    fn test_error_webdav() {
        let err = AppError::WebDav("404 Not Found".to_string());
        assert!(err.to_string().contains("404"));
    }

    #[test]
    fn test_error_serialize() {
        let err = AppError::NoteNotFound("abc123".to_string());
        let json = serde_json::to_string(&err).unwrap();

        assert!(json.contains("Note not found"));
        assert!(json.contains("abc123"));
    }
}
