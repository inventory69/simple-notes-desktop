import { openUrl } from '@tauri-apps/plugin-opener';
import { dialogService } from '../services/DialogService.js';
import noteService from '../services/noteService.js';
import * as tauri from '../services/tauri.js';
import { describeEncryption, showEncryption } from '../utils/encryption.js';
import { errorText, redirectHint } from '../utils/errorText.js';
import { menuIsOpen } from '../utils/menu.js';
import { isNarrow } from '../utils/narrow.js';
import { NOTE_COLORS, tint } from '../utils/noteColors.js';
import { MODE_BY_ID, THEME_IDS, THEMES } from '../utils/themes.js';
import { ago } from '../utils/time.js';
import { changelogHtml } from './ChangelogDialog.js';

const FONT_SCALE = { system: 1, small: 0.85, normal: 1, large: 1.15, xlarge: 1.3 };

const COMPRESSION_HINTS = {
  compressed: 'WebP, at most 1920 px wide. Removes the location from photos.',
  lossless: 'WebP without loss of quality, at most 1920 px wide. Larger files. Removes the location from photos.',
  original: 'Keeps the file as it is. Largest files. Photos keep their location.',
};

const APPLY_HINT = 'Changes apply once the server answers';

const ACTIVITY_OP_LABELS = {
  CREATE: 'Created',
  EDIT: 'Edited',
  TRASH: 'Trashed',
  RESTORE: 'Restored',
  PURGE: 'Purged',
  UPLOAD: 'Uploaded',
  DOWNLOAD: 'Downloaded',
  CONFLICT: 'Conflict detected',
  FOLDER_DELETE: 'Folder deleted',
  SYNC_OK: 'Sync completed',
  SYNC_FAIL: 'Sync failed',
  DELETION_SKIPPED: 'Deletion detection skipped',
  SYNC_BLOCKED: 'Sync paused',
  SYNC_UNBLOCKED: 'Sync resumed',
  DECRYPT_FAIL: "Couldn't decrypt",
  ENCRYPTION_ON: 'Encryption turned on',
  ENCRYPTION_OFF: 'Encryption turned off',
};

const NO_TARGET = { url: '', username: '', password: '', folder: 'notes' };
const targetArgs = ({ url, username, password, folder }) => [url, username, password, folder];
const withoutSlash = (url) => url.replace(/\/+$/, '');

/** Welche Themes „System" zeigt: [dunkel, hell]. */
const systemThemes = () =>
  document.documentElement.dataset.desktop === 'kde' ? ['breeze-dark', 'breeze-light'] : ['dark', 'light'];

/**
 * Einstellungen im Fenster: Kategorien in der Seitenleiste, die Seite an der Stelle der Notiz.
 *
 * Alles mit `data-setting` in index.html gilt sofort. Server, Ordner und Offline-Modus gehören nicht
 * dazu: Sie werden nur in `_connect` und `_toggleOffline` gespeichert, und dort nur sie.
 */
