use serde::{Deserialize, Serialize};
use uuid::Uuid;

/// Sync-Status einer Notiz
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum SyncStatus {
    /// Erfolgreich synchronisiert
    #[default]
    Synced,
    /// Lokale Änderungen warten auf Sync
    Pending,
    /// Noch nie synchronisiert
    LocalOnly,
    /// Konflikt erkannt
    Conflict,
    /// Auf dem Server gelöscht während lokale Kopie noch existiert (Android-Parität)
    DeletedOnServer,
}

/// Typ der Notiz
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum NoteType {
    /// Normale Text-Notiz
    #[default]
    Text,
    /// Checkliste
    Checklist,
}

/// Ein Item in einer Checkliste
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ChecklistItem {
    /// UUID v4 für das Item
    pub id: String,
    /// Text des Items
    pub text: String,
    /// Ob das Item abgehakt ist
    pub is_checked: bool,
    /// Sortierreihenfolge (0-basiert)
    pub order: i32,
    /// Android v1.9.0 (F04): Ursprüngliche Sort-Position für MANUAL-Modus.
    /// Wird gemeinsam mit `order` bei jedem strukturellen Eingriff (Add, Delete,
    /// Drag-Drop) zementiert — identisches Verhalten zur Android-App.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub original_order: Option<i32>,
    /// Cross-App-Kompatibilität: alle Item-Felder, die die Desktop-App (noch)
    /// nicht modelliert — Android schreibt z.B. `createdAt`, `indentationLevel`,
    /// und künftige Felder kommen dazu. Werden 1:1 erhalten,
    /// damit ein Speichern auf dem Desktop sie nicht aus dem Server-JSON entfernt.
    #[serde(flatten)]
    pub extra: serde_json::Map<String, serde_json::Value>,
}

/// Eine Notiz
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Note {
    /// UUID v4, auch Dateiname
    pub id: String,

    /// Titel der Notiz
    pub title: String,

    /// Inhalt (Text oder Checklist-Fallback)
    pub content: String,

    /// Erstellungszeitpunkt (Unix ms)
    pub created_at: i64,

    /// Letzte Änderung (Unix ms)
    /// KRITISCH für Sync!
    pub updated_at: i64,

    /// Geräte-ID
    pub device_id: String,

    /// Sync-Status
    #[serde(default)]
    pub sync_status: SyncStatus,

    /// Typ der Notiz
    #[serde(default)]
    pub note_type: NoteType,

    /// Checklist-Items (nur für CHECKLIST)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub checklist_items: Option<Vec<ChecklistItem>>,

    /// Checklist Sort-Option (nur für CHECKLIST)
    /// Werte: "MANUAL", "ALPHABETICAL_ASC", "ALPHABETICAL_DESC", "UNCHECKED_FIRST", "CHECKED_FIRST"
    #[serde(skip_serializing_if = "Option::is_none")]
    pub checklist_sort_option: Option<String>,

    /// Android v2.5.0: Hintergrundfarbe der Notiz, Hex `#RRGGBB`. None = Standardfarbe.
    /// Desktop erhält den Wert bereits, rendert ihn aber noch NICHT (geplant, siehe Plan v0.5.0+).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub color: Option<String>,

    /// Android v2.5.0: Labels/Tags der Notiz (serverseitig zusätzlich in notes_labels.json aggregiert).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub labels: Option<Vec<String>>,

    /// Android v2.5.0: Google-Keep-Import-Marker (Epoch ms). None = nicht aus Keep importiert.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub imported_at: Option<i64>,

    /// Android v2.5.0: Pin-Status. None = nicht angepinnt.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub is_pinned: Option<bool>,

    /// Android v2.7.0: Ordner der Notiz (entspricht dem physischen Unterverzeichnis auf dem Server).
    /// None = Root-Ebene. KRITISCH: Der Pfad auf dem Server ist maßgebend — dieser Wert wird beim
    /// Laden immer aus dem Verzeichnis-Pfad gesetzt, nicht aus dem JSON-Inhalt.
    #[serde(
        rename = "folderName",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub folder_name: Option<String>,

    /// Android Trash-Feature: Zeitpunkt der Papierkorb-Verschiebung (Epoch ms).
    /// None = aktive Notiz. Getrashte Notizen behalten ihr JSON am Server (für Sync/Restore),
    /// nur der Markdown-Export wird gelöscht. Erscheint NICHT im Markdown-Frontmatter.
    #[serde(rename = "trashedAt", default, skip_serializing_if = "Option::is_none")]
    pub trashed_at: Option<i64>,

    /// Android Archive-Feature: Zeitpunkt der Archivierung (Epoch ms). None = nicht archiviert.
    /// Archivierte Notizen bleiben vollständig synchronisiert (inkl. Markdown-Export), erscheinen
    /// aber nicht in der Hauptliste/Ordner-Zählung — im Gegensatz zu Trash.
    #[serde(
        rename = "archivedAt",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub archived_at: Option<i64>,

    /// Android v2.21.0: letzte Inhaltsänderung (Titel, Text, Checkliste), nur für Anzeige und
    /// Sortierung. `updated_at` bleibt die LWW-Sync-Uhr und steigt auch bei Ordner, Pin, Farbe.
    /// Beim Laden mit `updated_at` vorbelegt ([`Note::fill_content_updated_at`]).
    #[serde(
        rename = "contentUpdatedAt",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub content_updated_at: Option<i64>,

    /// Cross-App-Kompatibilität: Auffangbecken für alle weiteren Notiz-Felder, die
    /// die Desktop-App nicht modelliert (inkl. künftiger Android-Schema-Erweiterungen).
    /// Werden beim Round-Trip 1:1 erhalten — der Kern des Datenverlust-Fix.
    #[serde(flatten)]
    pub extra: serde_json::Map<String, serde_json::Value>,
}

