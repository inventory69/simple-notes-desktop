import { openUrl } from '@tauri-apps/plugin-opener';
import DOMPurify from 'dompurify';
import { marked } from 'marked';
import { dialogService } from '../services/DialogService.js';
import noteService, { editedAt, matchesQuery } from '../services/noteService.js';
import { pickColor } from '../utils/ColorPicker.js';
import { sortGroups } from '../utils/checklistNesting.js';
import { icon } from '../utils/icons.js';
import { parseImageAlt } from '../utils/imageAltTokens.js';
import { flattenTableRows } from '../utils/markdownTable.js';
import { menuIsOpen, onRightClick, openMenu } from '../utils/menu.js';
import { NOTE_COLORS, tint } from '../utils/noteColors.js';
import { ago } from '../utils/time.js';

/** Zustände, die eine Entscheidung brauchen, mit ihrem Text auf der Karte. */
const NEEDS_DECISION = {
  CONFLICT: 'Changed on two devices',
  DELETED_ON_SERVER: 'Deleted on another device',
};
export const needsDecision = (note) => note.syncStatus in NEEDS_DECISION;

const box = (checked) => ({ icon: checked ? 'boxon' : 'box', done: checked });
const renderLine = ({ icon: name, done, level = 0, text }) =>
  `<div class="preview-line${done ? ' done' : ''}"${level ? ` style="--level:${level}"` : ''}>${name ? icon(name, 15) : ''}<span>${text}</span></div>`;

const focusKey = (el) => el.dataset.id ?? el.dataset.folder ?? el.dataset.section;

/**
 * Notes List Component with Multi-Select support (F6) and Folders (F-FOLDERS)
 */
export class NotesList {
  constructor() {
    this.container = document.getElementById('notes-list');
    this.searchInput = document.getElementById('search-input');
    this.sortBtn = document.getElementById('list-sort-btn');
    this.backBtn = document.getElementById('folder-back-btn');
    this.selectedId = null;
    this.onSelectCallback = null;

    // F6: Multi-Select State
    this.selectionMode = false;
    this.selectedIds = new Set();
    this.lastSelectedId = null;
    this.onSelectionChangeCallback = null;

    // Sortierung: persistiert in localStorage
    this.sortOption = localStorage.getItem('noteListSortOption') || 'UPDATED_AT';
    this.sortDirection = localStorage.getItem('noteListSortDirection') || 'DESC';
    // Section-Header collapse state: persistiert in localStorage
    this.collapsedSections = new Set(JSON.parse(localStorage.getItem('noteListCollapsedSections') || '[]'));
    this._view = null;
    this._previewCache = new WeakMap();

    this.init();
  }

  init() {
    // Subscribe to note/folder changes
    noteService.subscribe(() => this.render());

    // Ein Listener für die ganze Liste: Einträge lassen sich so ersetzen, ohne neu zu verdrahten
    this.container.addEventListener('click', (e) => this._onClick(e));
    this.container.addEventListener('contextmenu', (e) => this._onContextMenu(e));
    this.container.addEventListener('keydown', (e) => this._onKeydown(e));
    this._initLongPress();

    // Search input
    this.searchInput.addEventListener('input', () => {
      clearTimeout(this._searchTimer);
      this._searchTimer = setTimeout(() => this.render(), 150);
    });

    this.backBtn.addEventListener('click', () => this.goBack());
    this.sortBtn.addEventListener('click', () => this.showSortMenu());
    this._updateSortBtnState();

    // Escape geht einen Schritt zurück: Auswahl, Suche, Ordner. Offene Menüs und Dialoge schließen
    // sich selbst, und im Editor gehört die Taste dem Editor.
    document.addEventListener('keydown', (e) => {
      if (e.key !== 'Escape' || menuIsOpen() || document.querySelector('.dialog:not(.hidden)')) return;
      if (this.selectionMode) this.exitSelectionMode();
      else if (e.target.closest?.('.editor-area')) return;
      else if (this.searchInput.value) this.clearSearch();
      else this.goBack();
    });

    setInterval(() => this._refreshTimestamps(), 60000);
  }

  _refreshTimestamps() {
    for (const el of this.container.querySelectorAll('.note-item-date[data-ts]')) {
      el.textContent = ago(Number(el.dataset.ts));
    }
  }