export class SettingsDialog {
  constructor() {
    this.root = document.getElementById('main-container');
    this.nav = document.getElementById('settings-nav');
    this.page = document.getElementById('settings');
    this.pageBackBtn = document.getElementById('settings-page-back-btn');
    this.themeGrid = document.getElementById('theme-grid');
    this.compressionHint = document.getElementById('image-compression-hint');
    this.markdownFolder = document.getElementById('markdown-folder');
    this.deviceId = document.getElementById('device-id');
    this.appVersionEl = document.getElementById('app-version');

    this.connectionForm = document.getElementById('connection-form');
    this.connectionFields = document.getElementById('connection-fields');
    this.offlineCheckbox = document.getElementById('offline-mode-checkbox');
    this.serverUrlInput = document.getElementById('settings-server-url');
    this.serverUsernameInput = document.getElementById('settings-username');
    this.serverPasswordInput = document.getElementById('settings-password');
    this.syncFolderInput = document.getElementById('sync-folder-input');
    this.connectionStatus = document.getElementById('connection-status');
    this.connectionHint = document.getElementById('connection-hint');
    this.connectBtn = document.getElementById('connect-btn');

    this.encryptionGroup = document.getElementById('encryption-group');
    this.encryptionState = document.getElementById('encryption-state');
    this.encryptionView = {
      text: document.getElementById('encryption-text'),
      progress: document.getElementById('encryption-progress'),
      button: document.getElementById('encryption-btn'),
      cancel: document.getElementById('encryption-cancel-btn'),
    };

    this.activityLogList = document.getElementById('activity-log-list');
    this.activityLogEmpty = document.getElementById('activity-log-empty');
    this.activityLogClearBtn = document.getElementById('activity-log-clear-btn');
    this.changelog = document.getElementById('changelog');

    this.updatesSection = document.getElementById('updates-section');
    this.checkUpdatesBtn = document.getElementById('check-updates-btn');
    this.installUpdateBtn = document.getElementById('install-update-btn');
    this.updateStatus = document.getElementById('update-status');
    this.updateHint = document.getElementById('update-hint');

    this.onChangeCallback = null;
    this.onReconnectCallback = null;
    this.onEncryptionActionCallback = null;

    this._section = 'appearance';
    this._stored = NO_TARGET; // das gespeicherte Ziel, nie das getippte
    this._offline = true;
    this._syncError = null;
    this._encryption = null; // zuletzt gelesen, siehe `e2eeStatus`
    this.connecting = false;
    this._problem = null; // was dem Verbinden im Weg steht, bis zur nächsten Eingabe: [Überschrift, Text]
    this._saving = Promise.resolve();
    this._pendingUpdateVersion = null;
    this._currentTheme = null;
    this._mql = window.matchMedia('(prefers-color-scheme: dark)');

    this.init();
  }

  init() {
    this._mql.addEventListener('change', () => {
      if (this._currentTheme === 'system') this.applyTheme('system');
    });
    document.getElementById('settings-back-btn').addEventListener('click', () => this.hide());
    this.nav.addEventListener('click', (e) => {
      const item = e.target.closest('[data-section]');
      if (item) this._openPage(item.dataset.section);
    });
    this.pageBackBtn.addEventListener('click', () => this._closePage());

    this.page.addEventListener('click', (e) => {
      const choice = e.target.closest('[data-setting] [data-value]');
      if (choice?.matches('button')) this._set(choice.parentElement.dataset.setting, choice.dataset.value);
      const link = e.target.closest('a[href]');
      if (!link) return;
      e.preventDefault(); // sonst lädt die WebView die Seite anstelle der App
      openUrl(link.href).catch((error) => console.error('Failed to open link:', error));
    });
    this.page.addEventListener('change', ({ target }) => {
      if (!target.dataset.setting) return;
      this._set(target.dataset.setting, target.type === 'checkbox' ? target.checked : target.value);
    });

    this.connectionForm.addEventListener('submit', (e) => {
      e.preventDefault();
      this._connect();
    });
    this.connectionForm.addEventListener('input', (e) => {
      if (e.target === this.offlineCheckbox) return;
      this._problem = null;
      this._refreshState();
    });
    this.offlineCheckbox.addEventListener('change', () => this._toggleOffline());
    // Wie in Android und webdav.rs: nur Buchstaben, Ziffern, Bindestrich und Unterstrich
    this.syncFolderInput.addEventListener('input', () => {
      const clean = this.syncFolderInput.value.replace(/[^a-zA-Z0-9_-]/g, '').slice(0, 50);
      if (clean !== this.syncFolderInput.value) this.syncFolderInput.value = clean;
    });

    this.activityLogClearBtn.addEventListener('click', () => this._clearActivityLog());
    this.checkUpdatesBtn.addEventListener('click', () => this._checkUpdates());
    this.installUpdateBtn.addEventListener('click', () => this._installUpdate());

    // Escape geht einen Schritt zurück: erst aus dem Textfeld, im schmalen Fenster dann von der Seite zu den
    // Kategorien, zuletzt aus den Einstellungen. Vor allen anderen, sonst täte die Liste dahinter dasselbe
    // noch einmal.
    document.addEventListener(
      'keydown',
      (e) => {
        if (e.key !== 'Escape' || !this.isOpen || menuIsOpen() || document.querySelector('dialog[open]')) return;
        e.stopPropagation();
        if (e.target.matches?.('input:not([type="checkbox"])')) e.target.blur();
        else if (isNarrow() && this.root.classList.contains('show-page')) this._closePage();
        else this.hide();
      },
      true,
    );

    tauri
      .getPlatform()
      .then((platform) => {
        this.updatesSection.hidden = platform !== 'windows';
      })
      .catch((error) => console.error('Failed to detect platform:', error));
    tauri
      .getAppVersion()
      .then((version) => {
        this.appVersionEl.textContent = version;
      })
      .catch((error) => console.error('Failed to load app version:', error));
  }

