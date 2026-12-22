import { convertFileSrc, invoke } from '@tauri-apps/api/core';

/**
 * WebDAV Connection Service
 * @param {string} url - WebDAV server URL
 * @param {string} username - Username
 * @param {string} password - Password
 * @param {string|null} syncFolder - Sync folder name (default: "notes")
 */
export async function connect(url, username, password, syncFolder = null) {
  return await invoke('connect', { url, username, password, syncFolder });
}

/**
 * List all notes from WebDAV server
 * @returns {Promise<Array>} Array of note metadata objects
 */
export async function listNotes() {
  return await invoke('list_notes');
}

/**
 * Get a specific note by ID
 * @param {string} id - Note ID
 * @returns {Promise<Object>} Note object
 */
export async function getNote(id) {
  return await invoke('get_note', { id });
}

/**
 * Save a note to WebDAV server
 * @param {Object} note - Note object to save
 * @returns {Promise<Object>} Updated note with new timestamp
 */
export async function saveNote(note) {
  return await invoke('save_note', { note });
}

/**
 * Create a new note
 * @param {string} title - Note title
 * @param {string} noteType - Note type: "TEXT" or "CHECKLIST"
 * @returns {Promise<Object>} New note object
 */
export async function createNote(title, noteType) {
  return await invoke('create_note', { title, noteType });
}

/**
 * Delete a note (soft-delete → trash)
 * @param {string} id - Note ID to delete
 */
export async function deleteNote(id) {
  return await invoke('delete_note', { id });
}

/**
 * Get stored credentials
 * @returns {Promise<Object|null>} Credentials object or null
 */
export async function getCredentials() {
  return await invoke('get_credentials');
}

/**
 * Save credentials
 * @param {Object} credentials - Credentials object {url, username, password}
 */
export async function saveCredentials(credentials) {
  return await invoke('save_credentials', { credentials });
}

/**
 * Clear stored credentials
 */
export async function clearCredentials() {
  return await invoke('clear_credentials');
}

/**
 * Get device ID
 * @returns {Promise<string>} Device ID
 */
export async function getDeviceId() {
  return await invoke('get_device_id');
}

/**
 * Get settings
 * @returns {Promise<Object>} Settings object
 */
export async function getSettings() {
  return await invoke('get_settings');
}

/**
 * Save settings
 * @param {Object} settings - Settings object {theme, autosave}
 */
export async function saveSettings(settings) {
  return await invoke('save_settings', { settings });
}

/**
 * Get app version
 * @returns {Promise<string>} App version string
 */
export async function getAppVersion() {
  return await invoke('get_app_version');
}

/**
 * Get desktop environment
 * @returns {Promise<string|null>} Desktop environment name (kde, gnome, etc.) or null
 */
export async function getDesktopEnvironment() {
  return await invoke('get_desktop_environment');
}

/**
 * Update the minimize-to-tray runtime setting
 * @param {boolean} enabled - Whether minimize-to-tray is enabled
 */
export async function updateTraySetting(enabled) {
  return await invoke('update_tray_setting', { enabled });
}

/**
 * Pin or unpin multiple notes
 * @param {string[]} ids - Array of note IDs
 * @param {boolean} pinned - true = pin, false = unpin
 */
export async function pinNotes(ids, pinned) {
  return await invoke('pin_notes', { ids, pinned });
}

/**
 * Set or remove the background color of multiple notes
 * @param {string[]} ids - Array of note IDs
 * @param {string|null} color - Hex color string (e.g. "#F28B82") or null to remove
 */
export async function colorNotes(ids, color) {
  return await invoke('color_notes', { ids, color: color ?? null });
}

/**
 * List all folders
 * @returns {Promise<Array<{name: string, color: string|null}>>}
 */
export async function listFolders() {
  return await invoke('list_folders');
}

/**
 * Create a new folder
 * @param {string} name - Folder name
 * @param {string|null} color - Optional hex color
 * @param {boolean} localOnly - If true, folder is never synced to the server
 * @returns {Promise<Array>} Updated folder list
 */
export async function createFolder(name, color = null, localOnly = false) {
  return await invoke('create_folder', { name, color, localOnly });
}

/**
 * Toggle a folder between server-synced and local-only.
 * @param {string} name - Folder name
 * @param {boolean} localOnly - true = exclude from sync; false = re-include
 * @param {boolean} removeFromServer - Phase 3: delete server copies (true) or keep them (false)
 * @returns {Promise<Array>} Updated folder list
 */