  clearSearch() {
    this.searchInput.value = '';
    this.render();
  }

  /** Papierkorb, Archiv oder Ordner verlassen. */
  goBack() {
    if (noteService.isTrashMode()) noteService.setTrashMode(false);
    else if (noteService.isArchiveMode()) noteService.setArchiveMode(false);
    else if (noteService.getCurrentFolder() !== null) noteService.setCurrentFolder(null);
  }

  // F6: Enter selection mode
  enterSelectionMode() {
    this.selectionMode = true;
    this.selectedIds.clear();
    this.lastSelectedId = null;
    this.render();
    this.notifySelectionChange();
  }

  // F6: Exit selection mode
  exitSelectionMode() {
    this.selectionMode = false;
    this.selectedIds.clear();
    this.lastSelectedId = null;
    this.render();
    this.notifySelectionChange();
  }

  // F6: Toggle selection of a note
  toggleSelection(id) {
    if (this.selectedIds.has(id)) {
      this.selectedIds.delete(id);
    } else {
      this.selectedIds.add(id);
    }
    this.lastSelectedId = id;

    if (this.selectedIds.size === 0) {
      this.exitSelectionMode();
      return;
    }

    this.render();
    this.notifySelectionChange();
  }

  // F6: Range selection (Shift+Click)
  selectRange(targetId) {
    if (!this.lastSelectedId) {
      this.toggleSelection(targetId);
      return;
    }

    const rawNotes = this.searchInput.value
      ? noteService.searchNotes(this.searchInput.value)
      : noteService.getNotesInCurrentFolder();
    const notes = this.applySortOption(rawNotes);

    const lastIndex = notes.findIndex((n) => n.id === this.lastSelectedId);
    const targetIndex = notes.findIndex((n) => n.id === targetId);

    if (lastIndex === -1 || targetIndex === -1) {
      this.toggleSelection(targetId);
      return;
    }

    const start = Math.min(lastIndex, targetIndex);
    const end = Math.max(lastIndex, targetIndex);

    for (let i = start; i <= end; i++) {
      this.selectedIds.add(notes[i].id);
    }

    this.lastSelectedId = targetId;
    this.render();
    this.notifySelectionChange();
  }

  // F6: Get selected note IDs
  getSelectedIds() {
    return Array.from(this.selectedIds);
  }

  _selectedNotes() {
    return noteService.getNotes().filter((n) => this.selectedIds.has(n.id));
  }

  // F6: anheften, oder lösen wenn schon alle angeheftet sind
  async pinSelected() {
    if (this.selectedIds.size === 0) return;
    const ids = this.getSelectedIds();
    const pinned = !this._selectedNotes().every((n) => n.isPinned);
    try {
      await noteService.pinNotes(ids, pinned);
    } catch (e) {
      console.error('[NotesList] pinSelected failed:', e);
      await dialogService.error({ title: 'Pin Failed', message: e.message || 'Could not update notes.' });
    }
    this.exitSelectionMode();
  }

  async archiveSelected() {
    if (this.selectedIds.size === 0) return;
    const ids = this.getSelectedIds();
    try {
      await noteService.archiveNotes(ids, true);
    } catch (e) {
      console.error('[NotesList] archiveSelected failed:', e);
      await dialogService.error({ title: 'Archive Failed', message: e.message || 'Could not update notes.' });
    }
    this.exitSelectionMode();
  }

  // Farbe mehrerer Notizen setzen
  colorSelected(onColored) {
    if (this.selectedIds.size === 0) return;
    const colors = this._selectedNotes().map((n) => n.color ?? null);
    const sharedColor = colors.every((c) => c === colors[0]) ? colors[0] : null;
    pickColor(document.getElementById('batch-color-btn'), sharedColor, async (color) => {
      const ids = this.getSelectedIds();
      try {
        await noteService.colorNotes(ids, color);
        onColored(ids, color);
      } catch (e) {
        console.error('[NotesList] colorSelected failed:', e);
        await dialogService.error({ title: 'Color Failed', message: e.message || 'Could not update notes.' });
      }
      this.exitSelectionMode();
    });
  }