  // ── Öffnen und schließen ───────────────────────────────────────────────────

  get isOpen() {
    return this.root.classList.contains('show-settings');
  }

  /** `section` öffnet gleich diese Seite, im schmalen Fenster stehen sonst erst die Kategorien da. */
  async show(section) {
    if (!this.isOpen) {
      try {
        const [settings, creds, deviceId] = await Promise.all([
          tauri.getSettings(),
          tauri.getCredentials(),
          tauri.getDeviceId(),
        ]);
        this._renderThemes();
        this._fill(settings);
        this.deviceId.textContent = deviceId;
        this._stored = { ...NO_TARGET, ...creds, folder: settings.sync_folder || 'notes' };
        this._offline = settings.offline_mode !== false;
        this._fillTarget();
      } catch (error) {
        console.error('Failed to load settings:', error);
        await dialogService.error({ title: 'Settings not loaded', message: error.message || String(error) });
        return;
      }
      this._showUpdate();
      this._refreshState();
      this._refreshEncryption();
      this.root.classList.add('show-settings');
    }
    this._showSection(section ?? this._section);
    this._closePage();
    if (section) this._openPage(section);
  }

  // Im breiten Fenster ist beides zu sehen: `show-page` ändert dort nichts, und der Fokus bleibt auf der
  // Kategorie, weil der Zurück-Knopf der Seite nicht angezeigt wird.
  _openPage(section) {
    this._showSection(section);
    this.root.classList.add('show-page');
    this.pageBackBtn.focus();
  }

  _closePage() {
    this.root.classList.remove('show-page');
    this.nav.querySelector('[aria-current]').focus();
  }

  hide() {
    if (!this.isOpen || this.root.inert) return;
    this.root.classList.remove('show-settings');
    document.getElementById('settings-btn').focus();
  }

  _showSection(section) {
    this._section = section;
    for (const item of this.nav.querySelectorAll('[data-section]')) {
      if (item.dataset.section === section) item.setAttribute('aria-current', 'page');
      else item.removeAttribute('aria-current');
    }
    for (const page of this.page.querySelectorAll('.settings-page')) page.hidden = page.dataset.section !== section;
    this.page.scrollTop = 0;
    if (section === 'activity') this._loadActivityLog();
    if (section === 'news' && !this.changelog.hasChildNodes()) this.changelog.innerHTML = changelogHtml();
  }

  /** Nach jedem Sync: Verbindung, Verschlüsselung und Protokoll können sich geändert haben. */
  refresh(syncError = null) {
    this._syncError = syncError;
    if (!this.isOpen) return;
    this._refreshState();
    this._refreshEncryption();
    if (this._section === 'activity') this._loadActivityLog();
  }

  // ── Was sofort gilt ────────────────────────────────────────────────────────

  _fill(settings) {
    for (const control of this.page.querySelectorAll('[data-setting]')) {
      this._mark(control, settings[control.dataset.setting]);
    }
    this.compressionHint.textContent = COMPRESSION_HINTS[settings.image_compression_mode];
    this.markdownFolder.textContent = `${settings.sync_folder || 'notes'}-md`;
  }

  _mark(control, value) {
    if (control.type === 'checkbox') control.checked = !!value;
    else if (control.matches('select')) control.value = value;
    else {
      // „system" war einmal eine eigene Schriftgröße, gleich groß wie „normal"
      const chosen = control.dataset.setting === 'font_size' && value === 'system' ? 'normal' : String(value);
      for (const button of control.querySelectorAll('[data-value]')) {
        button.setAttribute('aria-pressed', String(button.dataset.value === chosen));
      }
    }
  }

  /**
   * Speichert nur `patch`. Ausgangspunkt ist immer der gespeicherte Stand, nie das Formular: Was bei der
   * Verbindung erst getippt ist, kommt so nicht mit. Nacheinander, sonst überschriebe eine die andere.
   */
  _save(patch) {
    const run = async () => tauri.saveSettings({ ...(await tauri.getSettings()), ...patch });
    this._saving = this._saving.then(run, run);
    return this._saving;
  }