impl Note {
    /// Erstellt eine neue leere Notiz
    pub fn new(title: String, device_id: String) -> Self {
        let now = chrono::Utc::now().timestamp_millis();
        Self {
            id: Uuid::new_v4().to_string(),
            title,
            content: String::new(),
            created_at: now,
            updated_at: now,
            device_id,
            sync_status: SyncStatus::Synced,
            note_type: NoteType::Text,
            checklist_items: None,
            checklist_sort_option: None,
            color: None,
            labels: None,
            imported_at: None,
            is_pinned: None,
            folder_name: None,
            trashed_at: None,
            archived_at: None,
            content_updated_at: Some(now),
            extra: serde_json::Map::new(),
        }
    }

    /// Angezeigte Bearbeitungszeit, Fallback für alte Notizen und alte Clients.
    pub fn edited_at(&self) -> i64 {
        self.content_updated_at.unwrap_or(self.updated_at)
    }

    /// Vorbelegung nach jedem Laden: Sonst fiele eine Bestandsnotiz nach Verschieben/Pin/Farbe
    /// auf das gerade erhöhte `updated_at` zurück, und genau das soll die Inhaltszeit verhindern.
    pub fn fill_content_updated_at(&mut self) {
        self.content_updated_at.get_or_insert(self.updated_at);
    }

    /// Inhalt verschieden? Typabhängig wie Android: Bei Checklisten nur Titel und Items (Text,
    /// Haken, Reihenfolge, Ebene), nie der Fallback-`content`, den die Checkliste mitschleppt.
    pub fn content_differs(&self, other: &Note) -> bool {
        if self.note_type != other.note_type || self.title != other.title {
            return true;
        }
        if self.note_type != NoteType::Checklist {
            return self.content.trim() != other.content.trim();
        }
        let sorted = |n: &Note| {
            let mut items: Vec<(i32, String, bool, i64)> = n
                .checklist_items
                .iter()
                .flatten()
                .map(|i| {
                    let level = i.extra.get("indentationLevel").and_then(|v| v.as_i64());
                    (i.order, i.text.clone(), i.is_checked, level.unwrap_or(0))
                })
                .collect();
            items.sort_by_key(|i| i.0);
            items
        };
        sorted(self) != sorted(other)
    }

