import { openUrl } from '@tauri-apps/plugin-opener';
import DOMPurify from 'dompurify';
import { marked } from 'marked';
import { dialogService } from '../services/DialogService.js';
import noteService, { editedAt } from '../services/noteService.js';
import { colorPicker } from '../utils/ColorPicker.js';
import { sortGroups } from '../utils/checklistNesting.js';
import { imagePreviewText } from '../utils/imageAltTokens.js';
import { flattenTableRows } from '../utils/markdownTable.js';
import { getColorPair, NOTE_COLORS } from '../utils/noteColors.js';

/**
 * Notes List Component with Multi-Select support (F6) and Folders (F-FOLDERS)
 */
export class NotesList {
  constructor() {
    this.container = document.getElementById('notes-list');
    this.searchInput = document.getElementById('search-input');
    this.sortBtn = document.getElementById('list-sort-btn');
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
    this._sortMenuCloseHandler = null;
    this._folderMenuCloseHandler = null;
    this._renderedFolder = undefined;
    this._inTrashMode = false;
    this._inArchiveMode = false;
    this._previewCache = new WeakMap();

    this.init();
  }

  init() {
    // Subscribe to note/folder changes
    noteService.subscribe(() => this.render(this.searchInput.value));

    // Ein Listener für die ganze Liste: Einträge lassen sich so ersetzen, ohne neu zu verdrahten
    this.container.addEventListener('click', (e) => this._onClick(e));
    this._initLongPress();

    // Search input
    this.searchInput.addEventListener('input', (e) => {
      const q = e.target.value;
      if (this._searchTimer) clearTimeout(this._searchTimer);
      this._searchTimer = setTimeout(() => this.render(q), 150);
    });

    // Sort button
    this.sortBtn.addEventListener('click', () => this.showSortMenu());
    this._updateSortBtnState();

    // F6: Keyboard shortcuts
    document.addEventListener('keydown', (e) => {
      if (e.key === 'Escape' && this.selectionMode) {
        e.stopPropagation();
        this.exitSelectionMode();
      }
      // Escape in trash view → leave trash
      if (e.key === 'Escape' && !this.selectionMode && noteService.isTrashMode()) {
        noteService.setTrashMode(false);
        return;
      }
      // Escape in archive view → leave archive
      if (e.key === 'Escape' && !this.selectionMode && noteService.isArchiveMode()) {
        noteService.setArchiveMode(false);
        return;
      }
      // Escape inside a folder → go back to root
      if (e.key === 'Escape' && !this.selectionMode && noteService.getCurrentFolder() !== null) {
        noteService.setCurrentFolder(null);
      }
    });

    setInterval(() => this._refreshTimestamps(), 60000);
  }

  _refreshTimestamps() {
    for (const el of this.container.querySelectorAll('.note-item-date[data-ts]')) {
      el.textContent = this.formatDate(Number(el.dataset.ts));
    }
  }

  // F6: Enter selection mode
  enterSelectionMode() {
    this.selectionMode = true;
    this.selectedIds.clear();
    this.lastSelectedId = null;
    this.render(this.searchInput.value);
    this.notifySelectionChange();
  }

  // F6: Exit selection mode
  exitSelectionMode() {
    this.selectionMode = false;
    this.selectedIds.clear();
    this.lastSelectedId = null;
    this.render(this.searchInput.value);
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

    this.render(this.searchInput.value);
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
    this.render(this.searchInput.value);
    this.notifySelectionChange();
  }

  // F6: Get selected note IDs
  getSelectedIds() {
    return Array.from(this.selectedIds);
  }

  // F6: Pin/Unpin selected notes
  async pinSelected(pinned) {
    const count = this.selectedIds.size;
    if (count === 0) return;
    const ids = this.getSelectedIds();
    try {
      await noteService.pinNotes(ids, pinned);
    } catch (e) {
      console.error('[NotesList] pinSelected failed:', e);
      await dialogService.error({ title: 'Pin Failed', message: e.message || 'Could not update notes.' });
    }
    this.exitSelectionMode();
  }