  async _set(key, choice) {
    const value = key === 'default_image_size_percent' ? Number(choice) : choice;
    if (key === 'theme') this.applyTheme(value);
    if (key === 'font_size') this.applyFontSize(value);
    if (key === 'image_compression_mode') this.compressionHint.textContent = COMPRESSION_HINTS[value];
    this._mark(this.page.querySelector(`[data-setting="${key}"]`), value);
    try {
      await this._save({ [key]: value });
    } catch (error) {
      console.error('Failed to save settings:', error);
      // Im Speicher des Backends steht der neue Wert trotzdem
      await dialogService.error({
        title: 'Setting not saved',
        message: `${errorText(error)} The change applies until you close the app.`,
      });
    }
    try {
      if (key === 'minimize_to_tray') await tauri.updateTraySetting(value);
      // Nachholen, was es schon gibt: sonst bekämen nur künftig geänderte Notizen eine Datei
      if (key === 'markdown_export' && value) await tauri.backfillMarkdown();
      this.onChangeCallback?.(await tauri.getSettings());
    } catch (error) {
      console.error(`Failed to apply ${key}:`, error);
      await dialogService.error({ message: error.message || String(error) });
    }
  }

  // ── Verbindung: gilt erst mit „Connect" ────────────────────────────────────

  _typedTarget() {
    return {
      url: withoutSlash(this.serverUrlInput.value.trim()),
      username: this.serverUsernameInput.value.trim(),
      password: this.serverPasswordInput.value,
      folder: this.syncFolderInput.value.trim() || 'notes',
    };
  }

  _fillTarget() {
    this.serverUrlInput.value = this._stored.url;
    this.serverUsernameInput.value = this._stored.username;
    this.serverPasswordInput.value = this._stored.password;
    this.syncFolderInput.value = this._stored.folder;
    this.offlineCheckbox.checked = this._offline;
    this.markdownFolder.textContent = `${this._stored.folder}-md`;
    this._problem = null;
  }

  _showState(title, hint = '') {
    this.connectionStatus.textContent = title;
    this.connectionHint.textContent = hint;
  }

  async _refreshState() {
    if (this.connecting) return;
    if (this._problem) return this._showState(...this._problem);
    const typed = targetArgs(this._typedTarget());
    const stored = targetArgs({ ...this._stored, url: withoutSlash(this._stored.url) });
    if (typed.some((value, i) => value !== stored[i])) {
      this._showState('Not applied yet', 'Choose Connect to use this server');
    } else if (this._offline) {
      this._showState(
        'Not connected',
        this._stored.url ? 'Connect turns offline mode off' : 'Enter your server to sync your notes',
      );
    } else if (this._syncError?.startsWith('Sync paused')) {
      this._showState('Sync is paused', 'See Encryption below'); // dort steht der Grund mit dem Knopf dazu
    } else if (this._syncError) {
      this._showState('The last sync failed', errorText(this._syncError));
    } else {
      const connected = await tauri.isConnected().catch(() => false);
      if (!this.connecting) this._showState(connected ? 'Connected' : 'Not connected', APPLY_HINT);
    }
  }

  /** Was vor dem ersten Request schon nicht gehen kann: [Feld, Text]. */
  _missing({ url, username, password }) {
    if (!url) return [this.serverUrlInput, 'Enter the address of your server.'];
    if (!/^https?:\/\/./i.test(url)) {
      return [this.serverUrlInput, 'The address has to start with http:// or https://.'];
    }
    if (!username) return [this.serverUsernameInput, 'Enter your username.'];
    if (!password) return [this.serverPasswordInput, 'Enter your password.'];
    return null;
  }