    /// Fingerabdruck von Titel und Inhalt, dieselbe Formel wie Androids `Note.textHash`. Ohne alles, was
    /// Verschieben, Anheften und Papierkorb ändern. Bleibt auf dem Gerät.
    pub fn text_hash(&self) -> String {
        use sha2::Digest;
        let (kind, body) = if self.note_type == NoteType::Checklist {
            let mut items: Vec<&ChecklistItem> = self.checklist_items.iter().flatten().collect();
            items.sort_by_key(|i| i.order);
            let line = |i: &&ChecklistItem| {
                let level = i.extra.get("indentationLevel").and_then(|v| v.as_i64());
                format!("{} {} {}", i.is_checked, level.unwrap_or(0), i.text)
            };
            let lines: Vec<String> = items.iter().map(line).collect();
            ("CHECKLIST", lines.join("\n"))
        } else {
            ("TEXT", self.content.trim().to_string())
        };
        hex::encode(sha2::Sha256::digest(format!(
            "{kind}\n{}\n{body}",
            self.title
        )))
    }

    /// Erstellt eine neue Checklisten-Notiz
    pub fn new_checklist(title: String, device_id: String) -> Self {
        let mut note = Self::new(title, device_id);
        note.note_type = NoteType::Checklist;
        note.checklist_items = Some(Vec::new());
        note.checklist_sort_option = Some("UNCHECKED_FIRST".to_string());
        note
    }

    /// Korrigiert den noteType basierend auf vorhandenen checklistItems
    /// Wird nach dem Deserialisieren aufgerufen um alte Notizen ohne noteType-Feld zu fixen
    pub fn fix_note_type(&mut self) {
        // Wenn checklistItems vorhanden sind, muss es eine CHECKLIST sein
        if let Some(items) = &self.checklist_items {
            if !items.is_empty() {
                self.note_type = NoteType::Checklist;
                return;
            }
        }
        // Wenn noteType CHECKLIST ist, aber keine Items vorhanden → initialisiere leere Liste
        if self.note_type == NoteType::Checklist && self.checklist_items.is_none() {
            self.checklist_items = Some(Vec::new());
        }
    }
}

/// Metadaten für die Notizen-Liste (mit Preview)
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NoteMetadata {
    pub id: String,
    pub title: String,
    pub content: String,
    pub created_at: i64,
    pub updated_at: i64,
    pub note_type: NoteType,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub checklist_items: Option<Vec<ChecklistItem>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub checklist_sort_option: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub is_pinned: Option<bool>,
    /// Android v2.5.0: Hintergrundfarbe der Notiz, Hex `#RRGGBB`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub color: Option<String>,
    /// Android v2.7.0: Ordner der Notiz (physisches Unterverzeichnis).
    #[serde(
        rename = "folderName",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub folder_name: Option<String>,
    /// Zeitpunkt der Papierkorb-Verschiebung (Epoch ms). None = aktive Notiz.
    #[serde(rename = "trashedAt", default, skip_serializing_if = "Option::is_none")]
    pub trashed_at: Option<i64>,
    /// Zeitpunkt der Archivierung (Epoch ms). None = nicht archiviert.
    #[serde(
        rename = "archivedAt",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub archived_at: Option<i64>,
    /// Android v2.21.0: Inhaltszeit für Anzeige und Sortierung (Frontend: `contentUpdatedAt ?? updatedAt`).
    #[serde(
        rename = "contentUpdatedAt",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub content_updated_at: Option<i64>,
    /// Sync-Status für Konflikt-Badge im Frontend (Phase 6).
    /// Wird aus dem Sync-Cache überlagert; default SYNCED für Server-Notizen ohne Cache-Eintrag.
    #[serde(default)]
    pub sync_status: SyncStatus,
}

impl NoteMetadata {
    /// Wie [`Note::edited_at`].
    pub fn edited_at(&self) -> i64 {
        self.content_updated_at.unwrap_or(self.updated_at)
    }
}

