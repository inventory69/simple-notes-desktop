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
import { encryptionWarning, questionText, showEncryption, startError } from './utils/encryption.js';
import { errorText } from './utils/errorText.js';
import { createFolder } from './utils/folderMenu.js';
import { fillIcons, icon } from './utils/icons.js';
import { closeMenu, menuIsOpen, noPageMenu, onMenuKey, openMenu, openPop } from './utils/menu.js';
import { isNarrow } from './utils/narrow.js';
import { ago } from './utils/time.js';

const LAST_SYNC_KEY = 'lastSyncAt';
const LOCAL_FOLDERS_KEY = 'localFoldersChecked';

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
    this.syncBlockedProgress = document.getElementById('sync-blocked-progress');
    this.syncBlockedBtn = document.getElementById('sync-blocked-btn');
    this.localFoldersHint = document.getElementById('local-folders-hint');
    this.settingsBtn = document.getElementById('settings-btn');
    this.noteBackBtn = document.getElementById('note-back-btn');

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
    if (settings) this._applySettings(settings);

    // 'notes-synced' zuerst registrieren (lokale IPC, quasi sofort) — läuft damit
    // garantiert vor dem Hintergrund-Connect weiter unten, der das Event irgendwann
    // emittieren kann.
    listen('notes-synced', async ({ payload: error }) => {
      this._syncFinished(error);
      this.refreshSyncBlocked();
      await noteService.reload();
      await this.noteEditor.refresh();
    });
    listen('save-now', ({ payload: quitting }) => this.saveNow(quitting));
    listen('e2ee-progress', ({ payload }) => this.showMigration(payload));

    // Lokalen Online/Offline-Status prüfen und Haupt-UI SOFORT zeigen — local_store-Reads
    // sind unmittelbar, kein Netzwerk. Der eigentliche Server-Connect (Netzwerk-Roundtrip,
    // bis zu 30s Timeout) läuft dahinter im Hintergrund weiter (siehe reconnect).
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
    this.notesList.onSelect((id) => this.openNote(id));
    // Aktionen in der Liste ändern auch die offene Notiz: vorher sichern, nachher übernehmen
    this.notesList.beforeChange = () =>
      this.noteEditor.flush({ force: this.notesList.selectedIds.has(this.noteEditor.currentNote?.id) });
    this.notesList.afterChange = async () => {
      const { readOnly } = this.noteEditor;
      await this.noteEditor.refresh();
      // In den Papierkorb oder ins Archiv gelegt: schließen, wie über das Menü der Notiz
      if (!readOnly && this.noteEditor.readOnly) this.noteEditor.clear();
    };

    // F6: Notes list selection mode changes
    this.notesList.onSelectionChange((state) => {
      this.batchActionsBar.hidden = !state.selectionMode;
      this.listHeader.hidden = state.selectionMode;
      this.selectionCount.textContent = state.count > 0 ? `${state.count} selected` : 'Select notes';
    });

    // Note editor delete
    this.noteEditor.onClose(() => this.notesList.clearSelection());

    this.settingsDialog.onChange((settings) => this._applySettings(settings));
    this.changelogDialog.onViewAll(() => this.openSettings('news'));
    this.settingsDialog.onEncryptionAction((action) => this.handleEncryption(action));
    this.settingsDialog.onReconnect(async ({ online, switched }) => {
      this.syncState.error = null;
      this._setOnline(online);
      // Anderes Ziel: Die offene Notiz gibt es dort vielleicht nicht. Sonst bleibt alles, wie es ist.
      if (switched) await this.handleConnected();
      else await this.refreshSyncBlocked();
      this.checkLocalFolders();
      if (online) await this.handleSync();
    });

    // Toolbar buttons
    this.newNoteBtn.addEventListener('click', () => this.handleNew('TEXT'));
    this.newChecklistBtn.addEventListener('click', () => this.handleNew('CHECKLIST'));
    this.addBtn.addEventListener('click', () =>
      openMenu(this.addBtn, [
        { icon: 'note', label: 'New note', run: () => this.handleNew('TEXT') },
        { icon: 'boxon', label: 'New checklist', run: () => this.handleNew('CHECKLIST') },
        { icon: 'folder', label: 'New folder', run: () => this.handleNewFolder() },
      ]),
    );
    this.syncBtn.addEventListener('click', () => this.showSyncState());
    this.settingsBtn.addEventListener('click', () => this.openSettings());
    this.noteBackBtn.addEventListener('click', () => this.closeNote());
    window.addEventListener('blur', () => this.windowLeft());
    document.getElementById('local-folders-sync').addEventListener('click', () => this.syncLocalFolders());
    document.getElementById('local-folders-dismiss').addEventListener('click', () => this._localFoldersDone());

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
      this.notesList.colorSelected();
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
      if (!this.localFoldersHint.hidden) this.checkLocalFolders(); // über das Menü eines Ordners geändert
    });
    setInterval(() => {
      this.renderSyncState();
      this.reconnect();
    }, 60000);

    document.addEventListener('keydown', onMenuKey);
    document.addEventListener('contextmenu', noPageMenu);

    // F1: Global keyboard shortcuts
    document.addEventListener('keydown', (e) => {
      // Nicht vor dem ersten Anzeigen, hinter einem Dialog oder während das Ziel wechselt (inert)
      if (this.mainContainer.classList.contains('hidden') || this.mainContainer.inert || dialogService.isOpen) return;

      // Ctrl+N → New Note
      if (e.ctrlKey && !e.shiftKey && e.key === 'n') {
        e.preventDefault();
        this.settingsDialog.hide();
        this.handleNew('TEXT');
        return;
      }

      // Ctrl+Shift+N → New Checklist
      if (e.ctrlKey && e.shiftKey && e.key === 'N') {
        e.preventDefault();
        this.settingsDialog.hide();
        this.handleNew('CHECKLIST');
        return;
      }

      // Ctrl+S → Force save current note
      if (e.ctrlKey && e.key === 's') {
        e.preventDefault();
        this.noteEditor.flush();
        return;
      }

      // Ctrl+P → Print the open note (instead of the WebView printing the whole app UI)
      if (e.ctrlKey && e.key === 'p') {
        e.preventDefault();
        if (this.noteEditor.currentNote && !this.settingsDialog.isOpen) {
          this.noteEditor.print();
        }
        return;
      }

      // Ctrl+F → Focus search input
      if (e.ctrlKey && e.key === 'f') {
        e.preventDefault();
        this.settingsDialog.hide();
        this.focusSearch();
        return;
      }

      // Escape im schmalen Fenster: erst aus dem Text, dann zurück zur Liste. Was der Texteditor selbst
      // braucht (Vorschläge schließen), hat er schon verhindert.
      if (e.key !== 'Escape' || e.defaultPrevented || !isNarrow() || !this.noteEditor.currentNote) return;
      if (menuIsOpen() || document.querySelector('dialog[open]')) return;
      if (e.target.matches?.('textarea, [contenteditable="true"]')) e.target.blur();
      else this.closeNote();
    });
  }

  _applySettings(settings) {
    this.noteEditor.setAutosave(settings.autosave);
    this.noteEditor.setDefaultOpenMode(settings.default_open_mode);
    this.noteEditor.setImageCompressionMode(settings.image_compression_mode);
    this.noteEditor.setDefaultImageSizePercent(settings.default_image_size_percent);
  }

  openSettings(section) {
    this.noteEditor.flush(); // ein Wechsel des Servers leert den Editor
    return this.settingsDialog.show(section);
  }

  _setOnline(online) {
    this.online = online;
    this.renderSyncState();
  }

  /** `error`: Text vom Backend, null nach einem vollständigen Lauf. */
  _syncFinished(error) {
    this.syncState.busy = false;
    this.syncState.error = error ?? null;
    if (!error) {
      this.syncState.at = Date.now();
      localStorage.setItem(LAST_SYNC_KEY, String(this.syncState.at));
    }
    if (noteService.firstSyncPending) {
      noteService.firstSyncPending = false;
      noteService.notify(); // sonst steht in der leeren Liste weiter „Syncing…"
    }
    this._renderEncryption();
    this.settingsDialog.refresh(this.syncState.error);
  }

  /** Was gerade gilt, das Wichtigste zuerst: [Symbol, Text in der Fußzeile, Überschrift, Erklärung]. */
  _describeSync() {
    const { busy, error, paused, at } = this.syncState;
    const open = noteService.getNotes().filter(needsDecision).length;
    const last = at ? `Last synced ${ago(at)}.` : 'Not synced yet on this computer.';
    if (!this.online) return ['cloudoff', 'Offline mode', 'Offline mode is on', 'Your notes stay on this computer.'];
    if (this.migration) {
      const { progress, short, title: heading, text } = this.migration;
      return [progress ? 'sync' : 'cloudwarn', short, heading, progress ? `${progress}. ${text}` : text];
    }
    if (busy) return ['sync', 'Syncing…', 'Syncing…', last];
    if (paused) {
      return [
        'cloudwarn',
        'Sync paused',
        'Sync is paused',
        'Your notes are saved on this computer. They sync again once the question about encryption is answered.',
      ];
    }
    if (error) return ['cloudwarn', 'Sync failed', 'The last sync failed', `${errorText(error)} ${last}`];
    if (open > 0) {
      const notes = open === 1 ? '1 note' : `${open} notes`;
      return [
        'cloudwarn',
        `${notes} to check`,
        `${notes} ${open === 1 ? 'needs' : 'need'} a decision`,
        `The others are synced. ${last}`,
      ];
    }
    const local = this._localFolders().length;
    const text = local ? `${last} ${local === 1 ? '1 folder stays' : `${local} folders stay`} on this computer.` : last;
    return ['cloud', at ? `Synced ${ago(at)}` : 'Not synced yet', at ? 'Everything is synced' : 'Not synced yet', text];
  }

  renderSyncState() {
    const [name, label, title, text] = this._describeSync();
    if (this._syncIconName !== name) this.syncIcon.innerHTML = icon(name, 20);
    this._syncIconName = name;
    // Nur bei neuem Text anfassen, sonst liest ein Screenreader ihn jedes Mal vor. Den Zähler liest er nie.
    this.syncLabel.setAttribute('aria-live', this.migration?.total ? 'off' : 'polite');
    if (this.syncLabel.textContent !== label) this.syncLabel.textContent = label;
    if (this.migration && this._syncBox?.isConnected) this._fillSyncBox(title, text);
  }

  _fillSyncBox(title, text) {
    this._syncBox.querySelector('strong').textContent = title;
    this._syncBox.querySelector('p').textContent = text;
  }

  showSyncState() {
    const [, , title, text] = this._describeSync();
    const { busy, paused, error } = this.syncState;
    const box = document.createElement('div');
    box.className = 'sync-state';
    box.innerHTML = '<strong></strong><p></p><button type="button" class="btn-primary"></button>';
    this._syncBox = box;
    this._fillSyncBox(title, text);
    const button = box.querySelector('button');
    const conflict = !busy && !error && noteService.getNotes().find(needsDecision);
    const [label, run] = !this.online
      ? ['Connect a server', () => this.openSettings('connection')]
      : this.migration
        ? ['Open settings', () => this.openSettings('connection')]
        : conflict
          ? ['Decide now', () => this._showNote(conflict.id)]
          : ['Sync now', () => this.handleSync()];
    button.textContent = label;
    button.hidden = !this.migration && (busy || paused);
    button.addEventListener('click', () => {
      closeMenu();
      run();
    });
    openPop(this.syncBtn, [box], { label: title });
  }

  _showNote(id) {
    this.settingsDialog.hide();
    this.notesList.selectNote(id);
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
    noteService.firstSyncPending = online;

    // Lokale Notizen sofort laden & UI zeigen — muss NICHT auf den Server-Connect warten,
    // local_store ist die sofortige Quelle der Wahrheit (local-first seit v0.9.0).
    await this.handleConnected();

    // Nicht awaiten, die UI ist schon sichtbar. Fehler stehen in der Fußzeile.
    this.reconnect();
  }

  /**
   * Ohne Verbindung synchronisiert das Backend im Hintergrund nicht. Läuft beim Start und dann jede Minute,
   * falls der Server da noch nicht erreichbar war (Autostart vor dem WLAN).
   */
  async reconnect() {
    // Während in den Einstellungen verbunden wird, sind die gespeicherten Daten vielleicht erst halb die neuen
    if (!this.online || this.syncState.busy || this.settingsDialog.connecting) return;
    try {
      await this._ensureConnected();
    } catch (error) {
      console.log('Not connected:', error);
      // Inzwischen von anderer Stelle verbunden: dann gilt deren Ergebnis
      if (this.online && !(await tauri.isConnected())) this._syncFinished(error.message || String(error));
    }
  }

  // Banner from the state the last sync stored, so it also shows after a restart without server.
  async refreshSyncBlocked() {
    try {
      this._encryption = this.online ? await tauri.e2eeStatus() : null;
    } catch (_e) {
      this._encryption = null; // keep hidden
    }
    this._renderEncryption();
  }

  /** Stand beim Ein- und Ausschalten der Verschlüsselung, für jede Datei einmal. `null`: Es ist vorbei. */
  showMigration(migration) {
    // Solange der Dialog noch wartet, sähe es dahinter schon angefangen oder angehalten aus
    if (this._starting) return;
    // Beim Einschalten galt der Fehler dem letzten Versuch. Beim Ausschalten kommt er immer vom Sync selbst.
    const { off } = migration ?? this._encryption?.migration ?? {};
    if (!off && (!migration || migration.running)) this.syncState.error = null;
    if (!migration) {
      this.settingsDialog.refresh();
      this.refreshSyncBlocked();
      return;
    }
    this._encryption = { ...this._encryption, migration };
    this._renderEncryption();
    this.settingsDialog.showMigration(migration);
  }

  _renderEncryption() {
    const warning = this.online && this._encryption ? encryptionWarning(this._encryption, this.syncState.error) : null;
    // Nach einem Halt beim Ausschalten läuft der normale Sync weiter, den zeigt die Fußzeile
    const { migration } = this._encryption ?? {};
    this.migration = migration && (migration.running || !migration.off) ? warning : null;
    this.syncState.paused = !!warning?.paused;
    this.renderSyncState();
    this.syncBlockedBanner.hidden = !warning;
    if (!warning) return;
    const view = {
      title: this.syncBlockedTitle,
      text: this.syncBlockedText,
      progress: this.syncBlockedProgress,
      button: this.syncBlockedBtn,
    };
    showEncryption(view, warning, (action) => this.handleEncryption(action));
  }

  /**
   * Bis v0.17.0 konnte ein Ordner von selbst auf „nur auf diesem Gerät" springen: beim Start im Offline-Modus
   * und beim ersten Verbinden. Ob es Absicht war, weiß nur der Nutzer, darum einmal fragen. Erst sinnvoll mit
   * einem Server. Ohne solche Ordner ist die Frage erledigt: neue bleiben nur noch auf Wunsch hier.
   */
  checkLocalFolders() {
    if (localStorage.getItem(LOCAL_FOLDERS_KEY)) return;
    const names = this._localFolders();
    if (names.length === 0) {
      this._localFoldersDone();
      return;
    }
    const one = names.length === 1;
    const listed = names.slice(0, 3).map((name) => `“${name}”`);
    if (names.length > 3) listed.push(`${names.length - 3} more`);
    const last = listed.pop();
    document.getElementById('local-folders-title').textContent = one
      ? '1 folder is not synced'
      : `${names.length} folders are not synced`;
    document.getElementById('local-folders-text').textContent =
      `${listed.length ? `${listed.join(', ')} and ` : ''}${last} ${one ? 'stays' : 'stay'} on this computer. ` +
      'Earlier versions could switch this on by mistake. You can also change it in the menu of a folder.';
    document.getElementById('local-folders-sync').textContent = one ? 'Sync this folder' : 'Sync all of them';
    this.localFoldersHint.hidden = !this.online;
  }

  _localFolders() {
    return noteService
      .getFolders()
      .filter((folder) => folder.localOnly)
      .map((folder) => folder.name);
  }

  _localFoldersDone() {
    localStorage.setItem(LOCAL_FOLDERS_KEY, '1');
    this.localFoldersHint.hidden = true;
  }

  async syncLocalFolders() {
    this.localFoldersHint.hidden = true;
    try {
      for (const name of this._localFolders()) await noteService.setFolderLocalOnly(name, false);
      this._localFoldersDone();
      await this.handleSync();
    } catch (error) {
      console.error('Failed to sync folders:', error);
      await dialogService.error({ title: 'Folder not changed', message: error.message || String(error) });
      this.checkLocalFolders();
    }
  }

  /** Button in the banner and in the settings. `action`: see describeEncryption. */
  async handleEncryption(action) {
    const { migration } = this._encryption ?? {};
    if (action === 'turn_on') {
      await this._turnOnEncryption();
    } else if (action === 'turn_off') {
      await this._turnOffEncryption();
    } else if (action === 'retry_off') {
      await this._retryTurningOff();
    } else if (action === 'cancel' && migration?.off) {
      await tauri.cancelEncryption(); // ohne Rückfrage, dabei geht nichts verloren
    } else if (action === 'continue') {
      await this._continueEncryption();
    } else if (action === 'replace') {
      const question = questionText({ ask: 'replace_leftover', text: migration.error });
      if (await dialogService.confirm(question)) {
        await this._continueEncryption(() => tauri.continueEncryption(true));
      }
    } else {
      const run = { unlock: '_unlock', leave: '_leaveEncryption', cancel: '_cancelEncryption' }[action];
      if (await this[run]()) await this.handleSync();
    }
    await this.refreshSyncBlocked();
  }

  /** Vor dem Ein- und Ausschalten: kein offener Konflikt, und der Server antwortet. Sonst sagt ein Dialog, was fehlt. */
  async _readyTo(what) {
    const conflicts = noteService.getNotes().filter((note) => note.syncStatus === 'CONFLICT');
    if (conflicts.length === 0) return this._reachServer();
    const notes = conflicts.length === 1 ? '1 note was' : `${conflicts.length} notes were`;
    const show = await dialogService.confirm({
      title: 'Resolve the conflicts first',
      message: `${notes} changed on two devices. Decide which version to keep, then ${what}.`,
      confirmText: 'Show note',
    });
    if (show) this._showNote(conflicts[0].id);
    return false;
  }

  /** Bis zur letzten Antwort ist nichts passiert. Danach kopiert das Backend im Hintergrund. */
  async _turnOnEncryption() {
    if (!(await this._readyTo('turn on encryption'))) return;

    const secrets = await dialogService.newPassphrase(async (passphrase) => ({
      passphrase,
      code: await tauri.createRecoveryCode(),
    }));
    if (!secrets) return;
    const start = async (confirmed) => {
      this._starting = true;
      try {
        return await tauri.startEncryption(secrets.passphrase, secrets.code, confirmed);
      } catch (error) {
        // Ein anderes Gerät war schneller: Der Sync merkt sich die Sperre, dann gibt es „Unlock"
        if (String(error).startsWith('Sync paused')) this.handleSync();
        throw new Error(startError(error));
      } finally {
        this._starting = false;
      }
    };
    let answer;
    do {
      if (!(await dialogService.showRecoveryCode(secrets.code))) return;
      answer = await dialogService.typeRecoveryCode(secrets.code, () => start({}));
    } while (answer === 'back');
    await this._answerQuestions(answer, start);
  }

  /** Der Dialog wartet auf Sync und Prüfung. Danach schreibt das Backend im Hintergrund alles zurück. */
  async _turnOffEncryption() {
    if (!(await this._readyTo('turn off encryption'))) return;
    await dialogService.confirmAsync({
      title: 'Turn off encryption?',
      message: [
        'Your notes, folders and images will be stored readable on the server again. The encrypted copy is deleted once everything is written and checked.',
        'Your other devices stop syncing until you confirm there that encryption was turned off. The passphrase and the recovery code no longer apply.',
        'If this is interrupted, encryption stays on. Readable files written so far stay on the server.',
      ].join('\n\n'),
      confirmText: 'Turn off',
      danger: true,
      submit: async () => {
        this._starting = true;
        try {
          await tauri.turnOffEncryption();
        } catch (error) {
          throw new Error(startError(error));
        } finally {
          this._starting = false;
        }
      },
    });
  }

  /** „Try again" nach einem Halt. Woran es diesmal liegt, steht danach im Stand vom Backend. */
  async _retryTurningOff() {
    if (!(await this._readyTo('turn off encryption'))) return;
    this.showMigration({ ...this._encryption.migration, running: true, phase: 'SOURCE', error: null });
    try {
      await tauri.turnOffEncryption();
    } catch (error) {
      console.error('Encryption is still on:', error);
    }
  }

  async _cancelEncryption() {
    const cancel = 'Keep going';
    const answer = await dialogService.confirmAsync({
      title: 'Cancel encryption?',
      message:
        'The unfinished encrypted copy is deleted from the server. Your notes stay on this computer and readable on the server. The passphrase and the recovery code no longer apply.',
      confirmText: 'Cancel encryption',
      danger: true,
      cancel,
      submit: () => tauri.cancelEncryption({}),
    });
    return this._answerQuestions(answer, tauri.cancelEncryption, cancel);
  }

  /**
   * Fragt, bis das Backend nichts mehr wissen will. Nach jedem Ja derselbe Befehl mit allen Antworten.
   * @returns {Promise<boolean>} false: abgebrochen
   */
  async _answerQuestions(answer, run, cancel) {
    let confirmed = {};
    let question = answer;
    while (question.ask) {
      const { sync_folder } = await tauri.getSettings();
      confirmed = { ...confirmed, [question.ask]: true };
      question = await dialogService.confirmAsync({
        ...questionText(question, sync_folder || 'notes'),
        cancel,
        submit: () => run(confirmed),
      });
    }
    return question;
  }

  /** `run` endet erst mit dem Auftrag. Dass etwas passiert, soll gleich zu sehen sein. */
  async _continueEncryption(run) {
    const { migration } = this._encryption ?? {};
    if (migration) this.showMigration({ ...migration, running: true, done: 0, total: 0, error: null, ask: null });
    await this.handleSync(run);
  }

  async _reachServer() {
    try {
      await this._ensureConnected();
      return true;
    } catch (error) {
      await dialogService.error({ title: 'Server not reachable', message: error.message || String(error) });
      return false;
    }
  }

  _unlock() {
    return dialogService.confirmAsync({
      title: 'Unlock sync folder',
      message:
        'Changes made on this computer and on your other devices are merged. If the same note was changed on both sides, you decide.',
      confirmText: 'Unlock',
      secret: true,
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
      title: 'Was encryption turned off?',
      message: `If yes, your notes, folders and images will be stored readable on the server again. If not, cancel and check the server. Syncing then stays paused and nothing on the server is changed.${warning}`,
      confirmText: 'Sync without encryption',
      danger: true,
      submit: () => this._switchEncryption(() => tauri.leaveEncryption()),
    });
  }

  // Runs while the dialog is open, so nobody types in the meantime: the open note is saved before
  // and reloaded after, otherwise the editor would write its old text over a merged one.
  async _switchEncryption(run) {
    await this._ensureConnected();
    if (!(await this.noteEditor.flush())) throw new Error('The open note could not be saved. Try again.');
    await run();
    await noteService.reload();
    await this.noteEditor.refresh();
  }

  async handleConnected() {
    this.refreshSyncBlocked();
    // Clear editor and selection state before loading new folder
    this.noteEditor.clear();
    noteService.setCurrentFolder(null);

    // Show main container
    this.splash?.classList.add('hidden');
    this.mainContainer.classList.remove('hidden');

    try {
      await noteService.reload();
      this.checkLocalFolders();
    } catch (error) {
      noteService.firstSyncPending = false;
      console.error('Failed to load notes:', error);
      await dialogService.error({ title: 'Notes not loaded', message: error.message || String(error) });
    }
  }

  async handleNewFolder() {
    try {
      if (noteService.getFolders().length === 0) {
        const confirmed = await dialogService.confirm({
          title: 'Do you use the Android app?',
          message: 'Notes in folders only show up there from version 2.7.0 on.',
          confirmText: 'Continue',
        });
        if (!confirmed) return;
      }
      await createFolder();
    } catch (error) {
      console.error('Failed to create folder:', error);
      await dialogService.error({ title: 'Folder not created', message: error.message || String(error) });
    }
  }

  /** Öffnet eine Notiz aus der Liste. false: die offene ließ sich nicht speichern und bleibt stehen. */
  async openNote(id) {
    const { currentNote, readOnly } = this.noteEditor;
    // Schon offen: neu geladen ginge der noch nicht gespeicherte Text verloren
    if (currentNote?.id === id && !readOnly) return true;
    const note = await noteService.getNote(id);
    // Erst jetzt, direkt vor dem Laden: auch was beim Lesen getippt wurde, ist gesichert
    if (!(await this.noteEditor.flush())) return false;
    // Inzwischen eine andere angeklickt
    if (this.notesList.selectedId !== id) return true;
    this.noteEditor.loadNote(note);
    this.noteBackBtn.focus(); // nur im schmalen Fenster zu sehen, dort ist die Karte mit dem Fokus jetzt weg
    return true;
  }

  /** Die App endet gleich: das Backend wartet auf die Antwort. `quitting` ist false bei einem Update. */
  async saveNow(quitting) {
    const saved = await this.noteEditor.flush();
    await tauri.noteSaved(saved);
    if (saved || !quitting || dialogService.isOpen) return;
    const anyway = await dialogService.confirm({
      title: 'This note could not be saved',
      message: 'If you quit now, your latest changes are lost.',
      confirmText: 'Quit anyway',
      danger: true,
    });
    if (anyway) await tauri.quit();
  }

  /** Fokus weg, etwa an das Startmenü: Windows beendet die App beim Abmelden, ohne dass sie noch speichern kann. */
  windowLeft() {
    if (this.noteEditor.autosave) this.noteEditor.flush();
  }

  /** Schmales Fenster: von der Notiz zurück zur Liste. */
  async closeNote() {
    const { id } = this.noteEditor.currentNote;
    if (!(await this.noteEditor.close())) return;
    // Eine leere neue Notiz gibt es danach nicht mehr
    if (!this.notesList.focusNote(id)) this.addBtn.focus();
  }

  async focusSearch() {
    // Im schmalen Fenster liegt die Notiz vor der Suche
    if (isNarrow() && !(await this.noteEditor.close())) return;
    document.getElementById('search-input').focus();
  }

  /** Neue Notizen landen nie im Papierkorb oder Archiv. Gespeichert wird erst, was einen Inhalt hat. */
  async handleNew(type) {
    try {
      if (!(await this.noteEditor.flush())) return;
      noteService.setTrashMode(false);
      noteService.setArchiveMode(false);
      this.notesList.clearSearch();
      const note = await noteService.createNote('', type);
      await this.notesList.selectNote(note.id);
      this.noteEditor.focusTitle();
    } catch (error) {
      console.error('Failed to create note:', error);
      await dialogService.error({ title: 'Note not created', message: error.message || String(error) });
    }
  }

  // Das Ergebnis steht in der Fußzeile. Die offene Notiz und die Liste aktualisiert der Listener für
  // 'notes-synced', den das Backend nach jedem Lauf auslöst.
  async handleSync(run = () => noteService.sync()) {
    this.syncState.busy = true;
    this.renderSyncState();
    try {
      // Online mode but the client was dropped (e.g. server down at startup): reconnect first,
      // so a success really means the server was reached.
      if (this.online) await this._ensureConnected();
      const outcome = await run();
      // Es läuft schon einer. Fertig ist er mit 'notes-synced', und das kann auch schon da gewesen sein.
      if (outcome === 'busy') return;
      if (outcome === 'offline' && this.online) throw new Error('Not connected to server');
      this.syncState.busy = false;
      this.renderSyncState();
    } catch (error) {
      console.error('Sync failed:', error);
      this._syncFinished(error.message || String(error));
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