  // F6: Delete selected notes
  async deleteSelected() {
    const count = this.selectedIds.size;
    if (count === 0) return;

    const confirmed = await dialogService.confirmDeletion(count);
    if (!confirmed) return;

    const ids = this.getSelectedIds();
    const results = await noteService.deleteNotes(ids);

    if (results.failed.length > 0) {
      await dialogService.warning({
        title: 'Partial Move to Trash',
        message: `${results.success.length} notes moved to trash. ${results.failed.length} notes could not be moved.`,
      });
    }

    this.exitSelectionMode();
  }

  // Move selected notes to a folder
  async moveSelected() {
    if (this.selectedIds.size === 0) return;
    const ids = this.getSelectedIds();
    const folders = noteService.getFolders();

    const target = await dialogService.chooseFolder({
      folders,
      currentFolder: noteService.getCurrentFolder(),
    });

    if (target === undefined) return; // cancelled

    try {
      await noteService.moveNotes(ids, target);
    } catch (e) {
      console.error('[NotesList] moveSelected failed:', e);
      await dialogService.error({ title: 'Move Failed', message: e.message || 'Could not move notes.' });
    }
    this.exitSelectionMode();
  }

  // F6: Notify parent about selection changes
  notifySelectionChange() {
    if (this.onSelectionChangeCallback) {
      this.onSelectionChangeCallback({
        selectionMode: this.selectionMode,
        count: this.selectedIds.size,
      });
    }
  }

  static get TRASH_RETENTION_MS() {
    return 30 * 24 * 60 * 60 * 1000;
  }

  render(searchQuery = this.searchInput.value) {
    const folder = noteService.getCurrentFolder();
    const view = noteService.isTrashMode() ? 'trash' : noteService.isArchiveMode() ? 'archive' : 'notes';
    // Andere Ansicht: oben anfangen und eine alte Suche nicht mitnehmen
    const key = `${view}/${folder ?? ''}`;
    if (key !== this._view) {
      if (this._view !== null) this.searchInput.value = searchQuery = '';
      this._view = key;
      this.container.scrollTop = 0;
      this.backBtn.hidden = key === 'notes/';
      this.sortBtn.hidden = view !== 'notes';
      this.searchInput.placeholder = { trash: 'Trash', archive: 'Archive' }[view] ?? folder ?? 'Simple Notes';
    }

    const html = [];
    if (view === 'trash') this._renderTrashView(html, searchQuery);
    else if (view === 'archive') this._renderArchiveView(html, searchQuery);
    else if (searchQuery.trim()) {
      const notes = this.applySortOption(noteService.searchNotes(searchQuery));
      for (const note of notes) html.push(this.renderNoteItem(note, { showFolder: folder === null }));
    } else if (folder === null) this._renderRootView(html);
    else this._renderFolderView(html);

    if (html.length === 0) html.push(`<p class="empty-placeholder">${this._emptyText(view, folder, searchQuery)}</p>`);
    this._patch(html);
  }

  _emptyText(view, folder, searchQuery) {
    if (searchQuery.trim()) return `No notes match “${this.escapeHtml(searchQuery.trim())}”.`;
    if (view === 'trash') return 'The trash is empty.';
    if (view === 'archive') return 'Nothing archived yet.';
    if (folder !== null) return 'No notes in this folder yet.';
    return noteService.firstSyncPending ? 'Syncing…' : 'No notes yet.';
  }

  /**
   * Bringt die Liste auf `html` (genau ein Element je Eintrag) und fasst nur an, was sich geändert
   * hat. Unveränderte Einträge behalten ihr DOM-Element, also auch Hover und laufende Übergänge.
   */
  _patch(html) {
    const old = new Map([...this.container.children].map((el) => [el._html, el]));
    const template = document.createElement('template');
    const next = html.map((entry) => {
      const unchanged = old.get(entry);
      if (unchanged) {
        old.delete(entry);
        return unchanged;
      }
      template.innerHTML = entry;
      const el = template.content.firstElementChild;
      el._html = entry;
      return el;
    });

    // Der Eintrag mit dem Fokus kann gleich ersetzt werden (geöffnet, abgehakt, umbenannt)
    const focused = this.container.contains(document.activeElement) ? focusKey(document.activeElement) : null;

    const keep = new Set(next);
    for (const el of [...this.container.children]) {
      if (!keep.has(el)) el.remove();
    }
    let cursor = this.container.firstElementChild;
    for (const el of next) {
      if (el === cursor) cursor = cursor.nextElementSibling;
      else this.container.insertBefore(el, cursor);
    }
    if (focused && !this.container.contains(document.activeElement)) {
      this._entries()
        .find((el) => focusKey(el) === focused)
        ?.focus({ preventScroll: true });
    }
  }