impl From<&Note> for NoteMetadata {
    fn from(note: &Note) -> Self {
        Self {
            id: note.id.clone(),
            title: note.title.clone(),
            content: note.content.clone(),
            created_at: note.created_at,
            updated_at: note.updated_at,
            note_type: note.note_type,
            checklist_items: note.checklist_items.clone(),
            checklist_sort_option: note.checklist_sort_option.clone(),
            is_pinned: note.is_pinned,
            color: note.color.clone(),
            folder_name: note.folder_name.clone(),
            trashed_at: note.trashed_at,
            archived_at: note.archived_at,
            content_updated_at: note.content_updated_at,
            sync_status: note.sync_status,
        }
    }
}

/// Ein Eintrag im gemeinsamen Lösch-Ledger (`deletions.json`).
/// camelCase entspricht exakt dem Android-`DeletionTracker`-Format (cross-app contract).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DeletionRecord {
    pub id: String,
    pub deleted_at: i64,
    pub device_id: String,
}

/// Gemeinsames Lösch-Ledger für permanente Notiz-Löschungen (`deletions.json`).
/// Gelesen und geschrieben von Desktop und Android, damit ein Permanent-Delete
/// auf einem Gerät nicht auf dem anderen als "versehentlich" gewertet wird.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct DeletionLedger {
    #[serde(default)]
    pub version: i32,
    #[serde(default)]
    pub deleted_notes: Vec<DeletionRecord>,
}

/// Test-Hilfsmethoden — werden nur beim Compilieren von Tests eingebunden.
/// Die ursprünglichen Produktions-Implementierungen wurden im "remove dead code"-
/// Refactor entfernt; die Tests brauchen sie aber weiterhin.
#[cfg(test)]
impl ChecklistItem {
    pub fn new(text: String, order: i32) -> Self {
        Self {
            id: uuid::Uuid::new_v4().to_string(),
            text,
            is_checked: false,
            order,
            original_order: None,
            extra: serde_json::Map::new(),
        }
    }
}

#[cfg(test)]
impl Note {
    /// Setzt updated_at auf jetzt (nur für Tests)
    pub fn touch(&mut self) {
        self.updated_at = chrono::Utc::now().timestamp_millis();
    }

    /// Erzeugt den Checklist-Fallback-String `[ ] text` / `[x] text` (nur für Tests)
    pub fn generate_checklist_fallback(&self) -> String {
        let Some(items) = &self.checklist_items else {
            return String::new();
        };
        let mut sorted = items.clone();
        sorted.sort_by_key(|i| i.order);
        sorted
            .iter()
            .map(|i| {
                if i.is_checked {
                    format!("[x] {}", i.text)
                } else {
                    format!("[ ] {}", i.text)
                }
            })
            .collect::<Vec<_>>()
            .join("\n")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_note_creation() {
        let note = Note::new("Test Title".to_string(), "tauri-abc123".to_string());

        assert!(!note.id.is_empty());
        assert_eq!(note.title, "Test Title");
        assert_eq!(note.device_id, "tauri-abc123");
        assert_eq!(note.note_type, NoteType::Text);
        assert!(note.created_at > 0);
        assert_eq!(note.created_at, note.updated_at);
    }

    #[test]
    fn test_checklist_note_creation() {
        let note = Note::new_checklist("Shopping".to_string(), "tauri-abc123".to_string());

        assert_eq!(note.note_type, NoteType::Checklist);
        assert!(note.checklist_items.is_some());
        assert!(note.checklist_items.unwrap().is_empty());
    }

    #[test]
    fn test_checklist_item_creation() {
        let item = ChecklistItem::new("Buy milk".to_string(), 0);

        assert!(!item.id.is_empty());
        assert_eq!(item.text, "Buy milk");
        assert!(!item.is_checked);
        assert_eq!(item.order, 0);
    }

    #[test]
    fn test_note_touch_updates_timestamp() {
        let mut note = Note::new("Test".to_string(), "tauri-abc".to_string());
        let original = note.updated_at;

        std::thread::sleep(std::time::Duration::from_millis(10));
        note.touch();

        assert!(note.updated_at > original);
    }

    #[test]
    fn test_generate_checklist_fallback() {
        let mut note = Note::new_checklist("List".to_string(), "tauri-abc".to_string());
        note.checklist_items = Some(vec![
            ChecklistItem {
                id: "1".to_string(),
                text: "Item A".to_string(),
                is_checked: false,
                order: 0,
                ..Default::default()
            },
            ChecklistItem {
                id: "2".to_string(),
                text: "Item B".to_string(),
                is_checked: true,
                order: 1,
                ..Default::default()
            },
        ]);

        let fallback = note.generate_checklist_fallback();

        assert!(fallback.contains("[ ] Item A"));
        assert!(fallback.contains("[x] Item B"));
    }

    #[test]
    fn test_note_metadata_from_note() {
        let note = Note::new("My Note".to_string(), "tauri-abc".to_string());
        let meta: NoteMetadata = (&note).into();

        assert_eq!(meta.id, note.id);
        assert_eq!(meta.title, note.title);
        assert_eq!(meta.created_at, note.created_at);
        assert_eq!(meta.updated_at, note.updated_at);
        assert_eq!(meta.note_type, note.note_type);
        assert_eq!(meta.is_pinned, note.is_pinned);
        assert_eq!(meta.color, note.color);
        assert_eq!(meta.folder_name, note.folder_name);
    }

    #[test]
    fn test_note_folder_name_round_trip() {
        let json = r#"{
            "id": "abc",
            "title": "T",
            "content": "C",
            "createdAt": 1700000000000,
            "updatedAt": 1700000000001,
            "deviceId": "tauri-xyz",
            "folderName": "Work"
        }"#;
        let note: Note = serde_json::from_str(json).unwrap();
        assert_eq!(note.folder_name.as_deref(), Some("Work"));

        let out = serde_json::to_value(&note).unwrap();
        assert_eq!(out["folderName"], "Work");
        // folderName must NOT appear in extra
        assert!(
            !note.extra.contains_key("folderName"),
            "folderName must not be in extra"
        );
    }

