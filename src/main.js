import { listen } from '@tauri-apps/api/event';
import { getCurrentWindow, LogicalSize } from '@tauri-apps/api/window';
import { ChangelogDialog } from './components/ChangelogDialog.js';
import { NoteEditor } from './components/NoteEditor.js';
import { NotesList, needsDecision } from './components/NotesList.js';
import { SettingsDialog } from './components/SettingsDialog.js';
import { UpdateToast } from './components/UpdateToast.js';
import { dialogService } from './services/DialogService.js';
import noteService from './services/noteService.js';
import * as tauri from './services/tauri.js';
import { encryptionWarning } from './utils/encryption.js';
import { fillIcons, icon } from './utils/icons.js';
import { closeMenu, openMenu, openPop } from './utils/menu.js';
import { ago } from './utils/time.js';

const LAST_SYNC_KEY = 'lastSyncAt';

/**
 * Main Application
 */
export class App {
  constructor() {
    this.notesList = new NotesList();
    this.noteEditor = new NoteEditor();
    this.settingsDialog = new SettingsDialog();
    this.updateToast = new UpdateToast();
    this.changelogDialog = new ChangelogDialog();

    this.splash = document.getElementById('splash');
    this.mainContainer = document.getElementById('main-container');
    this.newNoteBtn = document.getElementById('new-note-btn');
    this.newChecklistBtn = document.getElementById('new-checklist-btn');
    this.addBtn = document.getElementById('add-btn');
    this.syncBtn = document.getElementById('sync-btn');
    this.syncIcon = document.getElementById('sync-icon');
    this.syncLabel = document.getElementById('sync-label');
    this.syncBlockedBanner = document.getElementById('sync-blocked-banner');
    this.syncBlockedTitle = document.getElementById('sync-blocked-title');
    this.syncBlockedText = document.getElementById('sync-blocked-text');
    this.syncBlockedBtn = document.getElementById('sync-blocked-btn');
    this.settingsBtn = document.getElementById('settings-btn');

    // F6: Batch Actions
    this.listHeader = document.getElementById('list-header');
    this.batchActionsBar = document.getElementById('batch-actions');
    this.batchDeleteBtn = document.getElementById('batch-delete-btn');
    this.batchCancelBtn = document.getElementById('batch-cancel-btn');
    this.batchPinBtn = document.getElementById('batch-pin-btn');
    this.batchColorBtn = document.getElementById('batch-color-btn');
    this.batchMoveBtn = document.getElementById('batch-move-btn');
    this.batchArchiveBtn = document.getElementById('batch-archive-btn');
    this.trashViewBtn = document.getElementById('trash-view-btn');
    this.archiveViewBtn = document.getElementById('archive-view-btn');
    this.selectionCount = this.batchActionsBar.querySelector('.selection-count');

    // Stand der Synchronisation für die Fußzeile, der Zeitpunkt überlebt einen Neustart
    this.online = false;
    this.syncState = { busy: false, error: null, paused: false, at: Number(localStorage.getItem(LAST_SYNC_KEY)) || 0 };

    this.init();
  }