  // Archive/Unarchive selected notes
  async archiveSelected(archived) {
    const count = this.selectedIds.size;
    if (count === 0) return;
    const ids = this.getSelectedIds();
    try {
      await noteService.archiveNotes(ids, archived);
    } catch (e) {
      console.error('[NotesList] archiveSelected failed:', e);
      await dialogService.error({ title: 'Archive Failed', message: e.message || 'Could not update notes.' });
    }
    this.exitSelectionMode();
  }

  // Farbe mehrerer Notizen setzen
  colorSelected(onColored) {
    if (this.selectedIds.size === 0) return;
    const btn = document.getElementById('batch-color-btn');
    if (colorPicker.isVisible()) {
      colorPicker.hide();
      return;
    }
    const selectedNotes = noteService.getNotes().filter((n) => this.selectedIds.has(n.id));
    const colors = selectedNotes.map((n) => n.color ?? null);
    const sharedColor = colors.length > 0 && colors.every((c) => c === colors[0]) ? colors[0] : null;
    colorPicker.show(btn, sharedColor, async (color) => {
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

  render(searchQuery = '') {
    // Trash view takes priority
    const trashMode = noteService.isTrashMode();
    if (trashMode !== this._inTrashMode) {
      this.container.scrollTop = 0;
      this._inTrashMode = trashMode;
    }
    if (trashMode) {
      this._renderTrashView();
      return;
    }

    // Archive view takes priority (after trash)
    const archiveMode = noteService.isArchiveMode();
    if (archiveMode !== this._inArchiveMode) {
      this.container.scrollTop = 0;
      this._inArchiveMode = archiveMode;
    }
    if (archiveMode) {
      this._renderArchiveView();
      return;
    }

    const currentFolder = noteService.getCurrentFolder();
    if (currentFolder !== this._renderedFolder) {
      this.container.scrollTop = 0;
      this._renderedFolder = currentFolder;
    }
    const html = [];

    if (searchQuery) {
      // Searching: flat results within current folder
      const rawNotes = noteService.searchNotes(searchQuery);
      const notes = this.applySortOption(rawNotes);
      if (notes.length === 0) {
        html.push('<div class="empty-placeholder">No notes found</div>');
      }
      for (const note of notes) {
        html.push(this.renderNoteItem(note));
      }
      this._patch(html);
      return;
    }

    if (currentFolder === null) {
      // Root view: Pinned → Folders → Notes
      this._renderRootView(html);
    } else {
      // Folder view: back header → Pinned → Notes
      this._renderFolderView(html, currentFolder);
    }

    this._patch(html);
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

    const keep = new Set(next);
    for (const el of [...this.container.children]) {
      if (!keep.has(el)) el.remove();
    }
    let cursor = this.container.firstElementChild;
    for (const el of next) {
      if (el === cursor) cursor = cursor.nextElementSibling;
      else this.container.insertBefore(el, cursor);
    }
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

    const sectionBtn = hit('.notes-section-toggle');
    if (sectionBtn) {
      e.stopPropagation();
      this._toggleSection(sectionBtn.dataset.section);
      return;
    }

    if (hit('#folder-back-btn')) {
      noteService.setCurrentFolder(null);
      return;
    }

    const folderMenuBtn = hit('.folder-menu-btn');
    if (folderMenuBtn) {
      e.stopPropagation();
      this._showFolderMenu(folderMenuBtn, folderMenuBtn.dataset.folder);
      return;
    }

    const folderCard = hit('.folder-card');
    if (folderCard) {
      noteService.setCurrentFolder(folderCard.dataset.folder);
      return;
    }

    // Papierkorb und Archiv haben eigene Knöpfe, ihre Einträge lassen sich nicht öffnen
    const item = hit('.note-item:not(.trash-note-item)');
    if (!item) return;
    const id = item.dataset.id;

    // Conflict / deleted-on-server badge click — resolve without opening the note
    const badge = hit('.sync-conflict-badge, .sync-deleted-badge');
    if (badge) {
      e.stopPropagation();
      const isDeleted = badge.classList.contains('sync-deleted-badge');
      const resolution = await dialogService.confirmConflictResolve({ isDeleted });
      if (resolution === null) return;
      try {
        await noteService.resolveConflict(id, resolution);
      } catch (err) {
        await dialogService.error({ title: 'Resolve Failed', message: err.message || String(err) });
      }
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

  _renderSectionHeader(label, key) {
    const collapsed = this._isSectionCollapsed(key);
    return `
      <div class="notes-section-header">
        <span class="notes-section-title">${label}</span>
        <button class="notes-section-toggle btn-icon-small" data-section="${key}" type="button"
          title="${collapsed ? 'Expand' : 'Collapse'} ${label}"
          aria-label="${collapsed ? 'Expand' : 'Collapse'} ${label}" aria-expanded="${!collapsed}">
          <svg width="12" height="12" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2.5" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true" class="notes-section-chevron${collapsed ? ' collapsed' : ''}">
            <polyline points="6 9 12 15 18 9"></polyline>
          </svg>
        </button>
      </div>
    `;
  }

  _toggleSection(key) {
    if (this.collapsedSections.has(key)) {
      this.collapsedSections.delete(key);
    } else {
      this.collapsedSections.add(key);
    }
    localStorage.setItem('noteListCollapsedSections', JSON.stringify([...this.collapsedSections]));
    this.render(this.searchInput.value);
  }

  _renderRootView(html) {
    const rootNotes = noteService.getNotesInCurrentFolder();
    const sortedNotes = this.applySortOption(rootNotes);
    const folders = noteService.getFolders();
    const counts = noteService.getFolderNoteCounts();

    const pinnedNotes = sortedNotes.filter((n) => n.isPinned);
    const unpinnedNotes = sortedNotes.filter((n) => !n.isPinned);

    if (pinnedNotes.length > 0) {
      html.push(this._renderSectionHeader('Pinned', 'pinned'));
      if (!this._isSectionCollapsed('pinned')) {
        for (const note of pinnedNotes) {
          html.push(this.renderNoteItem(note));
        }
      }
    }

    if (folders.length > 0) {
      html.push(this._renderSectionHeader('Folders', 'folders'));
      if (!this._isSectionCollapsed('folders')) {
        for (const folder of folders) {
          html.push(this.renderFolderCard(folder, counts.get(folder.name) ?? 0));
        }
      }
    }

    if (unpinnedNotes.length > 0) {
      const showHeader = pinnedNotes.length > 0 || folders.length > 0;
      if (showHeader) {
        html.push(this._renderSectionHeader('Notes', 'notes'));
      }
      if (!showHeader || !this._isSectionCollapsed('notes')) {
        for (const note of unpinnedNotes) {
          html.push(this.renderNoteItem(note));
        }
      }
    }

    if (pinnedNotes.length === 0 && folders.length === 0 && unpinnedNotes.length === 0) {
      const msg = noteService.firstSyncPending ? 'Syncing…' : 'No notes found';
      html.push(`<div class="empty-placeholder">${msg}</div>`);
    }
  }

  _renderFolderView(html, folderName) {
    const folderNotes = noteService.getNotesInCurrentFolder();
    const sortedNotes = this.applySortOption(folderNotes);

    // Back header
    html.push(`
      <div class="folder-back-header" id="folder-back-btn">
        <svg width="16" height="16" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2.5" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">
          <polyline points="15 18 9 12 15 6"></polyline>
        </svg>
        <span>${this.escapeHtml(folderName)}</span>
      </div>
    `);

    const pinnedNotes = sortedNotes.filter((n) => n.isPinned);
    const unpinnedNotes = sortedNotes.filter((n) => !n.isPinned);

    if (pinnedNotes.length > 0) {
      html.push(this._renderSectionHeader('Pinned', 'pinned'));
      if (!this._isSectionCollapsed('pinned')) {
        for (const note of pinnedNotes) {
          html.push(this.renderNoteItem(note));
        }
      }
    }

    const showNotesHeader = pinnedNotes.length > 0 && unpinnedNotes.length > 0;
    if (showNotesHeader) {
      html.push(this._renderSectionHeader('Notes', 'notes'));
    }

    if (!showNotesHeader || !this._isSectionCollapsed('notes')) {
      for (const note of unpinnedNotes) {
        html.push(this.renderNoteItem(note));
      }
    }

    if (pinnedNotes.length === 0 && unpinnedNotes.length === 0) {
      html.push('<div class="empty-placeholder">This folder is empty</div>');
    }
  }

  _renderTrashView() {
    const notes = noteService.getTrashedNotes();
    const html = [];

    const emptyDisabled = notes.length === 0 ? ' disabled' : '';
    html.push(`
      <div class="folder-back-header" id="trash-back-btn">
        <svg width="16" height="16" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2.5" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">
          <polyline points="15 18 9 12 15 6"></polyline>
        </svg>
        <span>Trash</span>
      </div>
      <div class="trash-header-actions">
        <button class="btn-danger-small trash-empty-btn" id="trash-empty-btn"${emptyDisabled} type="button">Empty Trash</button>
      </div>
    `);

    if (notes.length === 0) {
      html.push('<div class="empty-placeholder">Trash is empty</div>');
    } else {
      const now = Date.now();
      for (const note of notes) {
        const daysLeft = Math.ceil((note.trashedAt + NotesList.TRASH_RETENTION_MS - now) / 86400000);
        const countdown = daysLeft > 0 ? `Deleted in ${daysLeft} day${daysLeft === 1 ? '' : 's'}` : 'Deleting soon';
        html.push(`
          <div class="note-item trash-note-item" data-id="${note.id}" data-folder="${this.escapeHtml(note.folderName ?? '')}">
            <div class="note-item-content">
              <div class="note-item-header">
                <div class="note-item-title">${this.escapeHtml(note.title)}</div>
              </div>
              <div class="note-item-preview">${this._previewHtml(note)}</div>
              <div class="trash-countdown">${countdown}</div>
              <div class="trash-actions">
                <button class="btn-secondary trash-restore-btn" data-id="${note.id}" data-folder="${this.escapeHtml(note.folderName ?? '')}" type="button">Restore</button>
                <button class="btn-danger-small trash-delete-btn" data-id="${note.id}" data-folder="${this.escapeHtml(note.folderName ?? '')}" type="button">Delete permanently</button>
              </div>
            </div>
          </div>
        `);
      }
    }

    this.container.innerHTML = html.join('');
    this._attachTrashHandlers();
  }

  _attachTrashHandlers() {
    const backBtn = this.container.querySelector('#trash-back-btn');
    if (backBtn) {
      backBtn.addEventListener('click', () => noteService.setTrashMode(false));
    }

    const emptyBtn = this.container.querySelector('#trash-empty-btn');
    if (emptyBtn) {
      emptyBtn.addEventListener('click', async () => {
        const confirmed = await dialogService.confirm({
          title: 'Empty Trash',
          message: 'Permanently delete all notes in trash? This cannot be undone.',
          confirmText: 'Empty Trash',
          cancelText: 'Cancel',
          type: 'danger',
        });
        if (!confirmed) return;
        try {
          await noteService.emptyTrash();
        } catch (e) {
          await dialogService.error({ title: 'Empty Trash Failed', message: e.message || String(e) });
        }
      });
    }

    this.container.querySelectorAll('.trash-restore-btn').forEach((btn) => {
      btn.addEventListener('click', async (e) => {
        e.stopPropagation();
        const id = btn.dataset.id;
        const folderName = btn.dataset.folder || null;
        try {
          await noteService.restoreNote(id, folderName);
        } catch (e) {
          await dialogService.error({ title: 'Restore Failed', message: e.message || String(e) });
        }
      });
    });

    this.container.querySelectorAll('.trash-delete-btn').forEach((btn) => {
      btn.addEventListener('click', async (e) => {
        e.stopPropagation();
        const id = btn.dataset.id;
        const folderName = btn.dataset.folder || null;
        const confirmed = await dialogService.confirm({
          title: 'Delete Permanently',
          message: 'Permanently delete this note? This cannot be undone.',
          confirmText: 'Delete',
          cancelText: 'Cancel',
          type: 'danger',
        });
        if (!confirmed) return;
        try {
          await noteService.deleteNotePermanent(id, folderName);
        } catch (e) {
          await dialogService.error({ title: 'Delete Failed', message: e.message || String(e) });
        }
      });
    });
  }

  _renderArchiveView() {
    const notes = noteService.getArchivedNotes();
    const html = [];

    html.push(`
      <div class="folder-back-header" id="archive-back-btn">
        <svg width="16" height="16" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2.5" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">
          <polyline points="15 18 9 12 15 6"></polyline>
        </svg>
        <span>Archive</span>
      </div>
    `);

    if (notes.length === 0) {
      html.push('<div class="empty-placeholder">Archive is empty</div>');
    } else {
      for (const note of notes) {
        html.push(`
          <div class="note-item trash-note-item" data-id="${note.id}" data-folder="${this.escapeHtml(note.folderName ?? '')}">
            <div class="note-item-content">
              <div class="note-item-header">
                <div class="note-item-title">${this.escapeHtml(note.title)}</div>
              </div>
              <div class="note-item-preview">${this._previewHtml(note)}</div>
              <div class="trash-actions">
                <button class="btn-secondary archive-unarchive-btn" data-id="${note.id}" type="button">Unarchive</button>
              </div>
            </div>
          </div>
        `);
      }
    }

    this.container.innerHTML = html.join('');
    this._attachArchiveHandlers();
  }

  _attachArchiveHandlers() {
    const backBtn = this.container.querySelector('#archive-back-btn');
    if (backBtn) {
      backBtn.addEventListener('click', () => noteService.setArchiveMode(false));
    }

    this.container.querySelectorAll('.archive-unarchive-btn').forEach((btn) => {
      btn.addEventListener('click', async (e) => {
        e.stopPropagation();
        const id = btn.dataset.id;
        try {
          await noteService.archiveNotes([id], false);
        } catch (e) {
          await dialogService.error({ title: 'Unarchive Failed', message: e.message || String(e) });
        }
      });
    });
  }

  renderFolderCard(folder, count) {
    const colorPair = folder.color ? getColorPair(folder.color) : null;
    const colorStyle = colorPair ? `style="--nc-l:${colorPair.light};--nc-d:${colorPair.dark}"` : '';
    const colorClass = colorPair ? ' has-color' : '';

    const colorSwatch = folder.color
      ? `<span class="folder-color-swatch" style="background:${folder.color}"></span>`
      : '';

    const localBadge = folder.localOnly
      ? `<span class="folder-local-badge" title="Local only — not synced to server">
           <svg width="12" height="12" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2.5" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">
             <line x1="1" y1="1" x2="23" y2="23"></line>
             <path d="M16.72 11.06A10.94 10.94 0 0 1 19 12.55M5 12.55a10.94 10.94 0 0 1 5.17-2.39M10.71 5.05A16 16 0 0 1 22.56 9M1.42 9a15.91 15.91 0 0 1 4.7-2.88M8.53 16.11a6 6 0 0 1 6.95 0M12 20h.01"></path>
           </svg>
         </span>`
      : '';

    return `
      <div class="folder-card${colorClass}" data-folder="${this.escapeHtml(folder.name)}" ${colorStyle}>
        <div class="folder-card-main">
          <svg class="folder-icon" width="18" height="18" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">
            <path d="M22 19a2 2 0 0 1-2 2H4a2 2 0 0 1-2-2V5a2 2 0 0 1 2-2h5l2 3h9a2 2 0 0 1 2 2z"></path>
          </svg>
          ${colorSwatch}
          <span class="folder-card-name">${this.escapeHtml(folder.name)}</span>
          ${localBadge}
          <span class="folder-card-count">${count}</span>
        </div>
        <button class="folder-menu-btn btn-icon-small" data-folder="${this.escapeHtml(folder.name)}" title="Folder options" type="button" aria-label="Folder options">⋯</button>
      </div>
    `;
  }

  _showFolderMenu(anchorBtn, folderName) {
    if (this._folderMenuCloseHandler) {
      document.removeEventListener('click', this._folderMenuCloseHandler);
      this._folderMenuCloseHandler = null;
    }

    // Second click on the same button that opened the menu just closes it
    const existing = document.querySelector('.folder-options-menu');
    if (existing) {
      const wasSameAnchor = existing._anchorBtn === anchorBtn;
      existing.remove();
      if (wasSameAnchor) return;
    }

    const folder = noteService.getFolders().find((f) => f.name === folderName);
    const isLocalOnly = folder?.localOnly ?? false;

    const menu = document.createElement('div');
    menu.className = 'sort-menu folder-options-menu';
    menu.innerHTML = `
      <div class="sort-menu-item" data-action="rename">Rename</div>
      <div class="sort-menu-item" data-action="color">Set color</div>
      <div class="sort-menu-item" data-action="toggle-local">${isLocalOnly ? 'Include in sync' : 'Make local-only'}</div>
      <div class="sort-menu-separator"></div>
      <div class="sort-menu-item sort-menu-item-danger" data-action="delete">Delete folder</div>
    `;

    menu._anchorBtn = anchorBtn;

    const rect = anchorBtn.getBoundingClientRect();
    menu.style.position = 'fixed';
    menu.style.top = `${rect.bottom + 4}px`;
    menu.style.right = `${window.innerWidth - rect.right}px`;
    document.body.appendChild(menu);

    menu.addEventListener('click', async (e) => {
      const item = e.target.closest('.sort-menu-item');
      if (!item) return;
      menu.remove();
      if (this._folderMenuCloseHandler) {
        document.removeEventListener('click', this._folderMenuCloseHandler);
        this._folderMenuCloseHandler = null;
      }

      switch (item.dataset.action) {
        case 'rename':
          await this._handleRenameFolder(folderName);
          break;
        case 'color':
          await this._handleSetFolderColor(folderName, anchorBtn, folder?.color ?? null);
          break;
        case 'toggle-local':
          try {
            if (isLocalOnly) {
              // Ordner wieder in den Sync aufnehmen — keine Server-Optionswahl nötig
              await noteService.setFolderLocalOnly(folderName, false);
            } else {
              // Phase 3: Nutzer wählt, was mit den Server-Kopien passieren soll
              const choice = await dialogService.confirmFolderExclude({ folderName });
              if (choice === null) break; // Nutzer hat abgebrochen
              await noteService.setFolderLocalOnly(folderName, true, choice === 'remove');
            }
          } catch (err) {
            await dialogService.error({
              title: isLocalOnly ? 'Include in Sync Failed' : 'Make Local-Only Failed',
              message: err.message || String(err),
            });
          }
          break;
        case 'delete':
          await this._handleDeleteFolder(folderName);
          break;
      }
    });

    const closeHandler = (e) => {
      if (!menu.contains(e.target) && e.target !== anchorBtn) {
        menu.remove();
        document.removeEventListener('click', closeHandler);
        this._folderMenuCloseHandler = null;
      }
    };
    this._folderMenuCloseHandler = closeHandler;
    setTimeout(() => document.addEventListener('click', closeHandler), 0);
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

  async _handleSetFolderColor(folderName, anchorBtn, currentColor) {
    colorPicker.show(anchorBtn, currentColor, async (color) => {
      try {
        await noteService.setFolderColor(folderName, color);
      } catch (e) {
        await dialogService.error({ title: 'Color Failed', message: e.message || String(e) });
      }
    });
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
      { value: 'TITLE', label: 'Alphabetical (A→Z)' },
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
    if (this._sortMenuCloseHandler) {
      document.removeEventListener('click', this._sortMenuCloseHandler);
      this._sortMenuCloseHandler = null;
    }

    const existing = document.querySelector('.list-sort-menu');
    if (existing) {
      existing.remove();
      return;
    }

    const menu = document.createElement('div');
    menu.className = 'sort-menu list-sort-menu';
    const dirOptions = [
      { value: 'DESC', label: '↓ Descending' },
      { value: 'ASC', label: '↑ Ascending' },
    ];
    menu.innerHTML =
      NotesList.SORT_OPTIONS.map(
        (opt) => `
        <div class="sort-menu-item ${opt.value === this.sortOption ? 'active' : ''}" data-value="${opt.value}">
          ${opt.value === this.sortOption ? '● ' : '○ '}${opt.label}
        </div>
      `,
      ).join('') +
      '<div class="sort-menu-separator"></div>' +
      dirOptions
        .map(
          (d) => `
        <div class="sort-menu-item ${d.value === this.sortDirection ? 'active' : ''}" data-direction="${d.value}">
          ${d.value === this.sortDirection ? '● ' : '○ '}${d.label}
        </div>
      `,
        )
        .join('');

    const rect = this.sortBtn.getBoundingClientRect();
    menu.style.position = 'fixed';
    menu.style.top = `${rect.bottom + 4}px`;
    menu.style.right = `${window.innerWidth - rect.right}px`;

    document.body.appendChild(menu);

    menu.addEventListener('click', (e) => {
      const item = e.target.closest('.sort-menu-item');
      if (!item) return;
      if (item.dataset.direction) {
        this.sortDirection = item.dataset.direction;
        localStorage.setItem('noteListSortDirection', this.sortDirection);
      } else {
        this.sortOption = item.dataset.value;
        localStorage.setItem('noteListSortOption', this.sortOption);
      }
      this._updateSortBtnState();
      this.render(this.searchInput.value);
      menu.remove();
      if (this._sortMenuCloseHandler) {
        document.removeEventListener('click', this._sortMenuCloseHandler);
        this._sortMenuCloseHandler = null;
      }
    });

    const closeHandler = (e) => {
      if (!menu.contains(e.target) && e.target !== this.sortBtn) {
        menu.remove();
        document.removeEventListener('click', closeHandler);
        this._sortMenuCloseHandler = null;
      }
    };
    this._sortMenuCloseHandler = closeHandler;
    setTimeout(() => document.addEventListener('click', closeHandler), 0);
  }

  _updateSortBtnState() {
    const isDefault = this.sortOption === 'UPDATED_AT' && this.sortDirection === 'DESC';
    this.sortBtn.classList.toggle('active', !isDefault);
    const label = NotesList.SORT_OPTIONS.find((o) => o.value === this.sortOption)?.label ?? 'Last modified';
    const dirLabel = this.sortDirection === 'ASC' ? '↑' : '↓';
    this.sortBtn.title = `Sort: ${label} ${dirLabel}`;
  }

  renderNoteItem(note) {
    const date = this.formatDate(editedAt(note));
    const isActive = note.id === this.selectedId && !this.selectionMode;
    const isSelected = this.selectedIds.has(note.id);
    const pinIcon = note.isPinned
      ? `<svg class="pin-icon" width="12" height="12" viewBox="0 0 24 24" fill="currentColor" stroke="none" aria-label="Pinned">
           <path d="M5 17h14v-1.76a2 2 0 0 0-1.11-1.79l-1.78-.9A2 2 0 0 1 15 10.76V6h1a2 2 0 0 0 0-4H8a2 2 0 0 0 0 4h1v4.76a2 2 0 0 1-1.11 1.79l-1.78.9A2 2 0 0 0 5 15.24Z"/>
           <line x1="12" y1="17" x2="12" y2="22" stroke="currentColor" stroke-width="2"/>
         </svg>`
      : '';

    const colorPair = getColorPair(note.color);
    const colorStyle = colorPair ? `style="--nc-l:${colorPair.light};--nc-d:${colorPair.dark}"` : '';

    let classes = 'note-item';
    if (isActive) classes += ' selected';
    if (isSelected) classes += ' multi-selected';
    if (colorPair) classes += ' has-color';

    const typeIcon =
      note.noteType === 'CHECKLIST'
        ? `<svg class="note-type-icon" width="16" height="16" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round">
           <polyline points="9 11 12 14 22 4"></polyline>
           <path d="M21 12v7a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2V5a2 2 0 0 1 2-2h11"></path>
         </svg>`
        : `<svg class="note-type-icon" width="16" height="16" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round">
           <path d="M14 2H6a2 2 0 0 0-2 2v16a2 2 0 0 0 2 2h12a2 2 0 0 0 2-2V8z"></path>
           <polyline points="14 2 14 8 20 8"></polyline>
           <line x1="16" y1="13" x2="8" y2="13"></line>
           <line x1="16" y1="17" x2="8" y2="17"></line>
           <polyline points="10 9 9 9 8 9"></polyline>
         </svg>`;

    return `
      <div class="${classes}" data-id="${note.id}" ${colorStyle}>
        ${
          this.selectionMode
            ? `<div class="note-item-checkbox">
            ${
              isSelected
                ? `<svg width="18" height="18" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2.5" stroke-linecap="round" stroke-linejoin="round">
                   <rect x="3" y="3" width="18" height="18" rx="3" ry="3" fill="currentColor" stroke="currentColor"/>
                   <polyline points="9 12 11 14 15 10" stroke="white" stroke-width="2.5"/>
                 </svg>`
                : `<svg width="18" height="18" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round">
                   <rect x="3" y="3" width="18" height="18" rx="3" ry="3"/>
                 </svg>`
            }
          </div>`
            : ''
        }
        <div class="note-item-content">
          <div class="note-item-header">
            ${typeIcon}
            <div class="note-item-title">${this.escapeHtml(note.title)}</div>
            ${note.syncStatus === 'CONFLICT' ? `<span class="sync-conflict-badge" title="Sync conflict — click to resolve">⚡</span>` : ''}
            ${note.syncStatus === 'DELETED_ON_SERVER' ? `<span class="sync-deleted-badge" title="Deleted on server">🗑</span>` : ''}
          </div>
          <div class="note-item-preview">${this._previewHtml(note)}</div>
          <div class="note-item-meta">${pinIcon}<span class="note-item-date" data-ts="${editedAt(note)}">${date}</span></div>
        </div>
      </div>
    `;
  }

  /**
   * Vorschau-HTML, je Notiz-Objekt gemerkt: Markdown + DOMPurify sind der teure Teil von render().
   * noteService ersetzt geänderte Notizen durch neue Objekte, deshalb veraltet der Cache nicht.
   */
  _previewHtml(note) {
    let html = this._previewCache.get(note);
    if (html === undefined) {
      html = this.getPreviewLines(note)
        .map((line) => {
          const text = note.noteType === 'CHECKLIST' ? this.escapeHtml(line) : this.renderPreviewLine(line);
          return `<div class="preview-line">${text}</div>`;
        })
        .join('');
      this._previewCache.set(note, html);
    }
    return html;
  }

  /**
   * Generate up to 3 preview lines for a note.
   */
  getPreviewLines(note) {
    if (note.noteType === 'CHECKLIST' && note.checklistItems) {
      return this.getChecklistPreviewLines(note.checklistItems, note.checklistSortOption);
    }

    if (!note.content || !note.content.trim()) {
      return ['Empty note'];
    }

    const lines = imagePreviewText(flattenTableRows(note.content))
      .split('\n')
      .map((line) => line.trim())
      .filter((line) => line.length > 0);

    return lines.slice(0, 3).map((line) => (line.length > 120 ? `${line.substring(0, 120)}…` : line));
  }

  getChecklistPreviewLines(items, sortOption) {
    if (!items || items.length === 0) {
      return ['Empty checklist'];
    }

    // Unterpunkte: gruppenweise wie im Editor (Android ChecklistSorter), Unterpunkte bleiben beim Oberpunkt
    const sorted = sortGroups(items, sortOption || 'MANUAL');

    const total = sorted.length;
    const checked = sorted.filter((item) => item.isChecked).length;

    const previewItems = sorted.slice(0, 3).map((item) => {
      const icon = item.isChecked ? '☑' : '☐';
      const text = item.text.length > 100 ? `${item.text.substring(0, 100)}…` : item.text;
      // Unterpunkte: Geviert-Leerzeichen, wird anders als ein Leerzeichen im HTML nicht zusammengefasst
      const indent = (item.indentationLevel ?? 0) > 0 ? '\u2003' : '';
      return `${indent}${icon} ${text}`;
    });

    if (total > 3) {
      previewItems.push(`${checked}/${total} completed`);
    }

    return previewItems;
  }

  formatDate(timestamp) {
    if (!timestamp) return '';

    const date = new Date(timestamp);
    const now = new Date();
    const diffMs = now - date;
    const diffMins = Math.floor(diffMs / 60000);
    const diffHours = Math.floor(diffMs / 3600000);
    const diffDays = Math.floor(diffMs / 86400000);

    if (diffMins < 1) return 'Just now';
    if (diffMins < 60) return `${diffMins}m ago`;
    if (diffHours < 24) return `${diffHours}h ago`;
    if (diffDays < 7) return `${diffDays}d ago`;

    return date.toLocaleDateString('en-US', {
      day: '2-digit',
      month: '2-digit',
      year: 'numeric',
    });
  }

  escapeHtml(text) {
    const div = document.createElement('div');
    div.textContent = text;
    return div.innerHTML;
  }

  renderPreviewLine(line) {
    const withImagePlaceholders = line.replace(/!\[([^\]]*)\]\([^)]*\)/g, (_, alt) => `🖼 ${alt}`.trim());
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
    this.render(this.searchInput.value);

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