    #[test]
    fn test_note_folder_name_absent_when_none() {
        let note = Note::new("T".to_string(), "tauri-x".to_string());
        assert_eq!(note.folder_name, None);
        let out = serde_json::to_value(&note).unwrap();
        assert!(!out.as_object().unwrap().contains_key("folderName"));
    }

    #[test]
    fn test_note_trashed_at_round_trip() {
        let json = r#"{
            "id": "abc",
            "title": "T",
            "content": "C",
            "createdAt": 1700000000000,
            "updatedAt": 1700000000001,
            "deviceId": "tauri-xyz",
            "trashedAt": 1700000000000
        }"#;
        let note: Note = serde_json::from_str(json).unwrap();
        assert_eq!(note.trashed_at, Some(1700000000000));
        assert!(
            !note.extra.contains_key("trashedAt"),
            "trashedAt must not be in extra"
        );
        let out = serde_json::to_value(&note).unwrap();
        assert_eq!(out["trashedAt"], 1700000000000i64);
        // Must appear exactly once — not also in a flattened extra key
        let obj = out.as_object().unwrap();
        assert!(!obj.contains_key("extra"));
    }

    #[test]
    fn test_note_trashed_at_absent_when_none() {
        let note = Note::new("T".to_string(), "tauri-x".to_string());
        assert_eq!(note.trashed_at, None);
        let out = serde_json::to_value(&note).unwrap();
        assert!(!out.as_object().unwrap().contains_key("trashedAt"));
    }

    #[test]
    fn test_note_archived_at_round_trip() {
        let json = r#"{
            "id": "abc",
            "title": "T",
            "content": "C",
            "createdAt": 1700000000000,
            "updatedAt": 1700000000001,
            "deviceId": "tauri-xyz",
            "archivedAt": 1700000000000
        }"#;
        let note: Note = serde_json::from_str(json).unwrap();
        assert_eq!(note.archived_at, Some(1700000000000));
        assert!(
            !note.extra.contains_key("archivedAt"),
            "archivedAt must not be in extra"
        );
        let out = serde_json::to_value(&note).unwrap();
        assert_eq!(out["archivedAt"], 1700000000000i64);
        let obj = out.as_object().unwrap();
        assert!(!obj.contains_key("extra"));
    }

    #[test]
    fn test_note_archived_at_absent_when_none() {
        let note = Note::new("T".to_string(), "tauri-x".to_string());
        assert_eq!(note.archived_at, None);
        let out = serde_json::to_value(&note).unwrap();
        assert!(!out.as_object().unwrap().contains_key("archivedAt"));
    }

    #[test]
    fn test_note_metadata_carries_archived_at() {
        let mut note = Note::new("My Note".to_string(), "tauri-abc".to_string());
        note.archived_at = Some(1700000000000);
        let meta: NoteMetadata = (&note).into();
        assert_eq!(meta.archived_at, Some(1700000000000));

        let note2 = Note::new("Active".to_string(), "tauri-abc".to_string());
        let meta2: NoteMetadata = (&note2).into();
        assert_eq!(meta2.archived_at, None);
    }

    #[test]
    fn test_note_metadata_carries_trashed_at() {
        let mut note = Note::new("My Note".to_string(), "tauri-abc".to_string());
        note.trashed_at = Some(1700000000000);
        let meta: NoteMetadata = (&note).into();
        assert_eq!(meta.trashed_at, Some(1700000000000));

        let note2 = Note::new("Active".to_string(), "tauri-abc".to_string());
        let meta2: NoteMetadata = (&note2).into();
        assert_eq!(meta2.trashed_at, None);
    }

    #[test]
    fn test_note_metadata_carries_folder_name() {
        let mut note = Note::new("My Note".to_string(), "tauri-abc".to_string());
        note.folder_name = Some("Work".to_string());
        let meta: NoteMetadata = (&note).into();
        assert_eq!(meta.folder_name.as_deref(), Some("Work"));
    }

    #[test]
    fn test_note_metadata_from_pinned_note() {
        let mut note = Note::new("Pinned".to_string(), "tauri-abc".to_string());
        note.is_pinned = Some(true);
        let meta: NoteMetadata = (&note).into();

        assert_eq!(meta.is_pinned, Some(true));

        // Unpinned note → None (kein isPinned im JSON-Output)
        let note2 = Note::new("Normal".to_string(), "tauri-abc".to_string());
        let meta2: NoteMetadata = (&note2).into();
        assert_eq!(meta2.is_pinned, None);
    }

    // ── Cross-App-Kompatibilität: Felder-Erhaltung beim JSON-Round-Trip ──────────
    // Regression-Schutz für den Datenverlust-Bug: Speichern auf dem Desktop darf
    // KEINE Felder entfernen, die die Android-App schreibt (color, labels, …) und
    // auch keine künftigen, der Desktop-App unbekannten Felder.

    #[test]
    fn test_note_preserves_v250_and_unknown_fields() {
        // Notiz wie von der Android-App (v2.5.0) geschrieben + ein hypothetisches Zukunftsfeld.
        let json = r##"{
            "id": "abc",
            "title": "T",
            "content": "C",
            "createdAt": 1700000000000,
            "updatedAt": 1700000000001,
            "deviceId": "android-xyz",
            "syncStatus": "SYNCED",
            "noteType": "TEXT",
            "color": "#FF5733",
            "labels": ["work", "urgent"],
            "importedAt": 1699999999999,
            "isPinned": true,
            "futureField": {"nested": 42}
        }"##;

        let note: Note = serde_json::from_str(json).unwrap();
        assert_eq!(note.color.as_deref(), Some("#FF5733"));
        assert_eq!(
            note.labels.as_deref(),
            Some(&["work".to_string(), "urgent".to_string()][..])
        );
        assert_eq!(note.imported_at, Some(1699999999999));
        assert_eq!(note.is_pinned, Some(true));
        assert!(
            note.extra.contains_key("futureField"),
            "unknown field must land in extra"
        );

        // Re-Serialisierung darf nichts davon verlieren (der eigentliche Bug).
        let out = serde_json::to_value(&note).unwrap();
        assert_eq!(out["color"], "#FF5733");
        assert_eq!(out["labels"][0], "work");
        assert_eq!(out["labels"][1], "urgent");
        assert_eq!(out["importedAt"], 1699999999999i64);
        assert_eq!(out["isPinned"], true);
        assert_eq!(out["futureField"]["nested"], 42);
    }

    #[test]
    fn test_note_without_extra_fields_stays_clean() {
        // Eine frische Notiz darf weder null-Felder noch einen "extra"-Key serialisieren.
        let note = Note::new("T".to_string(), "tauri-x".to_string());
        let out = serde_json::to_value(&note).unwrap();
        let obj = out.as_object().unwrap();
        assert!(!obj.contains_key("color"));
        assert!(!obj.contains_key("labels"));
        assert!(!obj.contains_key("importedAt"));
        assert!(!obj.contains_key("isPinned"));
        // flatten darf NIE einen wörtlichen "extra"-Key erzeugen.
        assert!(!obj.contains_key("extra"));
    }

    #[test]
    fn test_checklist_item_preserves_android_fields() {
        // Android-ChecklistItem-Felder: originalOrder (v1.9.0 — jetzt benanntes Feld),
        // createdAt (v1.11.0), indentationLevel (v2.5.0 — weiterhin in extra).
        let json = r#"{
            "id": "i1",
            "text": "milk",
            "isChecked": false,
            "order": 0,
            "originalOrder": 3,
            "createdAt": 1700000000000,
            "indentationLevel": 2
        }"#;

        let item: ChecklistItem = serde_json::from_str(json).unwrap();

        // originalOrder landet jetzt im benannten Feld, nicht mehr in extra.
        assert_eq!(item.original_order, Some(3));
        assert!(
            !item.extra.contains_key("originalOrder"),
            "originalOrder darf nicht doppelt in extra stehen"
        );

        // Übrige Android-Felder bleiben in extra.
        assert_eq!(
            item.extra.get("createdAt").and_then(|v| v.as_i64()),
            Some(1700000000000)
        );
        assert_eq!(
            item.extra.get("indentationLevel").and_then(|v| v.as_i64()),
            Some(2)
        );

        // Re-Serialisierung: originalOrder erscheint genau einmal im Output.
        let out = serde_json::to_value(&item).unwrap();
        assert_eq!(out["originalOrder"], 3);
        assert_eq!(out["createdAt"], 1700000000000i64);
        assert_eq!(out["indentationLevel"], 2);

        // Kein wörtlicher "extra"-Key im Output.
        assert!(!out.as_object().unwrap().contains_key("extra"));
    }

    #[test]
    fn test_checklist_item_original_order_absent_when_none() {
        // Neu erstelltes Item (kein originalOrder) → Feld fehlt im JSON-Output.
        let item = ChecklistItem::new("task".to_string(), 2);
        assert_eq!(item.original_order, None);
        let out = serde_json::to_value(&item).unwrap();
        assert!(!out.as_object().unwrap().contains_key("originalOrder"));
    }

    // ── DeletionLedger / DeletionRecord JSON-Round-Trip ─────────────────────────
    // Sichert dass das camelCase-Format exakt dem Android-DeletionTracker entspricht.

    #[test]
    fn test_deletion_record_json_round_trip() {
        let json = r#"{
            "id": "11111111-1111-1111-1111-111111111111",
            "deletedAt": 1770000000000,
            "deviceId": "tauri-aabbccdd11223344"
        }"#;
        let record: DeletionRecord = serde_json::from_str(json).unwrap();
        assert_eq!(record.id, "11111111-1111-1111-1111-111111111111");
        assert_eq!(record.deleted_at, 1770000000000);
        assert_eq!(record.device_id, "tauri-aabbccdd11223344");

        let out = serde_json::to_value(&record).unwrap();
        assert_eq!(out["id"], "11111111-1111-1111-1111-111111111111");
        assert_eq!(out["deletedAt"], 1770000000000i64);
        assert_eq!(out["deviceId"], "tauri-aabbccdd11223344");
        // Snake-case variants must NOT appear
        assert!(!out.as_object().unwrap().contains_key("deleted_at"));
        assert!(!out.as_object().unwrap().contains_key("device_id"));
    }

    #[test]
    fn test_deletion_ledger_json_round_trip() {
        let json = r#"{
            "version": 1,
            "deletedNotes": [
                { "id": "aaaa", "deletedAt": 1000, "deviceId": "tauri-x" },
                { "id": "bbbb", "deletedAt": 2000, "deviceId": "android-y" }
            ]
        }"#;
        let ledger: DeletionLedger = serde_json::from_str(json).unwrap();
        assert_eq!(ledger.version, 1);
        assert_eq!(ledger.deleted_notes.len(), 2);
        assert_eq!(ledger.deleted_notes[0].id, "aaaa");
        assert_eq!(ledger.deleted_notes[1].deleted_at, 2000);

        let out = serde_json::to_value(&ledger).unwrap();
        assert_eq!(out["version"], 1);
        assert_eq!(out["deletedNotes"][0]["id"], "aaaa");
        assert_eq!(out["deletedNotes"][1]["deletedAt"], 2000i64);
        // snake_case must NOT appear
        assert!(!out.as_object().unwrap().contains_key("deleted_notes"));
    }

    #[test]
    fn test_deletion_ledger_default_is_empty() {
        let ledger = DeletionLedger::default();
        assert_eq!(ledger.version, 0);
        assert!(ledger.deleted_notes.is_empty());
    }

    #[test]
    fn test_deletion_ledger_empty_json_parses() {
        // 404 / empty body case — serde must not panic
        let ledger: DeletionLedger = serde_json::from_str("{}").unwrap();
        assert!(ledger.deleted_notes.is_empty());
    }

    #[test]
    fn test_content_updated_at_round_trip_and_prefill() {
        let json =
            r#"{"id":"x","title":"T","content":"c","createdAt":1,"updatedAt":7000,"deviceId":"d"}"#;
        let mut note: Note = serde_json::from_str(json).unwrap();
        assert_eq!(note.content_updated_at, None);
        assert_eq!(note.edited_at(), 7000);
        note.fill_content_updated_at();
        note.updated_at = 9000; // z.B. verschoben
        assert_eq!(note.edited_at(), 7000);

        let out = serde_json::to_value(&note).unwrap();
        assert_eq!(out["contentUpdatedAt"], 7000);
        assert!(!note.extra.contains_key("contentUpdatedAt"));
        let back: Note = serde_json::from_value(out).unwrap();
        assert_eq!(back.content_updated_at, Some(7000));
    }

    #[test]
    fn test_content_differs_text() {
        let a = Note::new("T".into(), "d".into());
        let mut b = a.clone();
        b.color = Some("#FF0000".into());
        b.is_pinned = Some(true);
        assert!(!a.content_differs(&b));
        b.content = "neu".into();
        assert!(a.content_differs(&b));
    }

    /// Werte unabhängig in Python gerechnet, aus der Formel von Androids `Note.textHash`.
    #[test]
    fn test_text_hash_matches_the_android_formula() {
        let mut text = Note::new("Titel ü".into(), "d".into());
        text.content = "  Zeile 1\nZeile 2\n".into();
        text.folder_name = Some("Work".into());
        assert_eq!(
            text.text_hash(),
            "e00807dbb4d7579651dda169ffa17a1790d69c943f88fe5a5623b57f911fb7a9"
        );
        let list: Note = serde_json::from_value(serde_json::json!({
            "id": "x", "title": "Einkauf", "content": "egal", "createdAt": 1, "updatedAt": 1,
            "deviceId": "d", "noteType": "CHECKLIST", "checklistItems": [
                { "id": "b", "text": "Brot", "isChecked": true, "order": 1, "indentationLevel": 1 },
                { "id": "a", "text": "Milch", "isChecked": false, "order": 0 }
            ]
        }))
        .unwrap();
        assert_eq!(
            list.text_hash(),
            "8dbf11183dc28f7b7f4f3151e4a71eb7d916841df08fa1f7b3ca8c71ddfb7d11"
        );
    }
}