  /** Was in der Liste den Fokus bekommen kann, von oben nach unten. */
  _entries() {
    return [...this.container.children].filter((el) => el.tabIndex === 0);
  }

  async _onClick(e) {
    const hit = (selector) => e.target.closest(selector);

    const link = hit('.note-item-preview a');
    if (link?.href) {
      e.preventDefault();
      e.stopPropagation();
      openUrl(link.href);
      return;
    }

    const section = hit('.notes-section');
    if (section) {
      e.stopPropagation();
      this._toggleSection(section.dataset.section);
      return;
    }

    const folderCard = hit('.folder-card');
    if (folderCard) {
      if (hit('.folder-menu-btn')) this._showFolderMenu(folderCard);
      else noteService.setCurrentFolder(folderCard.dataset.folder);
      return;
    }

    if (hit('.trash-empty-btn')) return this._emptyTrash();

    // Papierkorb und Archiv haben eigene Knöpfe, ihre Einträge lassen sich nicht öffnen
    const item = hit('.note-item');
    if (!item) return;
    const { id } = item.dataset;
    const action = hit('[data-action]')?.dataset.action;
    if (action) return this._runAction(action, id);
    if (item.classList.contains('trash-note-item')) return;

    if (hit('.note-item-decide')) {
      e.stopPropagation();
      this.resolve(id);
      return;
    }

    if (this.selectionMode) {
      if (e.shiftKey) {
        this.selectRange(id);
      } else {
        this.toggleSelection(id);
      }
      return;
    }

    if (e.ctrlKey || e.metaKey) {
      this.enterSelectionMode();
      this.toggleSelection(id);
      return;
    }

    this.selectNote(id);
  }

  /** Fragt, welche Fassung bleibt, ohne die Notiz zu öffnen. */
  async resolve(id) {
    const note = noteService.getNotes().find((n) => n.id === id);
    const resolution = await dialogService.confirmConflictResolve({
      isDeleted: note?.syncStatus === 'DELETED_ON_SERVER',
    });
    if (resolution === null) return;
    try {
      await noteService.resolveConflict(id, resolution);
    } catch (err) {
      await dialogService.error({ title: 'Resolve Failed', message: err.message || String(err) });
    }
  }

  _onContextMenu(e) {
    const folderCard = e.target.closest('.folder-card');
    if (!folderCard) return;
    onRightClick(e, (point) => this._showFolderMenu(folderCard, point));
  }

  _onKeydown(e) {
    const entry = e.target;
    if (entry.parentElement !== this.container) return;
    const step = { ArrowDown: 1, ArrowUp: -1 }[e.key];
    if (step) {
      e.preventDefault();
      const entries = this._entries();
      entries[entries.indexOf(entry) + step]?.focus();
    } else if ((e.key === 'Enter' || e.key === ' ') && entry.tagName !== 'BUTTON') {
      e.preventDefault();
      entry.click();
    }
  }

  // Long-press to enter selection mode (500ms hold)
  _initLongPress() {
    let timer = null;
    let pressed = null;
    const cancel = () => clearTimeout(timer);

    this.container.addEventListener('mousedown', (e) => {
      cancel();
      pressed = e.target.closest('.note-item:not(.trash-note-item)');
      if (e.button !== 0 || !pressed) return;
      const { id } = pressed.dataset;
      timer = setTimeout(() => {
        if (!this.selectionMode) this.enterSelectionMode();
        this.toggleSelection(id);
      }, 500);
    });
    this.container.addEventListener('mouseup', cancel);
    this.container.addEventListener('mouseout', (e) => {
      if (!pressed?.contains(e.relatedTarget)) cancel();
    });
  }