  async init() {
    // Nicht awaiten — resized/positioniert nur das Fenster, hat keine Abhängigkeit zu
    // Theme/Notes-Loading. Awaiten würde den 200ms-Delay darin unnötig vor den Splash-Screen
    // schieben.
    this.clampWindowToMonitor();

    // Set up event listeners
    this.setupEventListeners();
    this.setupSidebarResize();

    // Detect desktop environment for theming
    await this.detectDesktopEnvironment();

    // Load theme
    const settings = await this.settingsDialog.loadAndApplyTheme();
    if (settings) {
      this.noteEditor.setAutosave(settings.autosave);
      this.noteEditor.setDefaultOpenMode(settings.default_open_mode);
      this.noteEditor.setImageCompressionMode(settings.image_compression_mode);
      this.noteEditor.setDefaultImageSizePercent(settings.default_image_size_percent);
    }

    // 'notes-synced' zuerst registrieren (lokale IPC, quasi sofort) — läuft damit
    // garantiert vor dem Hintergrund-Connect weiter unten, der das Event irgendwann
    // emittieren kann.
    listen('notes-synced', async ({ payload: error }) => {
      noteService.firstSyncPending = false;
      this._syncFinished(error);
      this.refreshSyncBlocked();
      await noteService.reload();
      const openNote = this.noteEditor.currentNote;
      if (!openNote) return;
      const updated = noteService.notes.find((n) => n.id === openNote.id);
      if (!updated) return;
      // Backend CONFLICT ist das autoritative Signal für „anderes Gerät hat editiert".
      // updatedAt-Vergleich allein liefert False-Positives: eigener Autosave bumpt den Timestamp.
      if (updated.syncStatus === 'CONFLICT') {
        await this.noteEditor.handleServerConflict();
      } else if (!this.noteEditor.isDirty() && updated.updatedAt > openNote.updatedAt) {
        // Konfliktfreies Update von einem anderen Gerät, keine lokalen ungespeicherten Edits.
        // noteService.notes enthält NoteMetadata (kein deviceId) — volles Note-Objekt holen.
        const fullNote = await noteService.getNote(updated.id);
        // Inzwischen gewechselt, weitergetippt oder gespeichert: Editor in Ruhe lassen.
        if (this.noteEditor.currentNote === openNote && !this.noteEditor.isDirty()) this.noteEditor.loadNote(fullNote);
      }
    });

    // Lokalen Online/Offline-Status prüfen und Haupt-UI SOFORT zeigen — local_store-Reads
    // sind unmittelbar, kein Netzwerk. Der eigentliche Server-Connect (Netzwerk-Roundtrip,
    // bis zu 30s Timeout) läuft dahinter im Hintergrund weiter (siehe _backgroundConnect).
    await this.checkAutoConnect();

    // Post-Update "What's new"-Teaser (alle Plattformen, kein Netzwerk) — unabhängig vom
    // Windows-only Update-Check weiter unten.
    this.changelogDialog.maybeShowTeaser().catch(() => {});

    // Startup-Update-Check fire-and-forget (Windows-only, wenn update_notifications aktiv)
    this._startupUpdateCheck();
  }

  _startupUpdateCheck() {
    // Nicht awaiten — läuft im Hintergrund, damit init() nicht blockiert
    this._doStartupUpdateCheck().catch(() => {});
  }

  async _doStartupUpdateCheck() {
    const settings = await tauri.getSettings();
    if (settings.update_notifications === false) return;
    // Bis zu 3 Versuche mit 3s Pause — GitHub CDN / Azure manchmal instabil
    for (let attempt = 0; attempt < 3; attempt++) {
      try {
        const version = await tauri.checkForUpdates();
        if (version) this.updateToast.show(version);
        return;
      } catch (_e) {
        if (attempt < 2) await new Promise((r) => setTimeout(r, 3000));
      }
    }
  }

  setupSidebarResize() {
    const handle = document.getElementById('sidebar-resize-handle');
    const sidebar = document.querySelector('.sidebar');
    const root = document.documentElement;

    const saved = localStorage.getItem('sidebarWidth');
    if (saved) root.style.setProperty('--sidebar-width', `${saved}px`);

    let dragging = false;
    let startX = 0;
    let startWidth = 0;

    handle.addEventListener('mousedown', (e) => {
      dragging = true;
      startX = e.clientX;
      startWidth = sidebar.offsetWidth;
      handle.classList.add('is-dragging');
      document.body.style.cursor = 'col-resize';
      document.body.style.userSelect = 'none';
      e.preventDefault();
    });

    document.addEventListener('mousemove', (e) => {
      if (!dragging) return;
      const w = Math.max(240, Math.min(520, startWidth + e.clientX - startX));
      root.style.setProperty('--sidebar-width', `${w}px`);
    });

    document.addEventListener('mouseup', () => {
      if (!dragging) return;
      dragging = false;
      handle.classList.remove('is-dragging');
      document.body.style.cursor = '';
      document.body.style.userSelect = '';
      localStorage.setItem('sidebarWidth', sidebar.offsetWidth);
    });
  }

