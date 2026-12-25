import { undo as cmUndo } from '@codemirror/commands';
import { markdown, markdownLanguage } from '@codemirror/lang-markdown';
import { EditorState } from '@codemirror/state';
import { EditorView, keymap } from '@codemirror/view';
import { writeHtml, writeText } from '@tauri-apps/plugin-clipboard-manager';
import { open } from '@tauri-apps/plugin-dialog';
import { basicSetup } from 'codemirror';
import DOMPurify from 'dompurify';
import { Marked } from 'marked';
import { dialogService } from '../services/DialogService.js';
import noteService, { editedAt } from '../services/noteService.js';
import { assetUrl, attachImage, exportToCalendar, getAssetDataUrl, getServerVersion } from '../services/tauri.js';
import { pickColor } from '../utils/ColorPicker.js';
import { buildCalendarPayload, buildCalendarPayloadForItem } from '../utils/calendarExport.js';
import {
  byOrder,
  finishDrag,
  groupRange,
  inCheckedSection,
  indent,
  levelForNewRowAfter,
  move,
  openRowCount,
  outdent,
  remove,
  sortGroups,
  toggle,
  withoutBlank,
} from '../utils/checklistNesting.js';
import { errorText } from '../utils/errorText.js';
import { pickFolder } from '../utils/folderMenu.js';
import { icon } from '../utils/icons.js';
import { computeImageRewrite, IMAGE_REGEX, parseImageAlt } from '../utils/imageAltTokens.js';
import { markdownHighlightExtensions } from '../utils/markdownHighlight.js';
import { tolerantTables } from '../utils/markdownTable.js';
import {
  applyBold,
  applyChecklist,
  applyCode,
  applyHeading,
  applyImage,
  applyItalic,
  applyLink,
  applyList,
  applyStrikethrough,
  applyTable,
} from '../utils/markdownToolbar.js';
import { onRightClick, openMenu } from '../utils/menu.js';
import { tint } from '../utils/noteColors.js';
import { collectAssetNames, markdownToShareHtml, noteToMarkdown, noteToPlainText } from '../utils/noteShare.js';
import { noteStats } from '../utils/noteStats.js';
import { UndoStack } from '../utils/UndoStack.js';
import { showImageMenu } from './ImageActionsMenu.js';
import { imageViewerDialog } from './ImageViewerDialog.js';

/** Autosave debounce delay in milliseconds (matches Android app: 3 seconds) */
const AUTOSAVE_DEBOUNCE_MS = 3000;

/** Base64 data-URL budget for share/copy (~8MB — base64 is ≈1.33x the underlying file size).
 *  Assets past the budget degrade to a `[🖼 alt]` text placeholder instead of bloating the
 *  clipboard payload. */
const SHARE_DATA_URL_BUDGET = 8 * 1024 * 1024;

/** Matches a `.assets/<name>` image href (the second capture group of IMAGE_REGEX, standalone). */
const ASSET_HREF_REGEX = /^\.assets\/([A-Za-z0-9][A-Za-z0-9._-]*)$/;

function assetNameFrom(href) {
  return ASSET_HREF_REGEX.exec(href || '')?.[1] ?? null;
}