  _isSectionCollapsed(key) {
    return this.collapsedSections.has(key);
  }

  /** Überschrift, die ihren Abschnitt auf- und zuklappt. */
  _renderSectionHeader(label, key) {
    return `<button type="button" class="notes-section" data-section="${key}" aria-expanded="${!this._isSectionCollapsed(key)}">${label}${icon('chev', 16)}</button>`;
  }

  _pushSection(html, label, key, entries) {
    if (entries.length === 0) return;
    html.push(this._renderSectionHeader(label, key));
    if (!this._isSectionCollapsed(key)) html.push(...entries);
  }

  _toggleSection(key) {
    if (this.collapsedSections.has(key)) {
      this.collapsedSections.delete(key);
    } else {
      this.collapsedSections.add(key);
    }
    localStorage.setItem('noteListCollapsedSections', JSON.stringify([...this.collapsedSections]));
    this.render();
  }

  _renderRootView(html) {
    const notes = this.applySortOption(noteService.getNotesInCurrentFolder()).map((n) => [
      n.isPinned,
      this.renderNoteItem(n),
    ]);
    const counts = noteService.getFolderNoteCounts();
    const pinned = notes.filter(([pin]) => pin).map(([, html]) => html);
    const rest = notes.filter(([pin]) => !pin).map(([, html]) => html);
    const folders = noteService.getFolders().map((f) => this.renderFolderCard(f, counts.get(f.name) ?? 0));

    this._pushSection(html, 'Pinned', 'pinned', pinned);
    this._pushSection(html, 'Folders', 'folders', folders);
    // Ohne anderen Abschnitt darüber braucht die Liste keine Überschrift
    if (html.length === 0) html.push(...rest);
    else this._pushSection(html, 'Notes', 'notes', rest);
  }

  _renderFolderView(html) {
    const notes = this.applySortOption(noteService.getNotesInCurrentFolder());
    const render = (list) => list.map((n) => this.renderNoteItem(n));
    this._pushSection(html, 'Pinned', 'pinned', render(notes.filter((n) => n.isPinned)));
    const rest = render(notes.filter((n) => !n.isPinned));
    if (html.length === 0) html.push(...rest);
    else this._pushSection(html, 'Notes', 'notes', rest);
  }

  _renderTrashView(html, searchQuery) {
    const all = noteService.getTrashedNotes();
    const notes = all.filter((n) => matchesQuery(n, searchQuery));
    if (all.length > 0 && !searchQuery.trim()) {
      html.push(
        '<div class="trash-header"><span>Notes are deleted after 30 days</span><button class="btn-danger trash-empty-btn" type="button">Empty trash</button></div>',
      );
    }
    for (const note of notes) {
      const days = Math.ceil((note.trashedAt + NotesList.TRASH_RETENTION_MS - Date.now()) / 86400000);
      html.push(
        this.renderNoteItem(note, {
          meta: days > 0 ? `${days} ${days === 1 ? 'day' : 'days'} left` : 'Deleted soon',
          actions: [
            ['restore', 'Restore'],
            ['purge', 'Delete'],
          ],
        }),
      );
    }
  }

  _renderArchiveView(html, searchQuery) {
    for (const note of noteService.getArchivedNotes()) {
      if (matchesQuery(note, searchQuery))
        html.push(this.renderNoteItem(note, { actions: [['unarchive', 'Unarchive']] }));
    }
  }

  async _emptyTrash() {
    const confirmed = await dialogService.confirm({
      title: 'Empty Trash',
      message: 'Permanently delete all notes in trash? This cannot be undone.',
      confirmText: 'Empty Trash',
      type: 'danger',
    });
    if (confirmed) await this._try('Empty Trash Failed', () => noteService.emptyTrash());
  }

  /** Knöpfe auf den Karten in Papierkorb und Archiv. */
  async _runAction(action, id) {
    if (action === 'restore') await this._try('Restore Failed', () => noteService.restoreNote(id));
    if (action === 'unarchive') await this._try('Unarchive Failed', () => noteService.archiveNotes([id], false));
    if (action !== 'purge') return;
    const confirmed = await dialogService.confirm({
      title: 'Delete Permanently',
      message: 'Permanently delete this note? This cannot be undone.',
      confirmText: 'Delete',
      type: 'danger',
    });
    if (confirmed) await this._try('Delete Failed', () => noteService.deleteNotePermanent(id));
  }