  async _connect() {
    const target = this._typedTarget();
    const missing = this._missing(target);
    if (missing) {
      this._problem = ['Not connected', missing[1]];
      this._refreshState();
      missing[0].focus();
      return;
    }
    const { url, folder } = this._stored;
    // Beim ersten Server gibt es noch nichts mitzunehmen
    const server = url !== '' && withoutSlash(url) !== target.url;
    const otherFolder = url !== '' && folder !== target.folder;
    const switched = server || otherFolder;

    this._setConnecting(true);
    this._showState('Connecting…');
    this._problem = null;
    try {
      await tauri.testConnection(...targetArgs(target));
      if (!switched) {
        await this._adopt(target, () => this._openConnection(target));
      } else if (!(await this._switchTarget(server && otherFolder ? 'both' : server ? 'server' : 'folder', target))) {
        this._fillTarget(); // abgebrochen, es bleibt beim alten Ziel
        return;
      }
      this._stored = target;
      this._offline = false;
      this._syncError = null;
      this._fillTarget();
      await this.onReconnectCallback?.({ online: true, switched });
    } catch (error) {
      console.error('Failed to connect:', error);
      this._problem = ['Could not connect', `${errorText(error)}${redirectHint(error)} Nothing was changed.`];
    } finally {
      this._setConnecting(false);
      this._refreshState();
      this._refreshEncryption();
    }
  }

  _setConnecting(connecting) {
    this.connecting = connecting;
    this.connectionFields.disabled = connecting;
    // Ein gesperrter Knopf verliert den Fokus. Zurück nur, wenn ihn inzwischen nichts anderes hat
    if (!connecting && document.activeElement === document.body) this.connectBtn.focus();
  }

  async _openConnection(target) {
    noteService.firstSyncPending = true; // endet mit 'notes-synced', so lange heißt die leere Liste „Syncing…"
    try {
      await tauri.connect(...targetArgs(target));
    } catch (error) {
      noteService.firstSyncPending = false;
      throw error;
    }
  }

  async _storeTarget(target, offline) {
    await this._save({ sync_folder: target.folder, offline_mode: offline });
    const { url, username, password } = target;
    if (url && username && password) await tauri.saveCredentials({ url, username, password });
    else await tauri.clearCredentials();
  }

  /**
   * Erst speichern, dann umstellen: Bricht ein Absturz das ab, geht es beim nächsten Start mit dem neuen
   * Ziel weiter. Scheitert es, gilt wieder das alte.
   */
  async _adopt(target, run) {
    try {
      await this._storeTarget(target, false);
      await run();
    } catch (error) {
      await this._storeTarget(this._stored, this._offline).catch((e) => console.error('Failed to restore:', e));
      throw error;
    }
  }

  /**
   * Anderer Server oder Ordner als bisher. Erst alles fragen: Bis der Nutzer entschieden hat, ist nichts
   * gespeichert.
   * @returns {Promise<boolean>} false, wenn es beim alten Ziel bleibt
   */
  async _switchTarget(kind, target) {
    const { at_risk, local_only } = await tauri.countUnsynced();
    const choice = await dialogService.confirmRemoteTargetChange({ kind, atRisk: at_risk });
    if (choice === null) return false;
    const replace = choice === 'replace';
    if (replace && local_only > 0) {
      const one = local_only === 1;
      const sure = await dialogService.confirm({
        title: 'Delete notes that are only here?',
        message: `${one ? '1 note exists only on this computer and was' : `${local_only} notes exist only on this computer and were`} never uploaded. Switching deletes ${one ? 'it' : 'them'} for good.`,
        confirmText: 'Switch and delete',
        danger: true,
      });
      if (!sure) return false;
    }

    const run = (secret = null) =>
      this._adopt(target, async () => {
        if (replace) {
          await tauri.replaceWithNewTarget(...targetArgs(target), secret);
        } else {
          await tauri.migrateToNewTarget();
          await this._openConnection(target);
        }
      });

    // Ab hier darf niemand mehr schreiben, „nicht mitnehmen" verwürfe es
    this.root.inert = true;
    try {
      // Noch einmal, die Antwort kann gedauert haben: „mitnehmen" setzt jede Notiz zurück, das darf erst
      // passieren, wenn der Server da ist.
      await tauri.testConnection(...targetArgs(target));
      if (replace && (await tauri.e2eeCheck(...targetArgs(target))).blocked === 'e2ee_active') {
        return await dialogService.confirmAsync({
          title: 'Unlock sync folder',
          message: 'The new sync folder is end-to-end encrypted. The notes on this computer are then replaced.',
          confirmText: 'Unlock and switch',
          secret: true,
          submit: run,
        });
      }
      await run();
      return true;
    } finally {
      this.root.inert = false;
    }
  }