export async function setFolderLocalOnly(name, localOnly, removeFromServer = true) {
  return await invoke('set_folder_local_only', { name, localOnly, removeFromServer });
}

/**
 * Rename a folder (moves all contained notes)
 * @param {string} oldName
 * @param {string} newName
 * @returns {Promise<Array>} Updated folder list
 */
export async function renameFolder(oldName, newName) {
  return await invoke('rename_folder', { oldName, newName });
}

/**
 * Delete a folder
 * @param {string} name - Folder name
 * @param {boolean} keepNotes - true = move notes to root; false = delete notes too
 * @returns {Promise<Array>} Updated folder list
 */
export async function deleteFolder(name, keepNotes) {
  return await invoke('delete_folder', { name, keepNotes });
}

/**
 * Set or remove folder color
 * @param {string} name - Folder name
 * @param {string|null} color - Hex color or null
 * @returns {Promise<Array>} Updated folder list
 */
export async function setFolderColor(name, color) {
  return await invoke('set_folder_color', { name, color: color ?? null });
}

/**
 * Move notes to a different folder
 * @param {string[]} ids - Note IDs to move
 * @param {string|null} targetFolder - Target folder (null = root)
 */
export async function moveNotes(ids, targetFolder) {
  return await invoke('move_notes', {
    ids,
    targetFolder: targetFolder ?? null,
  });
}

/**
 * Get the current operating system platform
 * @returns {Promise<'windows'|'linux'|'macos'|'unknown'>}
 */
export async function getPlatform() {
  return await invoke('get_platform');
}

/**
 * Check whether an in-app update is available (Windows only).
 * Returns the new version string if an update is available, or null if up-to-date.
 * On Linux/macOS always returns null — updates are handled by the package manager.
 * @returns {Promise<string|null>} New version string or null
 */
export async function checkForUpdates() {
  return await invoke('check_for_updates');
}

/**
 * Download and install the available update (Windows only).
 * The app will exit after a successful install; the NSIS installer
 * starts the new version automatically.
 * @returns {Promise<void>}
 */
export async function installUpdate() {
  return await invoke('install_update');
}

export async function trashNote(id) {
  return await invoke('trash_note', { id });
}

export async function restoreNote(id) {
  return await invoke('restore_note', { id });
}

export async function deleteNotePermanent(id) {
  return await invoke('delete_note_permanent', { id });
}

export async function listTrash() {
  return await invoke('list_trash');
}

export async function emptyTrash() {
  return await invoke('empty_trash');
}

/**
 * Archive or unarchive multiple notes
 * @param {string[]} ids - Array of note IDs
 * @param {boolean} archived - true = archive, false = unarchive
 */
export async function archiveNotes(ids, archived) {
  return await invoke('archive_notes', { ids, archived });
}

export async function listArchive() {
  return await invoke('list_archive');
}

/**
 * Run a server sync: download/upload notes, detect conflicts and server-side deletions.
 * @returns {Promise<void>}
 */
export async function sync() {
  return await invoke('sync');
}

/**
 * The server's copy of a note in conflict, to compare. Changes nothing.
 * @param {string} id - Note ID
 * @returns {Promise<Object>} Note object
 */
export async function getServerVersion(id) {
  return await invoke('get_server_version', { id });
}

/**
 * Resolve a sync conflict for a note.
 * @param {string} id - Note ID
 * @param {'keep_mine'|'use_server'} resolution - Which version to keep
 * @returns {Promise<void>}
 */
export async function resolveConflict(id, resolution) {
  return await invoke('resolve_conflict', { id, resolution });
}

export async function disconnect() {
  return await invoke('disconnect');
}

export async function testConnection(url, username, password, syncFolder = null) {
  return await invoke('test_connection', { url, username, password, syncFolder });
}

export async function isConnected() {
  return await invoke('is_connected');
}

/**
 * Count notes at risk of being lost on a remote-target change.
 * @returns {Promise<{at_risk: number, local_only: number}>}
 */
export async function countUnsynced() {
  return await invoke('count_unsynced');
}

/**
 * "Take notes along": reset all notes to PENDING so the next connect/sync uploads them
 * to the new target and merges its existing content in. Non-destructive.
 * @returns {Promise<void>}
 */
export async function migrateToNewTarget() {
  return await invoke('migrate_to_new_target');
}

/**
 * "Don't take along": discard local notes/folders and replace them with the new target's
 * content. Rejects if the new target is unreachable. Resolves only after the download completes.
 * `secret`: passphrase or recovery code if {@link e2eeCheck} says that the target is locked.
 * @returns {Promise<void>}
 */
