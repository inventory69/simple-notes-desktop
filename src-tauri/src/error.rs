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
