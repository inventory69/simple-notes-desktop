import { beforeEach, describe, expect, it, vi } from 'vitest';

vi.mock('@tauri-apps/plugin-opener', () => ({ openUrl: vi.fn() }));
vi.mock('../services/noteService.js', () => ({ default: { saveNote: vi.fn() }, editedAt: () => 0 }));

import { NoteEditor } from '../components/NoteEditor.js';
import noteService from '../services/noteService.js';

// Nur save() und scheduleSave(), ohne CodeMirror des Konstruktors.
const editorWith = (note) =>
  Object.assign(Object.create(NoteEditor.prototype), {
    currentNote: note,
    autosave: false,
    container: document.createElement('div'),
    metaEl: document.createElement('p'),
    noticeEl: document.createElement('div'),
    _saveError: null,
    _isDirty: false,
    _edits: 0,
  });

describe('NoteEditor.save', () => {
  let editor;
  let finish;

  beforeEach(() => {
    noteService.saveNote.mockReset();
    noteService.saveNote.mockImplementation(
      (note) =>
        new Promise((resolve, reject) => {
          finish = (error) =>
            error ? reject(error) : resolve({ ...note, updatedAt: 2, contentUpdatedAt: 2, syncStatus: 'PENDING' });
        }),
    );
    editor = editorWith({ id: 'n', title: 'T', content: 'old', noteType: 'TEXT', updatedAt: 1, syncStatus: 'SYNCED' });
  });

  it('writes nothing when nothing changed', async () => {
    await editor.save();
    expect(noteService.saveNote).not.toHaveBeenCalled();
  });

  it('saves an edit once', async () => {
    editor.currentNote.content = 'new';
    editor.scheduleSave();
    const saving = editor.save();
    finish();
    await saving;
    await editor.save();
    expect(noteService.saveNote).toHaveBeenCalledTimes(1);
    expect(editor.currentNote).toMatchObject({ content: 'new', updatedAt: 2, syncStatus: 'PENDING' });
  });

  it('keeps and saves text typed while a save is running', async () => {
    editor.currentNote.content = 'first';
    editor.scheduleSave();
    const saving = editor.save();
    editor.currentNote.content = 'first and second';
    editor.scheduleSave();
    finish();
    await saving;
    expect(editor._isDirty).toBe(true);

    const second = editor.save();
    finish();
    await second;
    expect(noteService.saveNote.mock.calls[1][0].content).toBe('first and second');
    expect(editor._isDirty).toBe(false);
  });

  it('stays dirty after a failed save', async () => {
    vi.spyOn(console, 'error').mockImplementation(() => {});
    editor.scheduleSave();
    const saving = editor.save();
    finish(new Error('disk full'));
    await saving;
    expect(editor._isDirty).toBe(true);
    expect(editor.noticeEl.textContent).toContain('This note could not be saved');
    expect(editor.noticeEl.textContent).toContain('disk full.');
  });
});

describe('Ungespeichertes beim Laden', () => {
  // Der Rest von loadNote braucht DOM und CodeMirror, hier zählt nur, was vorher gesichert wird.
  const load = (editor, note) => {
    try {
      editor.loadNote(note);
    } catch {}
  };
  let editor;

  beforeEach(() => {
    noteService.saveNote.mockReset();
    noteService.saveNote.mockImplementation(async (note) => note);
    editor = editorWith({ id: 'n', title: 'T', content: 'old', noteType: 'TEXT' });
  });

  it('saves a dirty note without a running autosave timer', () => {
    editor.currentNote.content = 'new';
    editor.scheduleSave();
    load(editor, { id: 'other' });
    expect(noteService.saveNote).toHaveBeenCalledWith(expect.objectContaining({ id: 'n', content: 'new' }));
  });

  it('writes nothing for an unchanged note', () => {
    load(editor, { id: 'other' });
    expect(noteService.saveNote).not.toHaveBeenCalled();
  });
});

describe('Bildgröße in der Vorschau', () => {
  const real = '![r](.assets/x.webp)';
  // Fehlt es, scheitert die Vorschau im Hintergrund: Alle Tests bestehen, der Lauf trotzdem nicht.
  vi.stubGlobal('__TAURI_INTERNALS__', { convertFileSrc: (name) => name });

  /** Ändert die Größe des n-ten Bildes der Vorschau und gibt den neuen Text zurück. */
  const resize = (content, n = 0) => {
    let text = content;
    const editor = Object.assign(editorWith({ id: 'n', content }), {
      previewDiv: document.createElement('div'),
      _assetDataUrls: new Map(),
      _warmingAssets: new Set(),
      _warmAssetDataUrls: () => {},
      editorView: {
        state: { doc: { toString: () => text } },
        dispatch: ({ changes: { from, to, insert } }) => {
          text = text.slice(0, from) + insert + text.slice(to);
        },
      },
    });
    editor.updatePreview();
    const img = editor.previewDiv.querySelectorAll('.md-img')[n];
    const { asset: assetName, ordinal } = img.dataset;
    editor._applyImageRewrite({ assetName, ordinal: Number(ordinal), sizePercent: 25, align: 'center', cleanAlt: 'r' });
    return text;
  };

  // Alle mit demselben Dateinamen: Verzählt es sich, ändert sich das Beispiel statt des Bildes.
  it.each([
    ['backticks', `\`1. ${real}\` `],
    ['double backticks', `\`\` ${real} \`\` `],
    ['a fenced block', `\`\`\`\n${real}\n${real}\n\`\`\`\n`],
    ['a tilde block', `~~~\n${real}\n~~~\n`],
    ['an indented block', `text\n\n    ${real}\n\n`],
    ['a list with code', `- a \`${real}\`\n- b\n\n  \`\`\`\n  ${real}\n  \`\`\`\n\n`],
    ['a quote with code', `> \`${real}\`\n\n`],
    ['a table with code', `| a | b |\n| --- | --- |\n| \`${real}\` | c |\n\n`],
    ['an HTML comment', `<!-- ${real} -->\n\n`],
    ['an image from the web', '![w](https://example.com/w.png) '],
  ])('changes the image and not the example in %s', (_name, before) => {
    expect(resize(`${before}${real}`)).toBe(`${before}![r|25%](.assets/x.webp)`);
  });

  it('counts images before and after code', () => {
    const text = `${real} \`${real}\` **${real}** ${real}`;
    expect(resize(text, 1)).toBe(`${real} \`${real}\` **![r|25%](.assets/x.webp)** ${real}`);
  });
});