  async clampWindowToMonitor() {
    try {
      // Kurz warten bis das Fenster vollständig gerendert ist, damit
      // outerSize() die echte Größe inkl. Titelleiste zurückgibt.
      await new Promise((r) => setTimeout(r, 200));

      const win = getCurrentWindow();
      const monitor = await win.currentMonitor();
      if (!monitor) return;

      const scale = monitor.scaleFactor;
      const logScreenW = Math.floor(monitor.size.width / scale);
      const logScreenH = Math.floor(monitor.size.height / scale);
      if (logScreenW < 400 || logScreenH < 300) return;

      const safeW = Math.floor(logScreenW * 0.92);
      const safeH = Math.floor(logScreenH * 0.92);

      // outerSize enthält Titelleiste/Ränder — nur das passt zum Monitor-Vergleich.
      const outer = await win.outerSize();
      const inner = await win.innerSize();
      const logOuterW = Math.floor(outer.width / scale);
      const logOuterH = Math.floor(outer.height / scale);
      const logInnerW = Math.floor(inner.width / scale);
      const logInnerH = Math.floor(inner.height / scale);

      if (logOuterW <= safeW && logOuterH <= safeH) return;

      // Dekorations-Overhead (Titelleiste, Ränder) berechnen
      const decorW = Math.max(0, logOuterW - logInnerW);
      const decorH = Math.max(0, logOuterH - logInnerH);

      const newW = Math.max(600, Math.min(logInnerW, safeW - decorW));
      const newH = Math.max(500, Math.min(logInnerH, safeH - decorH));

      if (newW !== logInnerW || newH !== logInnerH) {
        await win.setSize(new LogicalSize(newW, newH));
        await win.center();
      }
    } catch (_e) {
      // Fehler beim Fenstergröße-Clamp ignorieren
    }
  }

  async detectDesktopEnvironment() {
    try {
      const desktop = await tauri.getDesktopEnvironment();
      if (desktop) {
        console.log('Detected desktop environment:', desktop);
        if (desktop.includes('kde') || desktop.includes('plasma')) {
          document.documentElement.setAttribute('data-desktop', 'kde');
        }
      }
    } catch (error) {
      console.error('Failed to detect desktop environment:', error);
    }
  }