  /** Der Schalter gilt sofort, immer für das gespeicherte Ziel. Getipptes bleibt stehen. */
  async _toggleOffline() {
    const offline = this.offlineCheckbox.checked;
    if (!offline && !this._stored.url) {
      this.offlineCheckbox.checked = true; // ohne Server gibt es kein „online"
      this._problem = ['No server yet', 'Enter your server, then choose Connect'];
      this._refreshState();
      this.serverUrlInput.focus();
      return;
    }
    this._problem = null;
    try {
      await this._save({ offline_mode: offline });
      this._offline = offline;
      this._syncError = null;
      if (offline) await tauri.disconnect();
      else this._showState('Connecting…');
      await this.onReconnectCallback?.({ online: !offline, switched: false });
    } catch (error) {
      console.error('Failed to switch offline mode:', error);
      await dialogService.error({ message: error.message || String(error) });
    }
    this.offlineCheckbox.checked = this._offline;
    this._refreshState();
    this._refreshEncryption();
  }

  /** Gespeichertes Ziel, nicht was gerade getippt wird. */
  async _refreshEncryption() {
    try {
      this._encryption = await tauri.e2eeStatus();
    } catch (_e) {
      this._encryption = null; // nur zur Information
    }
    this._renderEncryption();
  }

  /** Fortschritt beim Ein- und Ausschalten, für jede Datei einmal. */
  showMigration(migration) {
    if (!this.isOpen || !this._encryption) return;
    this._encryption = { ...this._encryption, migration };
    if (migration.running && !migration.off && this._syncError) {
      this._syncError = null; // galt dem letzten Versuch
      this._refreshState();
    }
    this._renderEncryption();
  }

  _renderEncryption() {
    const options = { offline: this._offline, syncError: this._syncError };
    const view = this._encryption && describeEncryption(this._encryption, options);
    this.encryptionGroup.hidden = !view;
    if (!view) return;
    this.encryptionState.textContent = view.state;
    showEncryption(this.encryptionView, view, async (action) => {
      await this.onEncryptionActionCallback?.(action);
      await this._refreshEncryption();
      this.encryptionGroup.scrollIntoView?.({ block: 'nearest' }); // mit dem Grund ist sie höher
      // Der Knopf, zu dem der Dialog den Fokus zurückgab, kann inzwischen weg sein
      const { cancel, button } = this.encryptionView;
      if (document.activeElement === document.body) [cancel, button].find((b) => !b.hidden)?.focus();
    });
  }

  // ── Protokoll ──────────────────────────────────────────────────────────────

  async _loadActivityLog() {
    try {
      this._renderActivityLog(await tauri.listActivityLog());
    } catch (error) {
      console.error('Failed to load activity log:', error);
    }
  }

  _renderActivityLog(entries) {
    this.activityLogEmpty.hidden = entries.length > 0;
    this.activityLogClearBtn.hidden = entries.length === 0;
    this.activityLogList.replaceChildren(
      ...entries.map((entry) => {
        const row = document.createElement('div');
        row.className = 'settings-row';
        const text = document.createElement('div');
        text.textContent = this._describeActivityEntry(entry);
        const time = document.createElement('time');
        time.textContent = ago(entry.ts);
        time.title = new Date(entry.ts).toLocaleString('en-GB', { dateStyle: 'medium', timeStyle: 'medium' });
        row.append(text, time);
        return row;
      }),
    );
  }

  /** Notiz existiert evtl. nicht mehr → Titel kommt aus dem Eintrag, kein Storage-Lookup. */
  _describeActivityEntry(entry) {
    const label = ACTIVITY_OP_LABELS[entry.op] || entry.op;
    if (entry.err) return `${label}: ${entry.err}`;
    // Grund auch bei Einträgen mit Titel zeigen — sonst bleibt z.B. der Konfliktgrund unsichtbar.
    const why = entry.why ? ` (${entry.why})` : '';
    const subject = entry.title || entry.folder;
    return subject ? `${label}: ${subject}${why}` : `${label}${why}`;
  }