  async _try(title, run) {
    try {
      await run();
    } catch (e) {
      await dialogService.error({ title, message: e.message || String(e) });
    }
  }

  renderFolderCard(folder, count) {
    const { className, style } = tint(folder.color);
    const local = folder.localOnly ? ' title="Stays on this device"' : '';
    return `
      <div class="folder-card${className}" data-folder="${this.escapeHtml(folder.name)}" role="button" tabindex="0" style="${style}"${local}>
        ${icon('folder')}
        <span class="folder-card-name">${this.escapeHtml(folder.name)}</span>
        ${folder.localOnly ? icon('cloudoff', 15) : ''}
        <span class="folder-card-count">${count}</span>
        <button class="folder-menu-btn" type="button" tabindex="-1" title="Folder options" aria-label="Folder options">${icon('more', 16)}</button>
      </div>
    `;
  }

  _showFolderMenu(folderCard, point) {
    const { folder: name } = folderCard.dataset;
    const folder = noteService.getFolders().find((f) => f.name === name);
    if (!folder) return;
    openMenu(
      folderCard,
      [
        { icon: 'pen', label: 'Rename', run: () => this._handleRenameFolder(name) },
        { icon: 'hue', label: 'Color', run: () => this._handleSetFolderColor(folder, folderCard, point) },
        folder.localOnly
          ? { icon: 'cloud', label: 'Sync this folder', run: () => this._handleFolderSync(name) }
          : { icon: 'cloudoff', label: 'Keep on this device', run: () => this._handleFolderLocalOnly(name) },
        null,
        { icon: 'trash', label: 'Delete folder', bad: true, run: () => this._handleDeleteFolder(name) },
      ],
      point,
    );
  }

  async _handleFolderSync(name) {
    await this._try('Include in Sync Failed', () => noteService.setFolderLocalOnly(name, false));
  }

  /** Fragt, was mit den Kopien auf dem Server passieren soll. */
  async _handleFolderLocalOnly(name) {
    const choice = await dialogService.confirmFolderExclude({ folderName: name });
    if (choice === null) return;
    await this._try('Make Local-Only Failed', () => noteService.setFolderLocalOnly(name, true, choice === 'remove'));
  }

  async _handleRenameFolder(oldName) {
    const result = await dialogService.promptFolderName({
      title: 'Rename Folder',
      defaultValue: oldName,
    });
    if (!result || result.name === oldName) return;
    try {
      await noteService.renameFolder(oldName, result.name);
    } catch (e) {
      await dialogService.error({ title: 'Rename Failed', message: e.message || String(e) });
    }
  }

  _handleSetFolderColor(folder, folderCard, point) {
    pickColor(
      folderCard,
      folder.color,
      (color) => this._try('Color Failed', () => noteService.setFolderColor(folder.name, color)),
      point,
    );
  }

  async _handleDeleteFolder(folderName) {
    const counts = noteService.getFolderNoteCounts();
    const noteCount = counts.get(folderName) ?? 0;
    const result = await dialogService.confirmFolderDelete({ folderName, isNotEmpty: noteCount > 0 });
    if (!result.confirmed) return;
    try {
      await noteService.deleteFolder(folderName, result.keepNotes);
    } catch (e) {
      await dialogService.error({ title: 'Delete Failed', message: e.message || String(e) });
    }
  }

  // Sortieroptionen für die Notizliste (Android-Parität)
  static get SORT_OPTIONS() {
    return [
      { value: 'UPDATED_AT', label: 'Last modified' },
      { value: 'CREATED_AT', label: 'Last created' },
      { value: 'TITLE', label: 'Alphabetical' },
      { value: 'NOTE_TYPE', label: 'By note type' },
      { value: 'COLOR', label: 'By color' },
    ];
  }