  setupEventListeners() {
    // Notes list selection
    this.notesList.onSelect((note) => this.noteEditor.loadNote(note));

    // F6: Notes list selection mode changes
    this.notesList.onSelectionChange((state) => {
      this.batchActionsBar.hidden = !state.selectionMode;
      this.listHeader.hidden = state.selectionMode;
      this.selectionCount.textContent = state.count > 0 ? `${state.count} selected` : 'Select notes';
    });

    // Note editor delete
    this.noteEditor.onDelete(() => this.notesList.refresh());

    // Settings save callback
    this.settingsDialog.onSave((settings) => {
      this.noteEditor.setAutosave(settings.autosave);
      this.noteEditor.setDefaultOpenMode(settings.default_open_mode);
      this.noteEditor.setImageCompressionMode(settings.image_compression_mode);
      this.noteEditor.setDefaultImageSizePercent(settings.default_image_size_percent);
    });

    // Settings "View changelog" callback
    this.settingsDialog.onViewChangelog(() => this.changelogDialog.showFull());

    this.settingsDialog.onEncryptionAction((action) => this.handleEncryption(action));

    // Settings reconnect callback (offline toggle or sync folder changed)
    this.settingsDialog.onReconnect(async () => {
      try {
        const s = await tauri.getSettings();
        this._setOnline(s.offline_mode === false);
      } catch (_e) {
        /* keep current state */
      }
      await this.handleConnected();
    });

    // Toolbar buttons
    this.newNoteBtn.addEventListener('click', () => this.handleNewNote());
    this.newChecklistBtn.addEventListener('click', () => this.handleNewChecklist());
    this.addBtn.addEventListener('click', () =>
      openMenu(this.addBtn, [
        { icon: 'note', label: 'New note', run: () => this.handleNewNote() },
        { icon: 'boxon', label: 'New checklist', run: () => this.handleNewChecklist() },
        { icon: 'folder', label: 'New folder', run: () => this.handleNewFolder() },
      ]),
    );
    this.syncBtn.addEventListener('click', () => this.showSyncState());
    this.settingsBtn.addEventListener('click', () => {
      // Speichern der Einstellungen leert den Editor (handleConnected).
      if (this.noteEditor.isDirty()) this.noteEditor.save();
      this.settingsDialog.show();
    });

    // F6: Batch action buttons
    this.batchDeleteBtn?.addEventListener('click', () => {
      this.notesList.deleteSelected();
    });
    this.batchCancelBtn?.addEventListener('click', () => {
      this.notesList.exitSelectionMode();
    });
    this.batchPinBtn?.addEventListener('click', () => {
      this.notesList.pinSelected();
    });
    this.batchColorBtn?.addEventListener('click', () => {
      this.notesList.colorSelected((ids, color) => this.noteEditor.applyListColor(ids, color));
    });
    this.batchMoveBtn?.addEventListener('click', () => {
      this.notesList.moveSelected();
    });
    this.batchArchiveBtn?.addEventListener('click', () => {
      this.notesList.archiveSelected();
    });

    // Trash view button
    this.trashViewBtn?.addEventListener('click', async () => {
      const entering = !noteService.isTrashMode();
      noteService.setArchiveMode(false);
      noteService.setTrashMode(entering);
      if (entering) {
        await noteService.loadTrash();
      }
    });

    // Archive view button
    this.archiveViewBtn?.addEventListener('click', async () => {
      const entering = !noteService.isArchiveMode();
      noteService.setTrashMode(false);
      noteService.setArchiveMode(entering);
      if (entering) {
        await noteService.loadArchive();
      }
    });

    // Keep trash/archive button active state in sync with mode (handles Escape / back button exits)
    noteService.subscribe(() => {
      this.trashViewBtn?.setAttribute('aria-pressed', String(noteService.isTrashMode()));
      this.archiveViewBtn?.setAttribute('aria-pressed', String(noteService.isArchiveMode()));
      this.renderSyncState();
    });
    setInterval(() => this.renderSyncState(), 60000);

    // F1: Global keyboard shortcuts
    document.addEventListener('keydown', (e) => {
      // Only handle when main container is visible (connected)
      if (this.mainContainer.classList.contains('hidden')) return;

      // Don't intercept when typing in dialogs
      if (e.target.closest('.dialog:not(.hidden)')) return;

      // Ctrl+N → New Note
      if (e.ctrlKey && !e.shiftKey && e.key === 'n') {
        e.preventDefault();
        this.handleNewNote();
        return;
      }

      // Ctrl+Shift+N → New Checklist
      if (e.ctrlKey && e.shiftKey && e.key === 'N') {
        e.preventDefault();
        this.handleNewChecklist();
        return;
      }

      // Ctrl+S → Force save current note
      if (e.ctrlKey && e.key === 's') {
        e.preventDefault();
        if (this.noteEditor.currentNote) {
          this.noteEditor.save();
        }
        return;
      }

      // Ctrl+P → Print the open note (instead of the WebView printing the whole app UI)
      if (e.ctrlKey && e.key === 'p') {
        e.preventDefault();
        if (this.noteEditor.currentNote) {
          this.noteEditor.print();
        }
        return;
      }

      // Ctrl+F → Focus search input
      if (e.ctrlKey && e.key === 'f') {
        e.preventDefault();
        document.getElementById('search-input')?.focus();
      }
    });
  }

  _setOnline(online) {
    this.online = online;
    this.renderSyncState();
  }

  /** `error`: Text vom Backend, null nach einem vollständigen Lauf. */
  _syncFinished(error) {
    this.syncState.error = error ?? null;
    if (!error) {
      this.syncState.at = Date.now();
      localStorage.setItem(LAST_SYNC_KEY, String(this.syncState.at));
    }
    this.renderSyncState();
  }