function escapeAttr(str) {
  return String(str).replace(/&/g, '&amp;').replace(/"/g, '&quot;').replace(/</g, '&lt;').replace(/>/g, '&gt;');
}

/** Knöpfe der Leiste: #md-btn-<Name>. */
const FORMATS = {
  bold: applyBold,
  italic: applyItalic,
  strikethrough: applyStrikethrough,
  heading: applyHeading,
  code: applyCode,
  link: applyLink,
  list: applyList,
  checklist: applyChecklist,
  table: applyTable,
};

const format = (apply) => (view) => {
  apply(view);
  return true;
};
const nothing = () => true;

/**
 * Kürzel im Text, sie gehen denen von basicSetup vor. Strg+I markierte dort erst den ganzen Absatz, und
 * Strg+F, F3, Strg+G, Strg+Alt+G und Strg+Umschalt+M öffneten Leisten von CodeMirror in der Notiz.
 */
const TEXT_KEYS = keymap.of([
  { key: 'Mod-b', run: format(applyBold) },
  { key: 'Mod-i', run: format(applyItalic) },
  ...['Mod-f', 'F3', 'Mod-g', 'Mod-Alt-g', 'Mod-Shift-m'].map((key) => ({ key, run: nothing, shift: nothing })),
]);

/** Hinweise über dem Titel: [Überschrift, Erklärung, Knöpfe als [Wahl, Text], der erste ist der sichere]. */
const NOTICES = {
  failed: ['This note could not be saved', 'Your text stays open here, nothing is lost.', [['retry', 'Try again']]],
  deleted: [
    'Deleted on another device',
    'The note is gone from the server but still on this computer.',
    [
      ['keep', 'Keep note'],
      ['discard', 'Delete here too'],
    ],
  ],
  conflict: [
    'Changed on another device',
    'This note was edited here and somewhere else. Pick the version to keep. Until then it is not synced.',
    [
      ['keep_mine', 'Keep mine'],
      ['use_server', 'Use server version'],
      ['compare', 'Compare'],
    ],
  ],
};

const SORT_OPTIONS = [
  ['MANUAL', 'Manual (drag and drop)'],
  ['UNCHECKED_FIRST', 'Open first'],
  ['UNCHECKED_FIRST_ALPHABETICAL', 'Open first, A to Z'],
  ['CHECKED_FIRST', 'Done first'],
  ['ALPHABETICAL_ASC', 'A to Z'],
  ['ALPHABETICAL_DESC', 'Z to A'],
];

const isReadOnly = (note) => !!(note.trashedAt || note.archivedAt);

/** Steht in beiden dasselbe? Dann muss der Editor nicht neu laden und Cursor und Verlauf bleiben. */
const sameContent = (a, b) => {
  const key = (n) => [
    n.title,
    n.content,
    n.checklistSortOption,
    // Der gerade angelegte leere Eintrag wird nie gespeichert und zählt nicht
    byOrder(n.checklistItems ?? [])
      .filter((i) => i.text.trim())
      .map((i) => [i.id, i.text, i.isChecked, i.indentationLevel ?? 0]),
  ];
  return JSON.stringify(key(a)) === JSON.stringify(key(b));
};

/** IMAGE_REGEX matches seen so far, reset per `updatePreview()` call. Counted while walking the
 *  tokens and not while rendering: links in code render no image, but computeImageRewrite() counts
 *  them in the raw text. */
let previewImageLinks = 0;
const HOLDS_IMAGE_LINKS = new Set(['image', 'code', 'codespan', 'html']);

/** Own Marked instance (not the global `marked.use()`) so NotesList.renderPreviewLine, which
 *  imports the default export, stays untouched. Renders `.assets/<name>` images without a
 *  `src` — DOMPurify's default ALLOWED_URI_REGEXP doesn't know the `snasset:` scheme and would
 *  strip it; `src` is set after sanitizing instead (see updatePreview()). External image URLs
 *  fall through to the default renderer (`return false`). */
const previewMarked = new Marked(tolerantTables).use({
  walkTokens(token) {
    if (!HOLDS_IMAGE_LINKS.has(token.type)) return;
    token.ordinal = previewImageLinks;
    previewImageLinks += [...token.raw.matchAll(IMAGE_REGEX)].length;
  },
  renderer: {
    image({ href, text, ordinal }) {
      const name = assetNameFrom(href);
      if (!name) return false;
      const { cleanAlt, sizePercent, align } = parseImageAlt(text || '');
      const sizeFactor = sizePercent / 100;
      const style =
        align === 'inline'
          ? ` style="height:${sizeFactor * 2}em;max-width:${sizeFactor * 8}em"`
          : ` style="width:${sizePercent}%"`;
      return (
        `<img data-asset="${escapeAttr(name)}" data-ordinal="${ordinal}" data-size="${sizePercent}" ` +
        `data-align="${align}" alt="${escapeAttr(cleanAlt)}" class="md-img md-img--${align}"${style}>`
      );
    },
  },
});

/** Für Vorschau und Druck: Erledigtes durchstreichen, die Unteraufgaben nicht. */
function strikeDone(root) {
  for (const box of root.querySelectorAll('li > input, li > p > input')) {
    // marked setzt ein Leerzeichen hinter das Kästchen, den Abstand macht das CSS
    if (box.nextSibling?.nodeType === Node.TEXT_NODE) box.nextSibling.data = box.nextSibling.data.trimStart();
    if (!box.checked) continue;
    const done = document.createElement('s');
    while (box.nextSibling && !/^(UL|OL|P)$/.test(box.nextSibling.nodeName)) done.append(box.nextSibling);
    box.after(done);
  }
}

/**
 * Note Editor Component
 */
export class NoteEditor {
  constructor() {
    this.container = document.getElementById('editor-container');
    this.editorDiv = document.getElementById('editor');
    this.previewDiv = document.getElementById('preview');
    this.titleInput = document.getElementById('note-title');
    this.metaEl = document.getElementById('note-meta');
    this.noticeEl = document.getElementById('note-notice');
    this.bar = this.container?.querySelector('.editor-bar');
    this.menuBtn = document.getElementById('note-menu-btn');
    this.previewToggleBtn = document.getElementById('preview-toggle-btn');
    this.checklistContainer = document.getElementById('checklist-container');
    this.placeholderDiv = document.getElementById('no-note-selected');
    this.undoBtn = document.getElementById('undo-btn');
    this.colorBtn = document.getElementById('note-color-btn');
    this.restoreBtn = document.getElementById('restore-btn');
    this.mdToolbar = document.getElementById('markdown-toolbar');

    this.editorView = null;
    this.currentNote = null;
    this.saveTimeout = null;
    this.autosave = true;
    this.onCloseCallback = null;
    this.showPreview = false;
    // Archiv und Papierkorb: ansehen und zurückholen, nicht bearbeiten
    this.readOnly = false;
    // Während die Notiz offen war, wurde sie anderswo gelöscht
    this._deleted = false;
    this._saveError = null;

    // Undo/Redo stack (used for checklist notes and title changes)
    this._undoStack = new UndoStack(50);
    // Debounce timer for checklist text – we don't want a snapshot per keystroke
    this._undoPushTimer = null;
    // Debounce timer for local sidebar updates (title + preview refresh)
    this._localUpdateTimer = null;
    // True when the user has made changes that haven't been persisted to the server yet
    this._isDirty = false;
    this._edits = 0;
    // Warm cache of asset name → data URL for the current note, so selection-copy (synchronous
    // clipboard event) doesn't need to await IPC. Cleared per loadNote() — content-addressed
    // names never go stale, this is purely to bound memory across note switches.
    this._assetDataUrls = new Map();
    // Names currently being fetched by _warmAssetDataUrls(), so back-to-back calls (updatePreview
    // runs on every keystroke) don't fire duplicate IPC requests for the same asset.
    this._warmingAssets = new Set();

    this.defaultOpenMode = 'edit';
    this.imageCompressionMode = 'compressed';
    this.defaultImageSizePercent = 50;

    this.init();
  }

  init() {
    // Title input handler
    this.titleInput.addEventListener('input', () => {
      if (!this.currentNote) return;
      // Der Titel bricht um, hat aber nur eine Zeile: eingefügte Umbrüche werden Leerzeichen
      if (this.titleInput.value.includes('\n')) {
        const caret = this.titleInput.selectionStart;
        this.titleInput.value = this.titleInput.value.replaceAll('\n', ' ');
        this.titleInput.setSelectionRange(caret, caret);
      }
      this.currentNote.title = this.titleInput.value;
      this._fitTextareas([this.titleInput]);
      this._schedulePushSnapshot();
      this._scheduleLocalUpdate();
      this.scheduleSave();
    });

    // F1: Enter im Title → Fokus auf Content / erstes Checklist-Item
    this.titleInput.addEventListener('keydown', (e) => {
      if (e.key !== 'Enter') return;
      e.preventDefault();
      // Strg+Enter legt einen Eintrag an, siehe unten
      if (e.ctrlKey || e.metaKey) return;
      if (this.currentNote?.noteType === 'CHECKLIST') {
        const firstItem = this.checklistContainer.querySelector('.checklist-item-text');
        if (firstItem) firstItem.focus();
        else this.addChecklistItem();
      } else if (!this.showPreview) {
        this.editorView?.focus();
      }
    });

    this.menuBtn?.addEventListener('click', () => this.showNoteMenu());
    this.restoreBtn?.addEventListener('click', () => this.handleRestore());
    this.previewToggleBtn.addEventListener('click', () => this.togglePreview());
    this.noticeEl?.addEventListener('click', (e) => {
      const choice = e.target.closest('[data-choice]')?.dataset.choice;
      if (choice) this._decide(choice);
    });

    // Preview images: left-click opens the viewer, right-click opens the size/position/description
    // menu. Both delegate off `.md-img` (missing-asset placeholders are plain divs, not images, so
    // they're naturally excluded).
    this.previewDiv.addEventListener('click', (e) => {
      const img = e.target.closest('.md-img');
      if (!img) return;
      // A drag-select that ends on top of an image must not open the viewer — that would
      // destroy the just-made selection before the user can Ctrl+C it.
      if (!window.getSelection()?.isCollapsed) return;
      imageViewerDialog.show(img.dataset.asset, img.alt);
    });

    this.previewDiv.addEventListener('keydown', (e) => {
      if (e.key !== 'Enter' || !e.target.matches('.md-img')) return;
      e.preventDefault();
      imageViewerDialog.show(e.target.dataset.asset, e.target.alt);
    });

    this.previewDiv.addEventListener('contextmenu', (e) => {
      const img = e.target.closest('.md-img');
      if (!img) return;
      const image = {
        assetName: img.dataset.asset,
        sizePercent: Number(img.dataset.size),
        align: img.dataset.align,
        cleanAlt: img.alt,
        ordinal: Number(img.dataset.ordinal),
      };
      const onChange = this.readOnly ? null : (state) => this._applyImageRewrite(state);
      onRightClick(e, (point) => showImageMenu(img, image, onChange, point));
    });

    // Selection-copy: rewrite `.md-img` sources from `snasset:` (app-only) to the warm data-URL
    // cache before letting the copy through, so pasted selections carry real images instead of
    // a src no external app can resolve. Falls through to native serialization when the
    // selection contains no images (no regression surface for plain-text copies).
    this.previewDiv.addEventListener('copy', (e) => {
      const sel = window.getSelection();
      if (!sel || sel.rangeCount === 0 || sel.isCollapsed) return;
      const fragment = sel.getRangeAt(0).cloneContents();
      if (!fragment.querySelector('img[data-asset]')) return;

      for (const img of fragment.querySelectorAll('img[data-asset]')) {
        const dataUrl = this._assetDataUrls.get(img.dataset.asset);
        if (dataUrl) {
          const alt = img.alt;
          for (const attr of [...img.attributes]) {
            if (attr.name === 'class' || attr.name.startsWith('data-')) img.removeAttribute(attr.name);
          }
          img.setAttribute('src', dataUrl);
          img.setAttribute('alt', alt);
          img.setAttribute('style', 'max-width:100%');
        } else {
          img.replaceWith(document.createTextNode(img.alt ? `[🖼 ${img.alt}]` : '[🖼]'));
        }
      }

      const holder = document.createElement('div');
      holder.appendChild(fragment);
      e.clipboardData.setData('text/html', holder.innerHTML);
      e.clipboardData.setData('text/plain', sel.toString());
      e.preventDefault();
    });

    // Breite oder Schriftgröße geändert (Fenster, Seitenleiste, Sichtbarwerden): Zeilen brechen anders um
    let size = '';
    new ResizeObserver(([{ contentRect }]) => {
      const now = `${Math.round(contentRect.width)}/${Math.round(contentRect.height)}`;
      if (now === size || !contentRect.width) return;
      size = now;
      this._fitTextareas([this.titleInput, ...this.checklistContainer.querySelectorAll('.checklist-item-text')]);
    }).observe(this.metaEl);

    this.undoBtn.addEventListener('click', () => this._handleUndo());

    // Color button
    this.colorBtn?.addEventListener('click', () => {
      if (!this.currentNote) return;
      pickColor(this.colorBtn, this.currentNote.color, async (color) => {
        this.currentNote.color = color;
        this._markDirty();
        this._updateColor();
        await this.flush();
      });
    });

    for (const [name, apply] of Object.entries(FORMATS)) {
      document.getElementById(`md-btn-${name}`)?.addEventListener('click', () => this._format(apply));
    }
    document.getElementById('md-btn-image')?.addEventListener('click', () => this._insertImage());

    setInterval(() => this._updateMeta(), 60000);

    // Ctrl+Z / Ctrl+Shift+Z keyboard shortcut
    document.addEventListener('keydown', (e) => {
      if (!(e.ctrlKey || e.metaKey)) return;
      if (e.key === 'z' && !e.shiftKey) {
        // Only intercept when a note is loaded
        if (!this.currentNote) return;
        // Im Suchfeld gilt es dem Suchtext, und hinter den Einstellungen ist die Notiz nicht zu sehen
        if (e.target.closest?.('.sidebar') || document.querySelector('.show-settings')) return;
        if (this.currentNote.noteType === 'CHECKLIST') {
          e.preventDefault();
          this._handleUndo();
        }
        // For text notes: let CodeMirror handle it natively (its own Ctrl+Z)
      }
      if (e.key === 'Enter' && !e.shiftKey) {
        if (this.currentNote?.noteType !== 'CHECKLIST') return;
        if (!e.target.closest('.checklist-container, .note-title')) return;
        e.preventDefault();
        this.addChecklistItem();
      }
    });
  }

  _format(apply) {
    if (this.editorView && !this.showPreview) apply(this.editorView);
  }

  /** Opens a native file picker, processes the chosen image, and inserts it at the cursor. */
  async _insertImage() {
    if (!this.editorView) return;
    try {
      const path = await open({
        multiple: false,
        filters: [{ name: 'Images', extensions: ['jpg', 'jpeg', 'png', 'webp', 'gif'] }],
      });
      if (!path) return;
      const name = await attachImage(path, this.imageCompressionMode);
      applyImage(this.editorView, `.assets/${name}`, this.defaultImageSizePercent);
    } catch (error) {
      console.error('Failed to insert image:', error);
      await dialogService.error({ title: 'Image not inserted', message: error.message || String(error) });
    }
  }

  initEditor() {
    if (this.editorView) {
      this.editorView.destroy();
    }

    const startState = EditorState.create({
      doc: this.currentNote?.content || '',
      extensions: [
        TEXT_KEYS,
        basicSetup,
        // Mit Tabellen, Aufgaben und Durchgestrichenem, wie die Vorschau
        markdown({ base: markdownLanguage }),
        ...markdownHighlightExtensions,
        EditorView.lineWrapping,
        EditorView.contentAttributes.of({ 'aria-label': 'Note text' }),
        // Leiste und Hinweis liegen über dem Text, der darunter durchscrollt
        EditorView.scrollMargins.of(() => ({
          top: this.bar.offsetHeight + 6 + this.noticeEl.offsetHeight,
          bottom: 48,
        })),
        EditorView.updateListener.of((update) => {
          if (update.docChanged && this.currentNote) {
            this.currentNote.content = update.state.doc.toString();
            this._scheduleLocalUpdate();
            this.scheduleSave();
            if (this.showPreview) {
              if (this._previewTimer) clearTimeout(this._previewTimer);
              this._previewTimer = setTimeout(() => this.updatePreview(), 200);
            }
          }
        }),
      ],
    });

    this.editorView = new EditorView({
      state: startState,
      parent: this.editorDiv,
    });
  }

  togglePreview() {
    this.showPreview = !this.showPreview;
    if (this.showPreview) this.updatePreview();
    this._updateView();
    if (!this.showPreview) this.editorView?.focus();
  }

  /** Eintragsliste, Textfeld oder Vorschau, und dazu die passenden Knöpfe in der Leiste. */
  _updateView() {
    const { noteType, trashedAt } = this.currentNote;
    const list = noteType === 'CHECKLIST';
    const editing = !list && !this.showPreview;
    this.checklistContainer.classList.toggle('hidden', !list);
    this.previewDiv.classList.toggle('hidden', list || !this.showPreview);
    this.editorDiv.classList.toggle('hidden', !editing);
    this.mdToolbar?.classList.toggle('hidden', !editing);

    this.previewToggleBtn.hidden = list || this.readOnly;
    const label = this.showPreview ? 'Edit' : 'Preview';
    this.previewToggleBtn.innerHTML = icon(this.showPreview ? 'pen' : 'eye');
    this.previewToggleBtn.title = label;
    this.previewToggleBtn.setAttribute('aria-label', label);

    this.titleInput.readOnly = this.readOnly;
    if (this.colorBtn) this.colorBtn.hidden = this.readOnly;
    if (this.menuBtn) this.menuBtn.hidden = this.readOnly;
    if (this.restoreBtn) {
      this.restoreBtn.hidden = !this.readOnly;
      this.restoreBtn.textContent = trashedAt ? 'Restore' : 'Unarchive';
    }
    this._updateUndoButton();
  }

  /** Renders the preview synchronously — text and images appear together, no IPC round-trip.
   *  Images load natively through the `snasset:` custom protocol (parallel, cached by the
   *  webview) after the sanitized HTML is in the DOM; see previewMarked's image renderer. */
  updatePreview() {
    previewImageLinks = 0;
    const html = previewMarked.parse(this.currentNote?.content ?? '');
    // Bilder laden erst nach dem Einsetzen: bis dahin die Höhe halten, sonst springt die Ansicht
    this.previewDiv.style.minHeight = `${this.previewDiv.offsetHeight}px`;
    this.previewDiv.innerHTML = DOMPurify.sanitize(html);

    const loading = [...this.previewDiv.querySelectorAll('img[data-asset]')].map(
      (img) =>
        new Promise((done) => {
          img.addEventListener('load', done, { once: true });
          img.addEventListener(
            'error',
            () => {
              this._showMissingAssetPlaceholder(img);
              done();
            },
            { once: true },
          );
          img.tabIndex = 0;
          img.src = assetUrl(img.dataset.asset);
        }),
    );
    Promise.all(loading).then(() => {
      this.previewDiv.style.minHeight = '';
    });

    strikeDone(this.previewDiv);
    this._warmAssetDataUrls();
  }

  /** Fire-and-forget: pre-fetches data URLs for every image in the current preview into
   *  `_assetDataUrls`, so the synchronous `copy` listener above never has to await IPC. */
  async _warmAssetDataUrls() {
    const noteId = this.currentNote?.id;
    for (const img of this.previewDiv.querySelectorAll('img[data-asset]')) {
      const name = img.dataset.asset;
      if (this._assetDataUrls.has(name) || this._warmingAssets.has(name)) continue;
      this._warmingAssets.add(name);
      const dataUrl = await getAssetDataUrl(name).catch(() => null);
      this._warmingAssets.delete(name);
      if (this.currentNote?.id !== noteId) return; // note switched mid-fetch
      if (dataUrl) this._assetDataUrls.set(name, dataUrl);
    }
  }

  /** Missing asset (not yet synced, deleted locally, or a manually typed link): swap the `<img>`
   *  for a placeholder with the broken-image icon + alt text, mirroring Android's ImagePlaceholder.
   *  `error` doesn't bubble, so this is wired per-image in updatePreview() rather than delegated. */
  _showMissingAssetPlaceholder(img) {
    const placeholder = document.createElement('div');
    placeholder.className = 'md-img-missing';
    placeholder.innerHTML = `
      <svg width="20" height="20" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">
        <path d="M3 3l18 18M10.5 10.5a2 2 0 0 0 2.83 2.83M21 15V5a2 2 0 0 0-2-2H8m-5 4v10a2 2 0 0 0 2 2h13"/>
      </svg>
      <span></span>
    `;
    placeholder.querySelector('span').textContent = img.alt || 'Image not available';
    img.replaceWith(placeholder);
  }

  /** Right-click menu callback: rewrites the note's `ordinal`-th image link in place and lets
   *  the existing updateListener (docChanged) pick up content-update/autosave/preview-refresh —
   *  no separate save path needed. Silent no-op if the text shifted since the menu opened
   *  (computeImageRewrite returns null on ordinal/asset-name mismatch). */
  _applyImageRewrite({ assetName, ordinal, sizePercent, align, cleanAlt }) {
    if (!this.editorView) return;
    const content = this.editorView.state.doc.toString();
    const rewrite = computeImageRewrite(content, ordinal, assetName, sizePercent, align, cleanAlt);
    if (!rewrite) return;
    this.editorView.dispatch({ changes: rewrite });
  }

  // F2: Render checklist with sorting and separator
  // Zeilen werden nach Item-ID wiederverwendet und nur angepasst, nicht neu gebaut: Fokus, Cursor,
  // Scrollposition und Texthöhen bleiben erhalten. Vorher ging nach jedem Neuaufbau der Fokus
  // verloren (Tippen landete im Nichts) und die Liste sprang beim Abhaken.
  renderChecklist() {
    if (!this.currentNote?.checklistItems) {
      return;
    }

    const sortOption = this.currentNote.checklistSortOption || 'UNCHECKED_FIRST';
    const items = this.sortChecklistItems(this.currentNote.checklistItems, sortOption);

    const box = this.checklistContainer;
    const active = document.activeElement;
    const existing = new Map([...box.querySelectorAll('.checklist-item')].map((el) => [el.dataset.itemId, el]));
    const toFit = [];
    const rows = items.map((item) => {
      let row = existing.get(item.id);
      existing.delete(item.id);
      if (!row) {
        row = this._fromHtml(this.renderChecklistItem(item));
        if (!this.readOnly) this._bindChecklistRow(row, item.id);
        toFit.push(row);
      } else if (this._syncRow(row, item)) {
        toFit.push(row);
      }
      return row;
    });
    for (const row of existing.values()) row.remove();
    for (const heading of box.querySelectorAll('.checklist-heading')) heading.remove();

    // Unterpunkte: der Abschnitt einer Zeile ist der Zustand ihres Oberpunkts; abgehakte Unterpunkte
    // offener Oberpunkte stehen über dem Trenner (Android-Parität, ChecklistNesting.openRowCount).
    const open = openRowCount(items);
    const done = items.length - open;
    const heading = (text) => this._fromHtml(`<h2 class="checklist-heading">${text}</h2>`);
    const add = this.readOnly ? [] : [box.querySelector('#add-checklist-item') ?? this._createAddItemButton()];
    const doneHeading = done > 0 ? [heading(`${done} done`)] : [];
    let next = [...rows, ...add];
    if (['MANUAL', 'UNCHECKED_FIRST', 'UNCHECKED_FIRST_ALPHABETICAL'].includes(sortOption)) {
      next = [...rows.slice(0, open), ...add, ...doneHeading, ...rows.slice(open)];
    } else if (sortOption === 'CHECKED_FIRST') {
      const openHeading = done > 0 && open > 0 ? [heading(`${open} open`)] : [];
      next = [...doneHeading, ...rows.slice(0, done), ...openHeading, ...rows.slice(done), ...add];
    }

    let at = box.firstElementChild;
    for (const el of next) {
      if (el === at) at = at.nextElementSibling;
      else box.insertBefore(el, at);
    }
    // Verschieben im DOM nimmt den Fokus weg: zurückgeben, ohne dorthin zu scrollen
    if (active !== document.activeElement && box.contains(active)) active.focus({ preventScroll: true });
    this._fitTextareas(toFit.map((row) => row.querySelector('.checklist-item-text')));
  }

  _fromHtml(html) {
    const template = document.createElement('template');
    template.innerHTML = html.trim();
    return template.content.firstElementChild;
  }

  _createAddItemButton() {
    const btn = this._fromHtml(
      `<button class="checklist-add-btn" id="add-checklist-item" type="button">${icon('plus', 19)}Add item</button>`,
    );
    btn.addEventListener('click', () => this.addChecklistItem());
    return btn;
  }

  /** Bestehende Zeile an `item` angleichen. true, wenn sich ihre Höhe geändert haben kann. */
  _syncRow(row, item) {
    const text = row.querySelector('.checklist-item-text');
    const child = (item.indentationLevel ?? 0) > 0;
    // Ein Textfeld speichert Zeilenumbrüche als \n: ohne Angleichen wäre der Wert immer "anders"
    const value = item.text.replace(/\r\n?/g, '\n');
    const resize = text.value !== value || row.classList.contains('checklist-item-child') !== child;
    if (text.value !== value) text.value = value;
    row.classList.toggle('checked', item.isChecked);
    row.classList.toggle('checklist-item-child', child);
    row.querySelector('input[type="checkbox"]').checked = item.isChecked;
    return resize;
  }

  // F2: Sort checklist items according to sort option
  // Unterpunkte: gruppenweise (Android ChecklistSorter), Unterpunkte bleiben bei ihrem Oberpunkt.
  // Flache Listen sortieren wie bisher (MANUAL nach originalOrder, sonst stabil nach order).
  sortChecklistItems(items, sortOption) {
    return sortGroups(items, sortOption);
  }

  // Android-Parität: order und originalOrder nach jeder strukturellen Änderung synchron halten.
  _renumberOrders() {
    this.currentNote.checklistItems.forEach((item, i) => {
      item.order = i;
      item.originalOrder = i;
    });
  }

  addChecklistItem(afterItemId = null) {
    if (!this.currentNote || this.currentNote.noteType !== 'CHECKLIST' || this.readOnly) return null;

    // Unterpunkte: in Strukturreihenfolge arbeiten (Gruppen ergeben sich aus der Position)
    const items = byOrder(this.currentNote.checklistItems);
    this.currentNote.checklistItems = items;
    const sort = this.currentNote.checklistSortOption ?? 'MANUAL';
    const hasSeparator = sort === 'MANUAL' || sort === 'UNCHECKED_FIRST' || sort === 'UNCHECKED_FIRST_ALPHABETICAL';
    let insertIdx;
    let level = 0;

    if (afterItemId) {
      const trigger = items.findIndex((i) => i.id === afterItemId);
      if (trigger >= 0 && inCheckedSection(items, trigger)) {
        // Die neue offene Zeile darf nicht in den erledigten Abschnitt: mit Trenner vor die erste
        // abgehakte Gruppe, ohne Trenner hinter die Gruppe (Android placeNewOpenRow).
        insertIdx = hasSeparator ? openRowCount(items) : groupRange(items, trigger)[1];
      } else {
        insertIdx = trigger + 1;
        // Enter erbt die Ebene; auf einem Oberpunkt mit Unterpunkten entsteht ein erster Unterpunkt
        if (trigger >= 0) level = levelForNewRowAfter(items, trigger);
      }
    } else {
      insertIdx = items.length;
    }

    const newItem = { id: crypto.randomUUID(), text: '', isChecked: false, order: insertIdx, indentationLevel: level };
    items.splice(insertIdx, 0, newItem);
    this._renumberOrders();
    this._pushSnapshot();
    this.renderChecklist();
    this.scheduleSave();

    const row = this.checklistContainer.querySelector(`.checklist-item[data-item-id="${newItem.id}"]`);
    row?.querySelector('.checklist-item-text').focus({ preventScroll: true });
    // Abstand zur Leiste und zum unteren Rand: scroll-padding in styles.css
    row?.scrollIntoView?.({ block: 'nearest' });
    return newItem;
  }

  // Einmalige Ableitung von originalOrder aus order für Notizen, die vor Android-F04 (v1.9.0)
  // erstellt wurden und das Feld noch nicht kennen. Kein Speichern — nur In-Memory-Fix.
  _fixPreF04Orders() {
    const items = this.currentNote?.checklistItems;
    if (!items || items.length === 0) return;
    const isPreF04 = items.every((item) => item.originalOrder == null || item.originalOrder === 0);
    if (isPreF04) {
      items.forEach((item) => {
        if (item.originalOrder == null) {
          item.originalOrder = item.order;
        }
      });
    }
  }

  // F2: Listener einer Zeile, einmal beim Anlegen. Der Eintrag wird bei jedem Ereignis über die ID
  // gesucht: die Zeile lebt länger als ein einzelnes Rendern.
  _bindChecklistRow(el, id) {
    const find = () => this.currentNote?.checklistItems.find((i) => i.id === id);
    const checkbox = el.querySelector('input[type="checkbox"]');
    const textInput = el.querySelector('.checklist-item-text');

    // Checkbox toggle
    checkbox.addEventListener('change', () => {
      this._pushSnapshot(); // immediate snapshot before state changes
      // Unterpunkte: Oberpunkt abhaken nimmt die Unterpunkte mit, Unterpunkt aufhaken den Oberpunkt
      this.currentNote.checklistItems = toggle(byOrder(this.currentNote.checklistItems), id, checkbox.checked);
      this._pushSnapshot(); // snapshot after
      this._scheduleLocalUpdate();
      this.scheduleSave();
      // Die Zeile wandert in ihren Abschnitt, der Trenner zählt neu. Die Ansicht bleibt stehen.
      this.renderChecklist();
    });

    // Text input
    textInput.addEventListener('input', () => {
      const item = find();
      if (!item) return;
      item.text = textInput.value;
      this._schedulePushSnapshot();
      this._scheduleLocalUpdate();
      this.scheduleSave();
      this._fitTextareas([textInput]);
    });

    // F3: Bei Fokusverlust leere Einträge entfernen (mit kurzer Verzögerung für UX)
    textInput.addEventListener('blur', () => {
      if (textInput.value.trim() !== '') return;
      const targetNoteId = this.currentNote?.id;
      setTimeout(() => {
        // Guard: user switched to a different note during the 200ms window
        if (this.currentNote?.id !== targetNoteId) return;
        // Zeile hat den Fokus schon wieder (Verschieben im DOM löst blur aus)
        if (document.activeElement?.closest('.checklist-item')?.dataset.itemId === id) return;
        const item = find();
        if (!item || item.text.trim() !== '') return;
        this._pushSnapshot();
        // Unterpunkte eines entfernten Oberpunkts werden Oberpunkte
        this.currentNote.checklistItems = remove(byOrder(this.currentNote.checklistItems), id);
        this._renumberOrders();
        this._pushSnapshot();
        this.renderChecklist();
        this.scheduleSave();
      }, 200);
    });

    // F1: Enter → neues Item unterhalb erstellen
    // Unterpunkte: Tab rückt ein, Shift+Tab rückt aus. Geht das nicht, bleibt Tab beim Fokuswechsel.
    textInput.addEventListener('keydown', (e) => {
      if (e.key === 'Enter') {
        e.preventDefault();
        this.addChecklistItem(id);
      } else if ((e.key === 'Tab' || e.code === 'Tab') && !e.altKey && !e.ctrlKey && !e.metaKey) {
        // `code`: WebKitGTK meldet Shift+Tab als key "Unidentified"
        // Nach der Anzeige-Reihenfolge wie Android (dort ist die Editor-Liste so sortiert): nach
        // `order` stünde ein abgehakter Eintrag noch über dem nächsten offenen, Tab ginge dann nicht.
        const sort = this.currentNote.checklistSortOption || 'UNCHECKED_FIRST';
        const current = this.sortChecklistItems(this.currentNote.checklistItems, sort);
        const next = e.shiftKey ? outdent(current, id) : indent(current, id);
        if (next === current) return;
        e.preventDefault();
        const caret = textInput.selectionStart;
        this._pushSnapshot();
        this.currentNote.checklistItems = next;
        this._renumberOrders();
        this._pushSnapshot();
        this.renderChecklist();
        this.scheduleSave();
        textInput.focus({ preventScroll: true });
        textInput.setSelectionRange(caret, caret);
      }
    });

    // Delete button
    el.querySelector('.checklist-item-delete').addEventListener('click', (e) => {
      const rows = [...this.checklistContainer.querySelectorAll('.checklist-item')];
      const at = rows.indexOf(el);
      this._pushSnapshot();
      // Unterpunkte eines gelöschten Oberpunkts werden Oberpunkte
      this.currentNote.checklistItems = remove(byOrder(this.currentNote.checklistItems), id);
      this._renumberOrders();
      this._pushSnapshot();
      this.renderChecklist();
      this.scheduleSave();
      // Mit der Tastatur entfernt (detail 0): weiter beim Nachbarn, der Knopf mit dem Fokus ist weg
      const next = (rows[at + 1] ?? rows[at - 1])?.querySelector('.checklist-item-delete');
      if (e.detail === 0) (next ?? this.checklistContainer.querySelector('#add-checklist-item')).focus();
    });

    // Add to calendar
    el.querySelector('.checklist-item-calendar').addEventListener('click', async () => {
      const item = find();
      if (!item?.text.trim()) return;
      const payload = buildCalendarPayloadForItem(item, this.currentNote.title);
      try {
        await exportToCalendar(payload.title, payload.description);
      } catch (error) {
        console.error('Failed to export item to calendar:', error);
        await dialogService.error({ title: 'Not added to the calendar', message: error.message || String(error) });
      }
    });

    // F2: Drag-and-Drop via drag handle
    this.setupDragAndDrop(el.querySelector('.checklist-drag-handle'), el);
  }

  // F2: Drag-and-Drop setup for a checklist item
  // Ein Oberpunkt nimmt seine Unterpunkte sichtbar mit (beim Loslassen rücken sie ohnehin hinter ihn).
  setupDragAndDrop(handle, dragItem) {
    handle.addEventListener('mousedown', (e) => {
      if (e.button !== 0) return;
      e.preventDefault();
      const container = this.checklistContainer;
      const scroller = this.container;
      const sortOption = this.currentNote.checklistSortOption || 'UNCHECKED_FIRST';
      const sortedItems = this.sortChecklistItems(this.currentNote.checklistItems, sortOption);
      const allItems = Array.from(container.querySelectorAll('.checklist-item'));
      const dragIndex = allItems.indexOf(dragItem);
      if (dragIndex < 0 || allItems.length !== sortedItems.length) return;

      const [groupStartIdx, groupEndIdx] = groupRange(sortedItems, dragIndex);
      const moving = groupStartIdx === dragIndex ? allItems.slice(dragIndex, groupEndIdx) : [dragItem];
      moving.forEach((el) => {
        el.classList.add('dragging');
      });
      // Nur beim Ziehen gleiten die anderen Zeilen: nach dem Loslassen stehen sie schon richtig
      container.classList.add('sorting');
      let currentIndex = dragIndex;

      const startY = e.clientY;
      let lastY = e.clientY;
      const initialScrollTop = scroller.scrollTop;
      const maxScrollTop = scroller.scrollHeight - scroller.clientHeight;
      // Platz, den die gezogenen Zeilen freimachen
      const blockHeight = moving.at(-1).getBoundingClientRect().bottom - dragItem.getBoundingClientRect().top;
      // Cache initial item center positions for separator-aware calculation
      const itemCenters = allItems.map((el) => {
        const rect = el.getBoundingClientRect();
        return rect.top + rect.height / 2;
      });
      // Cache container rect once — it doesn't change during a drag
      const containerRect = scroller.getBoundingClientRect();

      // Auto-scroll state
      const SCROLL_ZONE = 60;
      const SCROLL_SPEED = 8;
      let scrollRAF = null;
      let scrollDir = 0;

      // Track source item's checked state for visual cross-boundary feedback
      // Unterpunkte: entscheidend ist der Abschnitt (Zustand des Oberpunkts), nicht die Zeile selbst
      const sourceItem = sortedItems[dragIndex];
      const sourceChecked = sourceItem.isChecked;
      const sourceSection = inCheckedSection(sortedItems, dragIndex);
      let visuallyToggled = false;

      const update = () => {
        // Compensate transform for container scroll so the item follows the mouse
        const deltaY = lastY - startY + scroller.scrollTop - initialScrollTop;
        moving.forEach((el) => {
          el.style.transform = `translateY(${deltaY}px)`;
        });

        // Ziel: nächstgelegene Zeilenmitte, die eigenen Unterpunkte zählen nicht als Ziel
        const dragCenter = itemCenters[dragIndex] + deltaY;
        let clampedTarget = dragIndex;
        let minDist = Infinity;
        for (let i = 0; i < itemCenters.length; i++) {
          if (i > dragIndex && i < dragIndex + moving.length) continue;
          const dist = Math.abs(dragCenter - itemCenters[i]);
          if (dist < minDist) {
            minDist = dist;
            clampedTarget = i;
          }
        }

        // Visual cross-boundary feedback: toggle dragged item appearance
        // when it hovers over an item with a different checked state
        const targetSection = inCheckedSection(sortedItems, clampedTarget);
        const wouldToggle = targetSection !== sourceSection;
        if (wouldToggle !== visuallyToggled) {
          visuallyToggled = wouldToggle;
          const displayChecked = wouldToggle ? targetSection : sourceChecked;
          dragItem.classList.toggle('checked', displayChecked);
          dragItem.querySelector('input[type="checkbox"]').checked = displayChecked;
        }

        if (clampedTarget !== currentIndex) {
          // Visual feedback: headings and the add button shift with the items that surround them.
          const allVisual = [...container.children];
          const dragVisualIdx = allVisual.indexOf(dragItem);
          const targetVisualIdx = allVisual.indexOf(allItems[clampedTarget]);
          const lo = Math.min(dragVisualIdx, targetVisualIdx);
          const hi = Math.max(dragVisualIdx, targetVisualIdx);
          const shift = clampedTarget > dragIndex ? -blockHeight : blockHeight;

          allVisual.forEach((el, vi) => {
            if (moving.includes(el)) return;
            el.style.transform = vi >= lo && vi <= hi ? `translateY(${shift}px)` : '';
          });
          currentIndex = clampedTarget;
        }
      };

      // Auch ohne Mausbewegung nachziehen, sonst bleibt die Zeile beim Scrollen hinter dem Zeiger
      // zurück. Begrenzt auf die Höhe beim Start: die verschobene Zeile vergrößert die Liste sonst endlos.
      const runScroll = () => {
        if (scrollDir === 0) return;
        scroller.scrollTop = Math.max(0, Math.min(maxScrollTop, scroller.scrollTop + scrollDir * SCROLL_SPEED));
        update();
        scrollRAF = requestAnimationFrame(runScroll);
      };

      const updateAutoScroll = () => {
        let newDir = 0;
        if (lastY < containerRect.top + SCROLL_ZONE) newDir = -1;
        else if (lastY > containerRect.bottom - SCROLL_ZONE) newDir = 1;
        if (newDir !== scrollDir) {
          scrollDir = newDir;
          if (scrollRAF) cancelAnimationFrame(scrollRAF);
          if (scrollDir !== 0) scrollRAF = requestAnimationFrame(runScroll);
        }
      };

      // Stop the rAF loop if the window loses focus before mouseup is delivered
      const onBlur = () => {
        if (scrollRAF) cancelAnimationFrame(scrollRAF);
        scrollDir = 0;
      };
      window.addEventListener('blur', onBlur);

      const onMouseMove = (moveEvent) => {
        lastY = moveEvent.clientY;
        update();
        updateAutoScroll();
      };

      const onMouseUp = () => {
        document.removeEventListener('mousemove', onMouseMove);
        document.removeEventListener('mouseup', onMouseUp);
        window.removeEventListener('blur', onBlur);

        if (scrollRAF) cancelAnimationFrame(scrollRAF);
        scrollDir = 0;

        // Reset visual state: die Elemente werden weiterverwendet
        container.classList.remove('sorting');
        for (const el of container.children) el.style.transform = '';
        moving.forEach((el) => {
          el.classList.remove('dragging');
        });
        dragItem.classList.toggle('checked', sourceChecked);
        dragItem.querySelector('input[type="checkbox"]').checked = sourceChecked;

        if (currentIndex !== dragIndex) {
          // Perform the move in the data model.
          // Unterpunkte (Android-Parität): die Anzeige-Reihenfolge wird zur neuen Struktur. Über den
          // Trenner gezogen übernimmt die Zeile den Zustand des Ziel-Abschnitts (move); die Unterpunkte
          // eines gezogenen Oberpunkts rücken hinter ihn, mitten in einer Gruppe wird die Zeile
          // Unterpunkt (finishDrag).
          const formerChildIds = moving.slice(1).map((el) => el.dataset.itemId);
          this.currentNote.checklistItems = finishDrag(
            move(sortedItems, dragIndex, currentIndex),
            sourceItem.id,
            formerChildIds,
          );
          this._renumberOrders();

          // Switch to MANUAL sort if re-ordering manually
          this.currentNote.checklistSortOption = 'MANUAL';

          this._pushSnapshot();
          this.renderChecklist();
          this.scheduleSave();
        }
      };

      document.addEventListener('mousemove', onMouseMove);
      document.addEventListener('mouseup', onMouseUp);
    });
  }

  renderChecklistItem(item) {
    const checked = item.isChecked ? 'checked' : '';
    // Unterpunkte: eingerückt, Griff rückt mit ein
    const childClass = (item.indentationLevel ?? 0) > 0 ? 'checklist-item-child' : '';
    const [locked, disabled] = this.readOnly ? ['readonly', 'disabled'] : ['', ''];
    return `
      <div class="checklist-item ${checked} ${childClass}" data-item-id="${item.id}">
        <span class="checklist-drag-handle" title="Drag to reorder">${icon('grip', 16)}</span>
        <input type="checkbox" aria-label="Done" ${checked} ${disabled} />
        <textarea class="checklist-item-text" placeholder="Empty item" aria-label="Item" rows="1" ${locked}>${this.escapeHtml(item.text)}</textarea>
        <button class="btn-round checklist-item-calendar" type="button" title="Add to calendar" aria-label="Add to calendar">${icon('clock')}</button>
        <button class="btn-round checklist-item-delete" type="button" title="Remove item" aria-label="Remove item">${icon('x')}</button>
      </div>
    `;
  }

  showSortMenu() {
    const current = this.currentNote.checklistSortOption || 'UNCHECKED_FIRST';
    openMenu(
      this.menuBtn,
      SORT_OPTIONS.map(([value, label]) => ({
        label,
        on: value === current,
        run: () => {
          this.currentNote.checklistSortOption = value;
          this.renderChecklist();
          this.scheduleSave();
        },
      })),
    );
  }

  showNoteMenu() {
    const note = this.currentNote;
    if (!note) return;
    openMenu(this.menuBtn, [
      {
        icon: 'pin',
        label: note.isPinned ? 'Unpin' : 'Pin',
        run: () => this._change('Not pinned', (id) => noteService.pinNotes([id], !note.isPinned)),
      },
      { icon: 'folder', label: 'Move to folder', run: () => this._showFolderMenu() },
      ...(note.noteType === 'CHECKLIST' ? [{ icon: 'tune', label: 'Sort items', run: () => this.showSortMenu() }] : []),
      { icon: 'copy', label: 'Copy as text', run: () => this._copyPlainText() },
      { icon: 'img', label: 'Copy with images', run: () => this._shareNote() },
      { icon: 'clock', label: 'Add to calendar', run: () => this._handleCalendar() },
      { icon: 'note', label: 'Print', run: () => this.print() },
      { icon: 'archive', label: 'Archive', run: () => this.handleArchive() },
      null,
      { icon: 'trash', label: 'Move to trash', bad: true, run: () => this.handleDelete() },
    ]);
  }

  _showFolderMenu() {
    pickFolder(this.menuBtn, this.currentNote.folderName ?? null, (name) =>
      this._change('Not moved', (id) => noteService.moveNotes([id], name)),
    );
  }

  /** Änderung, die im Backend an der gespeicherten Notiz passiert. true, wenn sie durch ist. */
  async _change(title, run) {
    try {
      if (!(await this.flush({ force: true }))) return false;
      await run(this.currentNote.id);
      await this.refresh();
      return true;
    } catch (error) {
      console.error(`${title}:`, error);
      await dialogService.error({ title, message: error.message || String(error) });
      return false;
    }
  }

  /** "Add to calendar" — moved out of the header into the ⋮ menu, behavior unchanged. */
  async _handleCalendar() {
    if (!this.currentNote) return;
    const payload = buildCalendarPayload(this.currentNote);
    if (!payload) {
      await dialogService.error({ message: 'This note is empty.' });
      return;
    }
    try {
      await exportToCalendar(payload.title, payload.description);
    } catch (error) {
      console.error('Failed to export to calendar:', error);
      await dialogService.error({ title: 'Not added to the calendar', message: error.message || String(error) });
    }
  }

  /** Resolves asset names to data URLs for share/copy: warm cache first, then IPC. Stops
   *  fetching once SHARE_DATA_URL_BUDGET is exceeded — the rest degrade to text placeholders
   *  in markdownToShareHtml() rather than bloating the clipboard payload. */
  async _resolveShareDataUrls(names) {
    const dataUrls = new Map();
    let budgetBytes = SHARE_DATA_URL_BUDGET;
    for (const name of names) {
      if (budgetBytes <= 0) {
        dataUrls.set(name, null);
        continue;
      }
      const dataUrl = this._assetDataUrls.get(name) ?? (await getAssetDataUrl(name).catch(() => null));
      if (dataUrl) {
        this._assetDataUrls.set(name, dataUrl);
        budgetBytes -= dataUrl.length;
      }
      dataUrls.set(name, dataUrl ?? null);
    }
    return dataUrls;
  }

  /** Kurze Meldung in der Zeile unter dem Titel. */
  _flash(text) {
    clearTimeout(this._flashTimer);
    this.metaEl.textContent = text;
    this._flashTimer = setTimeout(() => {
      this._flashTimer = null;
      this._updateMeta();
    }, 1500);
  }

  /** ⋮ → Copy with images: rich clipboard (`text/html` with images inline at their position in
   *  the text) plus a plaintext fallback — the desktop equivalent of Android's system share sheet. */
  async _shareNote() {
    const note = this.currentNote;
    if (!note) return;
    const md = noteToMarkdown(note);
    if (!md.trim()) {
      await dialogService.error({ message: 'This note is empty.' });
      return;
    }
    try {
      const dataUrls = await this._resolveShareDataUrls(collectAssetNames(md));
      await writeHtml(markdownToShareHtml(md, dataUrls), noteToPlainText(note));
      this._flash('Copied');
    } catch (error) {
      console.error('Failed to copy note with images:', error);
      await dialogService.error({ title: 'Not copied', message: error.message || String(error) });
    }
  }

  /** ⋮ → Print / Ctrl+P: renders the note into #print-root (the only element shown under
   *  @media print) and opens the system print dialog. Checklists print all items, checked ones
   *  struck through. ponytail: images past SHARE_DATA_URL_BUDGET print as [🖼 alt] placeholders. */
  async print() {
    const note = this.currentNote;
    if (!note) return;
    const md = noteToMarkdown(note);
    if (!md.trim()) {
      await dialogService.error({ message: 'This note is empty.' });
      return;
    }
    const root = document.getElementById('print-root');
    try {
      const dataUrls = await this._resolveShareDataUrls(collectAssetNames(md));
      root.innerHTML = DOMPurify.sanitize(markdownToShareHtml(md, dataUrls));
      strikeDone(root);
      await Promise.all([...root.querySelectorAll('img')].map((img) => img.decode().catch(() => {})));
      window.addEventListener('afterprint', () => root.replaceChildren(), { once: true });
      window.print();
    } catch (error) {
      root.replaceChildren();
      console.error('Failed to print note:', error);
      await dialogService.error({ title: 'Not printed', message: error.message || String(error) });
    }
  }

  /** ⋮ → Copy as text: same content, no images — `[🖼 alt]` placeholders instead. */
  async _copyPlainText() {
    const note = this.currentNote;
    if (!note) return;
    const text = noteToPlainText(note);
    if (!text.trim()) {
      await dialogService.error({ message: 'This note is empty.' });
      return;
    }
    try {
      await writeText(text);
      this._flash('Copied');
    } catch (error) {
      console.error('Failed to copy note as text:', error);
      await dialogService.error({ title: 'Not copied', message: error.message || String(error) });
    }
  }

  loadNote(note) {
    const same = this.currentNote?.id === note.id;
    // Ungespeichertes der vorigen Notiz sichern, auch ohne laufenden Timer: Autosave aus, leerer
    // Eintrag, oder das letzte Speichern ist fehlgeschlagen.
    clearTimeout(this.saveTimeout);
    this.saveTimeout = null;
    if (!same && this._isBlankNew()) noteService.discardUnsaved();
    else if (this.currentNote && this._isDirty) this.saveNoteImmediate(this.currentNote);

    // Reset previous state completely
    if (this.editorView) {
      this.editorView.destroy();
      this.editorView = null;
    }
    this.editorDiv.innerHTML = '';
    // Dieselbe Checkliste neu geladen (Sync von einem anderen Gerät, Konflikt gelöst): Zeilen,
    // Fokus und Scrollposition behalten, renderChecklist gleicht nur an.
    const readOnly = isReadOnly(note);
    if (!same || readOnly !== this.readOnly) {
      this.checklistContainer.innerHTML = '';
      this.previewDiv.innerHTML = '';
    }

    // Reset undo stack for the new note
    this._undoStack.clear();
    this._assetDataUrls.clear();
    this._warmingAssets.clear();
    this._stopTimers();

    this.currentNote = { ...note };
    this._isDirty = false;
    this._saveError = null;
    this._deleted = false;
    // Eine neue Notiz ist leer, da gibt es nichts anzusehen
    const preview = same && !this.readOnly ? this.showPreview : this.defaultOpenMode === 'preview' && !!note.content;
    this.showPreview = note.noteType !== 'CHECKLIST' && (readOnly || preview);
    this.readOnly = readOnly;

    // Show container, hide placeholder
    this.container.classList.remove('hidden');
    this.container.classList.toggle('read-only', readOnly);
    this.placeholderDiv.classList.add('hidden');
    this.titleInput.value = note.title;

    this._updateColor();
    this._updateView();
    this._updateMeta();
    this._updateNotice();
    this._fitTextareas([this.titleInput]);
    if (!same) this.container.scrollTop = 0;

    if (note.noteType === 'CHECKLIST') {
      this._fixPreF04Orders();
      this.renderChecklist();
      // Push initial snapshot so the first undo restores the loaded state
      this._pushSnapshot();
      return;
    }
    if (!readOnly) this.initEditor();
    if (this.showPreview) this.updatePreview();
  }

  focusTitle() {
    this.titleInput.focus();
  }

  clear() {
    if (this._isNew()) noteService.discardUnsaved();
    this.currentNote = null;
    this._isDirty = false;
    this._undoStack.clear();
    this._stopTimers();
    this.container.classList.add('hidden');
    this.placeholderDiv.classList.remove('hidden');

    if (this.editorView) {
      this.editorView.destroy();
      this.editorView = null;
    }
    this.onCloseCallback?.();
  }

  _stopTimers() {
    clearTimeout(this._undoPushTimer);
    clearTimeout(this._localUpdateTimer);
    clearTimeout(this._previewTimer);
    clearTimeout(this._flashTimer);
    this._undoPushTimer = this._localUpdateTimer = this._flashTimer = null;
  }

  /** Noch nie gespeichert: das Backend kennt die Notiz nicht. */
  _isNew() {
    return !!this.currentNote && noteService.unsavedId === this.currentNote.id;
  }

  /** Neu und nichts eingetragen: wird beim Verlassen verworfen statt gespeichert. */
  _isBlankNew() {
    if (!this._isNew()) return false;
    const { title, content, checklistItems, color } = this.currentNote;
    return !color && !title.trim() && !content?.trim() && !checklistItems?.some((item) => item.text.trim());
  }

  _updateColor() {
    const { className, style } = tint(this.currentNote?.color);
    this.container.classList.toggle('has-color', className !== '');
    this.container.style.cssText = style;
  }

  _updateMeta() {
    const note = this.currentNote;
    if (!note || this._flashTimer) return;
    let late = '';
    if (this._isDirty && this.hasEmptyChecklistItems()) late = 'Not saved yet, one item is still empty';
    else if (this._isDirty && !this.autosave) late = 'Not saved yet';
    this.metaEl.textContent = late || noteStats(note, this._isDirty ? Date.now() : editedAt(note));
    this.metaEl.classList.toggle('late', late !== '');
  }

  /**
   * Was eine Entscheidung braucht, steht über dem Titel. Der Hinweis nimmt nie den Fokus: Wer beim
   * Erscheinen weitertippt, darf damit nichts auswählen (#12).
   */
  _updateNotice() {
    let kind = '';
    if (this._saveError) kind = 'failed';
    else if (this._deleted) kind = 'deleted';
    else if (this.currentNote?.syncStatus === 'CONFLICT') kind = 'conflict';
    const state = `${kind} ${this._saveError ?? ''}`;
    if (state === this._notice) return;
    this._notice = state;

    const before = this.noticeEl.offsetHeight;
    if (kind) {
      const [title, text, choices] = NOTICES[kind];
      const buttons = choices.map(
        ([choice, label], i) =>
          `<button type="button" class="${i ? 'btn-secondary' : 'btn-primary'}" data-choice="${choice}">${label}</button>`,
      );
      this.noticeEl.innerHTML = `<div class="hint">${icon('warn', 19)}<div><strong>${title}</strong><p></p><div class="hint-actions">${buttons.join('')}</div></div></div>`;
      this.noticeEl.querySelector('p').textContent = [this._saveError, text].filter(Boolean).join(' ');
    } else {
      this.noticeEl.replaceChildren();
    }
    // Weiter unten gelesen oder geschrieben: der Text bleibt stehen
    if (this.container.scrollTop > 0) this.container.scrollTop += this.noticeEl.offsetHeight - before;
  }

  /** Knopf im Hinweis über dem Titel. */
  async _decide(choice) {
    const { id } = this.currentNote;
    const enable = (on) => {
      for (const button of this.noticeEl.querySelectorAll('button')) button.disabled = !on;
    };
    enable(false);
    try {
      if (choice === 'retry') {
        this._markDirty();
        await this.flush();
      } else if (choice === 'compare') {
        const server = await getServerVersion(id);
        if (this.currentNote?.id !== id) return;
        const picked = await dialogService.compareVersions(this.currentNote, server);
        if (picked && this.currentNote?.id === id) await this._decide(picked);
      } else if (choice === 'discard') {
        // Liegt schon im Papierkorb, oder es gibt sie nur noch hier im Editor
        this.clear();
      } else if (choice === 'use_server') {
        // Verworfen: sonst sicherte der Editor den eigenen Text über die Server-Fassung.
        const dirty = this._isDirty;
        this._isDirty = false;
        clearTimeout(this.saveTimeout);
        try {
          await noteService.resolveConflict(id, choice);
        } catch (error) {
          if (dirty && this.currentNote?.id === id) this.scheduleSave();
          throw error;
        }
        await this.refresh();
      } else {
        // Der eigene Text zählt, auch der noch nicht gespeicherte
        if (choice === 'keep') this._markDirty();
        if (!(await this.flush())) return;
        if (choice === 'keep') await noteService.restoreNote(id);
        else await noteService.resolveConflict(id, choice);
        await this.refresh();
      }
    } catch (error) {
      console.error(`Decision "${choice}" failed:`, error);
      await dialogService.error({ title: 'That did not work', message: error.message || String(error) });
    } finally {
      enable(true);
    }
  }

  /**
   * Übernimmt den gespeicherten Stand der offenen Notiz, nach einem Sync oder einer Aktion in der
   * Liste. Neu geladen wird nur bei anderem Inhalt, und nie über ungespeicherten Text.
   */
  async refresh() {
    if (!this.currentNote || this._isNew()) return;
    const open = this.currentNote;
    const stored = await noteService.getNote(open.id).catch(() => null);
    if (this.currentNote?.id !== open.id) return;
    // Beim Lesen gespeichert (save tauscht das Objekt): noch einmal, sonst käme der alte Stand zurück
    if (this.currentNote !== open) {
      await this.refresh();
      return;
    }

    if (!stored && this.readOnly) {
      this.clear();
      return;
    }
    if (!this.readOnly && (!stored || (stored.trashedAt && this._heldInTrash(stored)))) {
      this._deleted = true;
      this._updateNotice();
      return;
    }
    this._deleted = false;
    if (!this._isDirty && (isReadOnly(stored) !== this.readOnly || !sameContent(this.currentNote, stored))) {
      this.loadNote(stored);
      return;
    }
    const { syncStatus, folderName, isPinned, color, updatedAt, contentUpdatedAt } = stored;
    Object.assign(this.currentNote, { syncStatus, folderName, isPinned });
    // Die Inhaltszeit ist die Basis, gegen die save_note fremde Änderungen erkennt: mit
    // ungespeichertem Text bleibt sie stehen.
    if (!this._isDirty) Object.assign(this.currentNote, { color, updatedAt, contentUpdatedAt });
    this._updateColor();
    this._updateMeta();
    this._updateNotice();
  }

  /** Vom Sync in den Papierkorb gelegt, während hier jemand schreibt: fragen statt umschalten. */
  _heldInTrash(stored) {
    return stored.syncStatus === 'DELETED_ON_SERVER' || this._isDirty || this._deleted;
  }

  // ── Undo helpers ────────────────────────────────────────────────────────────

  /** Snapshot the current note state immediately. */
  _pushSnapshot() {
    if (!this.currentNote) return;
    this._undoStack.push({
      title: this.currentNote.title,
      checklistItems: this.currentNote.checklistItems,
    });
    this._updateUndoButton();
  }

  /**
   * Debounced snapshot push – used for rapid keystrokes so we don't bloat the
   * stack with one entry per character.  Flushes after 600 ms of inactivity.
   */
  _schedulePushSnapshot() {
    if (this._undoPushTimer) clearTimeout(this._undoPushTimer);
    this._undoPushTimer = setTimeout(() => {
      this._undoPushTimer = null;
      this._pushSnapshot();
    }, 600);
  }

  /**
   * Schedule a local-only cache update so the sidebar reflects the current
   * editor state (title, content, checklist preview) without waiting for
   * the server round-trip.  Debounced at 300 ms.
   */
  _scheduleLocalUpdate() {
    if (this._localUpdateTimer) clearTimeout(this._localUpdateTimer);
    this._localUpdateTimer = setTimeout(() => {
      this._localUpdateTimer = null;
      if (this.currentNote) {
        noteService.updateNoteLocally(this.currentNote);
      }
    }, 300);
  }

  /** Perform one undo step. */
  _handleUndo() {
    if (!this.currentNote || this.readOnly) return;

    // Text notes: delegate entirely to CodeMirror's built-in undo
    if (this.currentNote.noteType !== 'CHECKLIST') {
      if (this.editorView) {
        cmUndo(this.editorView);
      }
      return;
    }

    // Flush any pending debounced snapshot first so we have a current entry
    if (this._undoPushTimer) {
      clearTimeout(this._undoPushTimer);
      this._undoPushTimer = null;
      this._pushSnapshot();
    }

    const snapshot = this._undoStack.undo();
    if (!snapshot) return;

    // Restore title
    this.currentNote.title = snapshot.title;
    this.titleInput.value = snapshot.title;
    this._fitTextareas([this.titleInput]);

    // Restore checklist items (deep replace)
    if (snapshot.checklistItems !== null) {
      this.currentNote.checklistItems = snapshot.checklistItems.map((i) => ({ ...i }));
    }

    this.renderChecklist();
    this.scheduleSave();
    this._updateUndoButton();
  }

  /** Checklisten zeigen den Knopf, sobald es etwas rückgängig zu machen gibt, Texte beim Bearbeiten. */
  _updateUndoButton() {
    const list = this.currentNote?.noteType === 'CHECKLIST';
    this.undoBtn.hidden = this.readOnly || (list ? !this._undoStack.canUndo : this.showPreview);
  }

  // ── /Undo helpers ───────────────────────────────────────────────────────────

  /** Fire-and-forget save for a specific note snapshot (used to flush pending saves). */
  saveNoteImmediate(noteToSave) {
    noteService.saveNote(this._sanitizeForSave(noteToSave)).catch((err) => {
      console.error('[NoteEditor] Background save failed:', err);
      // If the note was switched before the response arrived, do NOT show an error that belongs to
      // the previous one.
      if (this.currentNote?.id === noteToSave.id) {
        this._saveError = errorText(err);
        this._updateNotice();
      }
    });
  }

  _markDirty() {
    this._isDirty = true;
    this._edits++;
  }

  scheduleSave() {
    if (!this.currentNote) {
      return;
    }
    this._markDirty();
    this._updateMeta();

    // F3: Checklist-Schutz – nicht speichern wenn ein Eintrag gerade leer ist
    if (!this.autosave || this._isBlankNew() || this.hasEmptyChecklistItems()) return;

    if (this.saveTimeout) {
      clearTimeout(this.saveTimeout);
    }

    this.saveTimeout = setTimeout(() => {
      this.saveTimeout = null;
      this.save();
    }, AUTOSAVE_DEBOUNCE_MS);
  }

  // F3: Check if any checklist items are empty
  hasEmptyChecklistItems() {
    if (!this.currentNote?.checklistItems) {
      return false;
    }
    return this.currentNote.checklistItems.some((item) => item.text.trim() === '');
  }

  /** Returns a shallow copy of `note` with empty checklist items removed (does NOT mutate the
   *  original, so Undo snapshots remain intact). Non-checklist notes are returned as-is. */
  _sanitizeForSave(note) {
    if (note?.noteType !== 'CHECKLIST' || !Array.isArray(note.checklistItems)) {
      return note;
    }
    const cleaned = withoutBlank(byOrder(note.checklistItems)).map((i, idx) => ({
      ...i,
      order: idx,
      originalOrder: idx,
    }));
    return { ...note, checklistItems: cleaned };
  }

  async save() {
    if (!this.currentNote) {
      return;
    }
    // Ohne Änderung nichts schreiben: `save_note` stempelt immer `updatedAt` und lädt hoch (Android #124).
    if (!this._isDirty) return;
    const edits = this._edits;
    const noteToSave = this._sanitizeForSave(this.currentNote);

    try {
      const updatedNote = await noteService.saveNote(noteToSave);

      // Only apply the server response if the user hasn't switched to a different note
      // while the network request was in flight. Without this guard, the resolved promise
      // would overwrite this.currentNote with the old note, leaving the editor pointing
      // at stale data and causing ghost saves of unintended notes.
      if (this.currentNote?.id === noteToSave.id) {
        // Keep the live note — it may contain unsaved empty items that _sanitizeForSave stripped,
        // and text typed while the save was running. Only the backend's own fields are new.
        const { updatedAt, contentUpdatedAt, syncStatus } = updatedNote;
        this.currentNote = { ...this.currentNote, updatedAt, contentUpdatedAt, syncStatus };
        // Währenddessen weitergetippt: bleibt dirty, der nächste Autosave speichert es.
        if (edits === this._edits) this._isDirty = false;
        this._saveError = null;
        // Anderswo endgültig gelöscht und hier weitergeschrieben: das Speichern hat sie neu angelegt
        if (!updatedNote.trashedAt) this._deleted = false;
      }
    } catch (error) {
      console.error('Failed to save note:', error);
      if (this.currentNote?.id === noteToSave.id) this._saveError = errorText(error);
    }
    this._updateMeta();
    this._updateNotice();
  }

  /**
   * Speichert jetzt, was noch offen ist. false: das ging nicht, der Hinweis über dem Titel sagt warum.
   * `force` legt auch eine leere neue Notiz an, für Aktionen, die im Backend arbeiten.
   */
  async flush({ force = false } = {}) {
    clearTimeout(this.saveTimeout);
    this.saveTimeout = null;
    if (force && this._isNew()) this._isDirty = true;
    else if (this._isBlankNew()) this._isDirty = false;
    // Mehrmals, falls während des Speicherns weitergetippt wurde
    while (this._isDirty) {
      await this.save();
      if (this._saveError) return false;
    }
    return true;
  }

  /** Zurück zur Liste. false: Die Notiz ließ sich nicht speichern und bleibt offen. */
  async close() {
    if (!(await this.flush())) return false;
    if (this.currentNote) this.clear();
    return true;
  }

  async handleDelete() {
    if (!this.currentNote) return;
    if (this._isBlankNew()) {
      this.clear();
      return;
    }
    // F4: Server-Deletion-Warnungsdialog (gemeinsame Komponente mit F6)
    if (!(await dialogService.confirmDeletion(1))) return;
    await this._remove('Not moved to the trash', (id) => noteService.deleteNote(id));
  }

  handleArchive() {
    return this._remove('Not archived', (id) => noteService.archiveNotes([id], true));
  }

  /** Wie _change, danach ist die Notiz aus der Liste und der Editor leer. */
  async _remove(title, run) {
    try {
      if (!(await this.flush({ force: true }))) return;
      await run(this.currentNote.id);
      this.clear();
    } catch (error) {
      console.error(`${title}:`, error);
      await dialogService.error({ title, message: error.message || String(error) });
    }
  }

  /** Zurück aus Papierkorb oder Archiv: die Notiz bleibt offen, die Liste zeigt wieder alle. */
  async handleRestore() {
    const { trashedAt } = this.currentNote;
    const restored = await this._change('Not restored', (id) =>
      trashedAt ? noteService.restoreNote(id) : noteService.archiveNotes([id], false),
    );
    if (!restored) return;
    noteService.setTrashMode(false);
    noteService.setArchiveMode(false);
  }

  setAutosave(enabled) {
    this.autosave = enabled;
  }

  setDefaultOpenMode(mode) {
    this.defaultOpenMode = mode || 'edit';
  }

  setImageCompressionMode(mode) {
    this.imageCompressionMode = mode || 'compressed';
  }

  setDefaultImageSizePercent(percent) {
    this.defaultImageSizePercent = percent || 50;
  }

  /** Die Notiz wurde geschlossen: gelöscht, archiviert oder das Ziel gewechselt. */
  onClose(callback) {
    this.onCloseCallback = callback;
  }

  /**
   * Textfelder an ihren Inhalt anpassen: erst alle Höhen lesen, dann alle schreiben (ein Layout statt
   * eines pro Zeile). Das kurze 'auto' verkleinert die Notiz, dabei kappt der Browser die
   * Scrollposition: die wird zurückgesetzt, sonst springt die Ansicht beim Tippen.
   */
  _fitTextareas(textareas) {
    if (textareas.length === 0) return;
    const top = this.container.scrollTop;
    for (const t of textareas) t.style.height = 'auto';
    const heights = textareas.map((t) => t.scrollHeight);
    textareas.forEach((t, i) => {
      t.style.height = `${heights[i]}px`;
    });
    this.container.scrollTop = top;
  }

  escapeHtml(text) {
    const div = document.createElement('div');
    div.textContent = text;
    return div.innerHTML;
  }
}