  applySortOption(notes) {
    const pinned = notes.filter((n) => n.isPinned);
    const rest = notes.filter((n) => !n.isPinned);
    const asc = this.sortDirection === 'ASC';

    switch (this.sortOption) {
      case 'CREATED_AT':
        rest.sort((a, b) => (asc ? a.createdAt - b.createdAt : b.createdAt - a.createdAt));
        break;
      case 'TITLE':
        rest.sort((a, b) => {
          const cmp = a.title.localeCompare(b.title);
          return asc ? cmp : -cmp;
        });
        break;
      case 'NOTE_TYPE':
        rest.sort((a, b) => {
          const ta = a.noteType === 'TEXT' ? 0 : 1;
          const tb = b.noteType === 'TEXT' ? 0 : 1;
          if (ta !== tb) return asc ? ta - tb : tb - ta;
          return editedAt(b) - editedAt(a);
        });
        break;
      case 'COLOR': {
        const colorIdx = (hex) => {
          if (!hex) return NOTE_COLORS.length;
          const i = NOTE_COLORS.findIndex((c) => c.light.toLowerCase() === hex.toLowerCase());
          return i === -1 ? NOTE_COLORS.length : i;
        };
        rest.sort((a, b) => {
          const diff = colorIdx(a.color) - colorIdx(b.color);
          if (diff !== 0) return asc ? diff : -diff;
          return editedAt(b) - editedAt(a);
        });
        break;
      }
      default: // UPDATED_AT
        rest.sort((a, b) => (asc ? editedAt(a) - editedAt(b) : editedAt(b) - editedAt(a)));
    }

    return [...pinned, ...rest];
  }

  showSortMenu() {
    const choice = (key, value, label) => ({
      label,
      on: this[key] === value,
      run: () => {
        this[key] = value;
        localStorage.setItem(key === 'sortOption' ? 'noteListSortOption' : 'noteListSortDirection', value);
        this._updateSortBtnState();
        this.render();
      },
    });
    openMenu(this.sortBtn, [
      ...NotesList.SORT_OPTIONS.map(({ value, label }) => choice('sortOption', value, label)),
      null,
      choice('sortDirection', 'DESC', 'Descending'),
      choice('sortDirection', 'ASC', 'Ascending'),
      null,
      { label: 'Select notes', run: () => this.enterSelectionMode() },
    ]);
  }

  _updateSortBtnState() {
    const isDefault = this.sortOption === 'UPDATED_AT' && this.sortDirection === 'DESC';
    this.sortBtn.classList.toggle('active', !isDefault);
  }

  /**
   * @param {boolean} [options.showFolder] Ordner nennen, bei der Suche über alle Notizen
   * @param {string} [options.meta] ersetzt „Edited …", im Papierkorb die Restzeit
   * @param {string[][]} [options.actions] Knöpfe [Aktion, Text]; die Karte lässt sich dann nicht öffnen
   */
  renderNoteItem(note, { showFolder = false, meta, actions } = {}) {
    const isActive = !actions && !this.selectionMode && note.id === this.selectedId;
    const isSelected = this.selectedIds.has(note.id);
    const { className, style } = tint(note.color);
    const { title, body } = this._preview(note);

    let classes = `note-item${className}`;
    if (actions) classes += ' trash-note-item';
    if (isActive) classes += ' selected';
    if (isSelected) classes += ' multi-selected';

    let state = 'role="button" tabindex="0"';
    if (actions) state = '';
    else if (this.selectionMode) state += ` aria-pressed="${isSelected}"`;
    else if (isActive) state += ' aria-current="true"';

    let corner = '';
    if (this.selectionMode) corner = `<span class="note-item-checkbox">${isSelected ? icon('check', 13) : ''}</span>`;
    else if (note.isPinned) corner = `<span class="note-item-pin" title="Pinned">${icon('pin', 15)}</span>`;

    const at = editedAt(note);
    let info = `${icon(note.noteType === 'CHECKLIST' ? 'list' : 'note', 14)}<span class="note-item-date" data-ts="${at}">${ago(at)}</span>`;
    if (meta) info = meta;
    else if (needsDecision(note))
      info = `${icon('warn', 14)}<b class="note-item-decide">${NEEDS_DECISION[note.syncStatus]}</b>`;
    if (showFolder && note.folderName) info += ` · ${this.escapeHtml(note.folderName)}`;

    return `
      <div class="${classes}" data-id="${note.id}" ${state} style="${style}">
        <div class="note-item-title">${title}</div>
        ${body && `<div class="note-item-preview">${body}</div>`}
        <div class="note-item-meta">${info}</div>
        ${corner}
        ${actions ? `<div class="note-item-actions">${actions.map(([action, label]) => `<button class="btn-secondary" data-action="${action}" type="button">${label}</button>`).join('')}</div>` : ''}
      </div>
    `;
  }