  async _clearActivityLog() {
    const confirmed = await dialogService.confirm({
      title: 'Clear activity log?',
      message: 'This only affects this computer. Your notes stay as they are.',
      confirmText: 'Clear log',
      danger: true,
    });
    if (!confirmed) return;
    try {
      await tauri.clearActivityLog();
      this._renderActivityLog([]);
    } catch (error) {
      await dialogService.error({ title: 'Log not cleared', message: error.message || String(error) });
    }
  }

  // ── Updates (nur Windows) ──────────────────────────────────────────────────

  _showUpdate(title, hint = '') {
    const version = this._pendingUpdateVersion;
    this.updateStatus.textContent = title ?? (version ? `Version ${version} is available` : 'Look for a new version');
    this.updateHint.textContent = hint;
    this.installUpdateBtn.hidden = !version;
  }

  async _checkUpdates() {
    this.checkUpdatesBtn.disabled = true;
    this._pendingUpdateVersion = null;
    this._showUpdate('Checking…');
    // GitHub antwortet manchmal erst beim zweiten Mal
    for (let attempt = 1; attempt <= 3; attempt++) {
      try {
        this._pendingUpdateVersion = await tauri.checkForUpdates();
        if (this._pendingUpdateVersion) this._showUpdate(undefined, 'The app closes for a moment while it installs.');
        else this._showUpdate('Up to date', `Version ${this.appVersionEl.textContent}`);
        break;
      } catch (error) {
        if (attempt === 3) this._showUpdate('Could not check for updates', error.message || String(error));
        else await new Promise((r) => setTimeout(r, 2000));
      }
    }
    this.checkUpdatesBtn.disabled = false;
  }

  async _installUpdate() {
    this.installUpdateBtn.disabled = true;
    this.checkUpdatesBtn.disabled = true;
    this._showUpdate('Installing…');
    try {
      await tauri.installUpdate();
      // Die App wird beendet, hierhin kommt es normalerweise nicht
    } catch (error) {
      this._showUpdate('The update could not be installed', error.message || String(error));
    } finally {
      this.installUpdateBtn.disabled = false;
      this.checkUpdatesBtn.disabled = false;
    }
  }

  // ── Aussehen ───────────────────────────────────────────────────────────────

  /** Jede Vorschau trägt data-theme und data-mode ihres Themes und rechnet damit in dessen Farben. */
  _renderThemes() {
    const [red, green] = [NOTE_COLORS[0], NOTE_COLORS[3]].map(
      ({ light }) => `<i class="has-color" style="${tint(light).style}"></i>`,
    );
    const colors = (id) => `data-theme="${id}" data-mode="${MODE_BY_ID[id]}"`;
    this.themeGrid.innerHTML = THEMES.map(({ id, label }) => {
      const [list, note] = id === 'system' ? systemThemes() : [id, id];
      return `<button type="button" class="theme" data-value="${id}">
          <span class="theme-preview" aria-hidden="true">
            <span ${colors(list)}>${red}<i></i>${green}</span>
            <span ${colors(note)}><span>Aa<u></u></span></span>
          </span>${label}</button>`;
    }).join('');
  }

  applyTheme(theme) {
    this._currentTheme = theme;
    let effective = theme;
    if (theme === 'system') effective = systemThemes()[this._mql.matches ? 0 : 1];
    else if (!THEME_IDS.has(theme)) effective = 'light';

    const root = document.documentElement;
    root.setAttribute('data-theme', effective);
    root.setAttribute('data-mode', MODE_BY_ID[effective]);
  }

  applyFontSize(value) {
    document.documentElement.style.setProperty('--font-scale', FONT_SCALE[value] ?? 1);
  }

  async loadAndApplyTheme() {
    try {
      const settings = await tauri.getSettings();
      this.applyTheme(settings.theme);
      this.applyFontSize(settings.font_size);
      return settings;
    } catch (error) {
      console.error('Failed to load theme:', error);
      this.applyTheme('system');
      return null;
    }
  }

  /** Nach jeder Änderung, mit allen Einstellungen. */
  onChange(callback) {
    this.onChangeCallback = callback;
  }

  /** `{ online, switched }`, `switched` nach einem Wechsel von Server oder Ordner. */
  onReconnect(callback) {
    this.onReconnectCallback = callback;
  }

  onEncryptionAction(callback) {
    this.onEncryptionActionCallback = callback;
  }
}