  /** Was gerade gilt, das Wichtigste zuerst: [Symbol, Text in der Fußzeile, Überschrift, Erklärung]. */
  _describeSync() {
    const { busy, error, paused, at } = this.syncState;
    const open = noteService.getNotes().filter(needsDecision).length;
    const last = at ? `Last synced ${ago(at)}.` : 'Not synced yet on this computer.';
    if (!this.online) return ['cloudoff', 'Offline mode', 'Offline mode is on', 'Your notes stay on this computer.'];
    if (busy) return ['sync', 'Syncing…', 'Syncing…', last];
    if (paused) {
      return [
        'cloudwarn',
        'Sync paused',
        'Sync is paused',
        'Your notes are saved on this computer. They sync again once the question about encryption is answered.',
      ];
    }
    if (error) return ['cloudwarn', 'Sync failed', 'The last sync failed', `${error.replace(/\.?$/, '.')} ${last}`];
    if (open > 0) {
      const notes = open === 1 ? '1 note' : `${open} notes`;
      return [
        'cloudwarn',
        `${notes} to check`,
        `${notes} ${open === 1 ? 'needs' : 'need'} a decision`,
        `The others are synced. ${last}`,
      ];
    }
    return ['cloud', at ? `Synced ${ago(at)}` : 'Not synced yet', at ? 'Everything is synced' : 'Not synced yet', last];
  }

  renderSyncState() {
    const [name, label] = this._describeSync();
    if (this._syncIconName !== name) this.syncIcon.innerHTML = icon(name, 20);
    this._syncIconName = name;
    // Nur bei neuem Text anfassen, sonst liest ein Screenreader ihn jedes Mal vor
    if (this.syncLabel.textContent !== label) this.syncLabel.textContent = label;
  }

  showSyncState() {
    const [, , title, text] = this._describeSync();
    const { busy, paused, error } = this.syncState;
    const box = document.createElement('div');
    box.className = 'sync-state';
    box.innerHTML = '<strong></strong><p></p><button type="button" class="btn-primary"></button>';
    box.querySelector('strong').textContent = title;
    box.querySelector('p').textContent = text;
    const button = box.querySelector('button');
    const conflict = !busy && !error && noteService.getNotes().find(needsDecision);
    const [label, run] = !this.online
      ? ['Connect a server', () => this.settingsBtn.click()]
      : conflict
        ? ['Decide now', () => this.notesList.resolve(conflict.id)]
        : ['Sync now', () => this.handleSync()];
    button.textContent = label;
    button.hidden = busy || paused;
    button.addEventListener('click', () => {
      closeMenu();
      run();
    });
    openPop(this.syncBtn, [box], { label: title });
  }

  async checkAutoConnect() {
    let settings = null;
    try {
      settings = await tauri.getSettings();
    } catch (_e) {
      /* defaults below */
    }

    // Follows the offline_mode SETTING, not whether the connection currently succeeds:
    // a momentarily unreachable server is a failed sync, not offline mode.
    const online = !!settings && settings.offline_mode === false;
    this._setOnline(online);

    // Lokale Notizen sofort laden & UI zeigen — muss NICHT auf den Server-Connect warten,
    // local_store ist die sofortige Quelle der Wahrheit (local-first seit v0.9.0).
    await this.handleConnected();

    // Online mode: best-effort connect with saved credentials, als Fire-and-Forget im
    // Hintergrund. Fehlerbehandlung bleibt wie zuvor rein informativ (console.log),
    // kein blockierender Dialog — die UI ist zu diesem Zeitpunkt bereits sichtbar.
    if (online) this._backgroundConnect(settings);
  }

  // Netzwerk-Connect + ggf. Hintergrund-Sync, entkoppelt von der UI-Anzeige (checkAutoConnect
  // wartet NICHT auf dieses Promise). Fehler werden nur geloggt, kein Dialog — ein
  // Verbindungsfehlschlag beim Start bedeutet nur, dass Sync noch nicht live ist; der
  // Sync-Button bleibt sichtbar und ein manueller/periodischer Sync kann es später erneut
  // versuchen.
  async _backgroundConnect(settings) {
    try {
      const credentials = await tauri.getCredentials();
      if (credentials) {
        await tauri.connect(credentials.url, credentials.username, credentials.password, settings.sync_folder || null);
      }
    } catch (error) {
      console.log('Auto-connect failed:', error);
      this._syncFinished(error.message || String(error));
    }
  }