  /**
   * Titel und Vorschau als HTML, je Notiz-Objekt gemerkt: Markdown + DOMPurify sind der teure Teil
   * von render(). noteService ersetzt geänderte Notizen durch neue Objekte, der Cache veraltet nicht.
   */
  _preview(note) {
    let preview = this._previewCache.get(note);
    if (!preview) {
      const lines =
        note.noteType === 'CHECKLIST' && note.checklistItems ? this._checklistLines(note) : this._textLines(note);
      // Ohne Titel steht die erste Zeile an seiner Stelle
      const title = note.title?.trim() ? this.escapeHtml(note.title) : (lines.shift()?.text ?? 'Untitled');
      preview = { title, body: lines.map(renderLine).join('') };
      this._previewCache.set(note, preview);
    }
    return preview;
  }

  /** Die ersten drei Zeilen, ohne Markdown-Zeichen, die in der Karte nur stören. */
  _textLines(note) {
    return flattenTableRows(note.content ?? '')
      .split('\n')
      .map((line) => line.trim())
      .filter((line) => line && !/^([-*_]\s*){3,}$/.test(line))
      .slice(0, note.title?.trim() ? 3 : 4)
      .map((line) => {
        const image = line.match(/^!\[([^\]]*)\]\([^)]*\)$/);
        if (image) return { icon: 'img', text: this.escapeHtml(parseImageAlt(image[1]).cleanAlt || 'Picture') };
        const task = line.match(/^[-*+] \[([ xX])\] (.*)$/);
        if (task) return { ...box(task[1] !== ' '), text: this.renderPreviewLine(task[2]) };
        const text = line.replace(/^(#{1,6}|>)\s+/, '').replace(/^[-*+]\s+/, '•\u2002');
        return { text: this.renderPreviewLine(text) };
      });
  }

  _checklistLines(note) {
    // Unterpunkte: gruppenweise wie im Editor (Android ChecklistSorter), Unterpunkte bleiben beim Oberpunkt
    const items = sortGroups(note.checklistItems, note.checklistSortOption || 'MANUAL');
    const shown = items.length > 4 ? 3 : 4;
    const lines = items.slice(0, shown).map((item) => ({
      ...box(item.isChecked),
      level: item.indentationLevel ?? 0,
      text: this.escapeHtml(item.text.slice(0, 120)),
    }));
    if (items.length > shown) lines.push({ text: `+${items.length - shown} more` });
    return lines;
  }

  escapeHtml(text) {
    const div = document.createElement('div');
    div.textContent = text;
    return div.innerHTML;
  }

  renderPreviewLine(line) {
    const short = line.length > 120 ? `${line.slice(0, 120)}…` : line;
    const withImagePlaceholders = short.replace(/!\[([^\]]*)\]\([^)]*\)/g, (_, alt) => parseImageAlt(alt).cleanAlt);
    return DOMPurify.sanitize(marked.parseInline(withImagePlaceholders), {
      ALLOWED_TAGS: ['b', 'strong', 'i', 'em', 'del', 's', 'code', 'a', 'span', 'mark'],
      ALLOWED_ATTR: ['href'],
    });
  }

  clearSelection() {
    this.selectedId = null;
  }

  async selectNote(id) {
    this.selectedId = id;
    this.render();

    if (this.onSelectCallback) {
      try {
        const note = await noteService.getNote(id);
        this.onSelectCallback(note);
      } catch (error) {
        console.error('Failed to load note:', error);
      }
    }
  }

  onSelect(callback) {
    this.onSelectCallback = callback;
  }

  onSelectionChange(callback) {
    this.onSelectionChangeCallback = callback;
  }

  async refresh() {
    try {
      await noteService.loadNotes();
    } catch (error) {
      console.error('Failed to refresh notes:', error);
    }
  }
}
