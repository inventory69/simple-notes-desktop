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

    /// Sync-Ordner ist auf einem anderen Gerät Ende-zu-Ende verschlüsselt (E2EE-Slice 1). Kein
    /// Update-Versprechen im Text: der Desktop liest verschlüsselte Ordner erst mit Slice 6.
    #[error("Sync paused: this sync folder was end-to-end encrypted on another device. Simple Notes Desktop can't read encrypted folders yet, so nothing on the server is changed. Your notes stay on this computer. Turn encryption off on the other device to sync again.")]
    E2eeBlocked,

    /// Dieses Gerät verschlüsselt den Ordner, aber `e2ee.json` ist weg: anderswo ausgeschaltet, oder
    /// jemand hat die Datei gelöscht. Nie von selbst auf Klartext zurückfallen.
    #[error("Sync paused: encryption was turned off for this sync folder on another device, or its e2ee.json was deleted. Nothing on the server is changed. Your notes stay on this computer.")]
    E2eeMarkerGone,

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