  // Banner from the state the last sync stored, so it also shows after a restart without server.
  async refreshSyncBlocked() {
    let warning = null;
    try {
      warning = this.online ? encryptionWarning(await tauri.e2eeStatus()) : null;
    } catch (_e) {
      /* keep hidden */
    }
    this.syncState.paused = !!warning?.paused;
    this.renderSyncState();
    this.syncBlockedBanner.hidden = !warning;
    if (!warning) return;
    this.syncBlockedTitle.textContent = warning.title;
    this.syncBlockedText.textContent = warning.text;
    this.syncBlockedBtn.hidden = !warning.action;
    this.syncBlockedBtn.textContent = warning.label ?? '';
    this.syncBlockedBtn.className = warning.action === 'unlock' ? 'btn-primary' : 'btn-secondary';
    this.syncBlockedBtn.onclick = () => this.handleEncryption(warning.action);
  }

  /** Button in the banner and in the settings. `action`: see encryptionWarning. */
  async handleEncryption(action) {
    const done = action === 'unlock' ? await this._unlock() : await this._leaveEncryption();
    if (done) await this.handleSync();
    await this.refreshSyncBlocked();
  }

  _unlock() {
    return dialogService.confirmAsync({
      title: 'Unlock sync folder',
      message:
        'Enter the passphrase or the recovery code. Changes made on this computer and on your other devices are merged. If the same note was changed on both sides, you decide.',
      confirmText: 'Unlock',
      secret: 'Passphrase or recovery code',
      submit: (secret) => this._switchEncryption(() => tauri.joinEncryption(secret)),
    });
  }

  async _leaveEncryption() {
    let left;
    try {
      await this._ensureConnected();
      left = await tauri.encryptedNotesLeft();
    } catch (error) {
      await dialogService.error({ title: 'Server not reachable', message: error.message || String(error) });
      return false;
    }
    const warning = left
      ? ' Encrypted notes are still on the server, so the file was probably deleted by mistake. Restore it to keep the encryption.'
      : '';
    return dialogService.confirmAsync({
      title: 'Was encryption turned off on another device?',
      message: `If yes, your notes, folders and images will be stored readable on the server again. If not, cancel and check the server. Syncing then stays paused and nothing on the server is changed.${warning}`,
      confirmText: 'Yes, sync without encryption',
      type: 'danger',
      submit: () => this._switchEncryption(() => tauri.leaveEncryption()),
    });
  }

  // Runs while the dialog is open, so nobody types in the meantime: the open note is saved before
  // and reloaded after, otherwise the editor would write its old text over a merged one.
  async _switchEncryption(run) {
    await this._ensureConnected();
    await this.noteEditor.save();
    if (this.noteEditor.isDirty()) throw new Error('The open note could not be saved. Try again.');
    await run();
    await noteService.reload();
    const open = this.noteEditor.currentNote;
    const note = open && (await noteService.getNote(open.id).catch(() => null));
    if (note && note.updatedAt !== open.updatedAt) this.noteEditor.loadNote(note);
  }

  async handleConnected() {
    this.refreshSyncBlocked();
    // Clear editor and selection state before loading new folder
    this.noteEditor.clear();
    this.notesList.clearSelection();
    noteService.setCurrentFolder(null);

    // Show main container
    this.splash?.classList.add('hidden');
    this.mainContainer.classList.remove('hidden');

    // Load notes and folders in parallel
    if (this.online) noteService.firstSyncPending = true;
    try {
      await noteService.reload();
      if (noteService.notes.length > 0) noteService.firstSyncPending = false;
    } catch (error) {
      noteService.firstSyncPending = false;
      console.error('Failed to load notes:', error);
      await dialogService.error({
        title: 'Load Failed',
        message: 'Failed to load notes from server',
      });
    }
  }