export async function replaceWithNewTarget(url, username, password, syncFolder = null, secret = null) {
  return await invoke('replace_with_new_target', { url, username, password, syncFolder, secret });
}

/**
 * Check whether the Markdown mirror folder ({syncFolder}-md/) already exists on the server.
 * @returns {Promise<boolean>}
 */
export async function mdMirrorExists(url, username, password, syncFolder = null) {
  return await invoke('md_mirror_exists', { url, username, password, syncFolder });
}

/**
 * Encryption of the configured sync folder as of the last sync. No request.
 * @returns {Promise<{blocked: string|null, encrypted: boolean, undecryptable: number}>}
 */
export async function e2eeStatus() {
  return await invoke('e2ee_status');
}

/**
 * Unlock the encrypted sync folder with its passphrase or recovery code and merge the local notes
 * with it. Reads from the server only, sync afterwards.
 * @returns {Promise<void>}
 */
export async function joinEncryption(secret) {
  return await invoke('join_encryption', { secret });
}

/**
 * Whether encrypted notes are still on the server although the encryption file is missing.
 * @returns {Promise<boolean>}
 */
export async function encryptedNotesLeft() {
  return await invoke('encrypted_notes_left');
}

/**
 * Continue without encryption after it was turned off on another device. Ask the user first.
 * @returns {Promise<void>}
 */
export async function leaveEncryption() {
  return await invoke('leave_encryption');
}

/**
 * The same state as {@link e2eeStatus} for a target that is not saved yet, asked from the server.
 * @returns {Promise<{blocked: ?string, encrypted: boolean, undecryptable: number}>}
 */
export async function e2eeCheck(url, username, password, syncFolder = null) {
  return await invoke('e2ee_check', { url, username, password, syncFolder });
}

/**
 * Backfill the Markdown mirror for all existing notes after enabling the setting
 * (false → true). Marks every note PENDING so the next sync writes its `.md` file too.
 * @returns {Promise<void>}
 */
export async function backfillMarkdown() {
  return await invoke('backfill_markdown');
}

/**
 * Show the main window (initially created hidden to avoid a blank-white frame before first paint)
 */
export async function showMainWindow() {
  return await invoke('show_main_window');
}

/**
 * Generate an .ics calendar event and open it with the OS default handler.
 * @param {string} title - Event title
 * @param {string} description - Event description
 */
export async function exportToCalendar(title, description) {
  return await invoke('export_to_calendar', { title, description });
}

/**
 * Process a picked image file (compression per `mode`) and cache it content-addressed
 * in the local asset store.
 * @param {string} path - Absolute path of the picked image file
 * @param {'compressed'|'lossless'|'original'} mode - Compression mode
 * @returns {Promise<string>} Asset file name (build the content reference as `.assets/<name>`)
 */
export async function attachImage(path, mode) {
  return await invoke('attach_image', { path, mode });
}

/**
 * Build a webview-loadable URL for a cached asset (served by the `snasset` custom protocol).
 * The webview loads it natively — parallel, streamed, and cached by `Cache-Control`.
 * @param {string} name - Asset file name (from a `.assets/<name>` reference)
 * @returns {string} URL to use as an `<img src>`
 */
export function assetUrl(name) {
  return convertFileSrc(name, 'snasset');
}

/**
 * Read EXIF metadata + dimensions of a cached image asset, for the image info dialog.
 * @param {string} name - Asset file name
 * @returns {Promise<Object|null>} ImageMetadata, or null if unreadable
 */
export async function getImageMetadata(name) {
  return await invoke('get_image_metadata', { name });
}

/**
 * Last local activity log entries, newest first (tail-read, no full file load).
 * @returns {Promise<Array>} Array of activity log entry objects
 */
export async function listActivityLog() {
  return await invoke('list_activity_log');
}

/**
 * Clear the local activity log. The log never leaves the device unless shared explicitly.
 * @returns {Promise<void>}
 */
export async function clearActivityLog() {
  return await invoke('clear_activity_log');
}

/**
 * Read a cached asset as a `data:` URL, for share/copy-as-text.
 * @param {string} name - Asset file name
 * @returns {Promise<string|null>} data URL, or null if not (yet) synced locally
 */
export async function getAssetDataUrl(name) {
  return await invoke('get_asset_data_url', { name });
}

/**
 * Copy a cached asset to the system clipboard as an image.
 * @param {string} name - Asset file name
 */
export async function copyImageToClipboard(name) {
  return await invoke('copy_image_to_clipboard', { name });
}