  async handleNewFolder() {
    try {
      if (noteService.getFolders().length === 0) {
        const confirmed = await dialogService.confirm({
          title: 'Compatibility Notice',
          message:
            'Notes moved into folders will not be visible in older versions of the Android app. Folder support requires Android app version 2.7.0 or later.\n\nContinue?',
        });
        if (!confirmed) return;
      }
      const result = await dialogService.promptFolderName({ title: 'New Folder', showLocalOnly: true });
      if (!result) return;
      await noteService.createFolder(result.name, null, result.localOnly);
    } catch (error) {
      console.error('Failed to create folder:', error);
      await dialogService.error({
        title: 'Creation Failed',
        message: 'Failed to create folder',
      });
    }
  }

  /** Neue Notizen landen nie im Papierkorb oder Archiv. */
  _leaveSpecialViews() {
    noteService.setTrashMode(false);
    noteService.setArchiveMode(false);
  }

  async handleNewNote() {
    try {
      const title = await dialogService.prompt({
        title: 'New Note',
        message: 'Title of the new note:',
        placeholder: 'Enter note title',
      });
      if (!title) return;

      this._leaveSpecialViews();
      const note = await noteService.createNote(title, 'TEXT');
      // Place note in the currently viewed folder if inside one
      if (noteService.getCurrentFolder()) {
        note.folderName = noteService.getCurrentFolder();
      }
      await noteService.saveNote(note);
      await this.notesList.selectNote(note.id);
      this.noteEditor.focusContent();
    } catch (error) {
      console.error('Failed to create note:', error);
      await dialogService.error({
        title: 'Creation Failed',
        message: 'Failed to create note',
      });
    }
  }

  async handleNewChecklist() {
    try {
      const title = await dialogService.prompt({
        title: 'New Checklist',
        message: 'Title of the new checklist:',
        placeholder: 'Enter checklist title',
      });
      if (!title) return;

      this._leaveSpecialViews();
      const note = await noteService.createNote(title, 'CHECKLIST');
      if (noteService.getCurrentFolder()) {
        note.folderName = noteService.getCurrentFolder();
      }
      await noteService.saveNote(note);
      await this.notesList.selectNote(note.id);
      this.noteEditor.focusContent();
    } catch (error) {
      console.error('Failed to create checklist:', error);
      await dialogService.error({
        title: 'Creation Failed',
        message: 'Failed to create checklist',
      });
    }
  }

  // Das Ergebnis steht in der Fußzeile. Die offene Notiz und die Liste aktualisiert der Listener für
  // 'notes-synced', den das Backend nach jedem Lauf auslöst.
  async handleSync() {
    this.syncState.busy = true;
    this.renderSyncState();
    try {
      // Online mode but the client was dropped (e.g. server down at startup): reconnect first,
      // so a success really means the server was reached.
      if (this.online) await this._ensureConnected();
      await noteService.sync();
    } catch (error) {
      console.error('Sync failed:', error);
      this._syncFinished(error.message || String(error));
    } finally {
      this.syncState.busy = false;
      this.renderSyncState();
    }
  }

  // Ensure a live WebDAV client before syncing (online mode). Throws on failure so
  // handleSync surfaces it via the error badge instead of a silent local-only no-op.
  async _ensureConnected() {
    if (await tauri.isConnected()) return;
    const creds = await tauri.getCredentials();
    if (!creds) throw new Error('No server credentials saved');
    let syncFolder = null;
    try {
      const s = await tauri.getSettings();
      syncFolder = s.sync_folder || null;
    } catch (_e) {
      /* use default */
    }
    const ok = await tauri.connect(creds.url, creds.username, creds.password, syncFolder);
    if (!ok) throw new Error('Could not reach server');
  }
}

// Initialize app when DOM is ready
window.addEventListener('DOMContentLoaded', () => {
  // Fenster wurde mit visible: false erstellt — jetzt zeigen, wo der Splash schon im DOM ist
  // (kein weißer Frame vor dem ersten Paint mehr).
  fillIcons();
  tauri.showMainWindow();
  new App();
});
