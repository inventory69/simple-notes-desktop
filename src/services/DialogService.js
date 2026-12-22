import { writeText } from '@tauri-apps/plugin-clipboard-manager';
import { normalizeCode } from '../utils/encryption.js';
import { errorText } from '../utils/errorText.js';
import { isValid } from '../utils/folderName.js';
import { icon } from '../utils/icons.js';
import { noteDiff } from '../utils/noteDiff.js';
import { ago } from '../utils/time.js';
import { editedAt } from './noteService.js';

/** Element mit Eigenschaften und Kindern. Texte werden nie als HTML eingesetzt. */
function h(tag, props, ...children) {
  const node = Object.assign(document.createElement(tag), props);
  node.append(...children);
  return node;
}

const button = (id, className, label, type = 'button') => h('button', { id, className, type }, label);

const MIN_PASSPHRASE = 10; // wie Android, das Backend prüft es nicht

const secretInput = (id) => h('input', { type: 'password', id, autocomplete: 'off' });

/** Das erste Feld mit einem Auge, das alle zusammen zeigt. */
function withEye(...inputs) {
  const show = h('button', { type: 'button', className: 'btn-round', title: 'Show what I type' });
  show.setAttribute('aria-label', show.title);
  show.setAttribute('aria-pressed', 'false');
  show.innerHTML = icon('eye');
  show.addEventListener('click', () => {
    const visible = inputs[0].type === 'password';
    for (const input of inputs) input.type = visible ? 'text' : 'password';
    show.setAttribute('aria-pressed', String(visible));
    inputs[0].focus();
  });
  return h('div', { className: 'dialog-secret' }, inputs[0], show);
}

/**
 * Alle Dialoge in einer Form: Aktionen rechts, die sichere Wahl hat den Fokus. `<dialog>` bringt die
 * oberste Ebene, den Fokus samt Rückgabe und Escape mit.
 */
class DialogService {
  constructor() {
    this.dialog = null;
    this._last = null; // der zuletzt gestellte, noch offene Dialog
    this._busy = false;
    this._cancel = () => {};
  }

  get isOpen() {
    return !!this.dialog?.open;
  }

  _ensureDialog() {
    if (this.dialog?.isConnected) return;
    this.dialog = h('dialog', { id: 'universal-dialog', className: 'dialog' });
    this.dialog.setAttribute('aria-labelledby', 'dialog-title');
    this.dialog.addEventListener('cancel', (e) => {
      e.preventDefault();
      this._cancel();
    });
    // Chromium schließt bei Escape manchmal, ohne vorher zu fragen
    this.dialog.addEventListener('close', () => {
      if (!this.dialog.open) this._cancel();
    });
    this.dialog.addEventListener('keydown', (e) => {
      e.stopPropagation(); // Kürzel gehören dem Dialog, nicht der App dahinter
      if (e.key === 'Escape' && this._busy) e.preventDefault();
    });
    // Klick daneben. Nicht `click`: Der käme auch, wenn man beim Markieren im Textfeld danebengerät
    this.dialog.addEventListener('mousedown', (e) => {
      if (e.target === this.dialog) this._cancel();
    });
    document.body.append(this.dialog);
  }

  /**
   * Es gibt ein Element für alle, ein zweiter Dialog wartet deshalb auf den ersten. `submit` darf keinen
   * weiteren öffnen und auf ihn warten.
   * @param {string} [message] Absätze durch Leerzeilen getrennt
   * @param {Node[]} [body] steht unter dem Text
   * @param {boolean} [danger] die Hauptaktion löscht etwas, den Fokus bekommt dann „Cancel"
   * @param {string|null} [cancel] null: es gibt nur etwas zu bestätigen
   * @param {string} [other] Wahl neben der Hauptaktion, bei der etwas verloren geht
   * @param {boolean} [otherDanger] false, wenn beide Wege gleich viel verwerfen
   * @param {boolean} [wide] zwei Spalten
   * @param {Function} [submit] läuft bei offenem Dialog. Scheitert sie, steht dort der Grund
   * @returns {Promise<any>} false bei Abbruch, 'other', sonst das Ergebnis von `submit` oder true
   */
  _ask(options) {
    const show = () => this._show(options);
    const asked = this._last ? this._last.then(show) : show();
    this._last = asked;
    asked.then(() => {
      if (this._last === asked) this._last = null;
    });
    return asked;
  }

  _show({
    title,
    message = '',
    body = [],
    ok,
    danger = false,
    cancel = 'Cancel',
    other,
    otherDanger = true,
    wide = false,
    submit,
  }) {
    this._ensureDialog();
    this.dialog.classList.toggle('dialog-wide', wide);
    return new Promise((resolve) => {
      const okBtn = button('dialog-confirm-btn', danger ? 'btn-danger' : 'btn-primary', ok, 'submit');
      const cancelBtn = cancel && button('dialog-cancel-btn', 'btn-secondary', cancel);
      const otherBtn = other && button('dialog-other-btn', otherDanger ? 'btn-danger' : 'btn-secondary', other);
      const buttons = [cancelBtn, otherBtn, okBtn].filter(Boolean);
      const error = h('p', { id: 'dialog-error', className: 'dialog-error' });
      error.setAttribute('role', 'alert');
      const form = h(
        'form',
        { noValidate: true },
        h('h2', { id: 'dialog-title' }, title),
        h('div', { id: 'dialog-message' }, ...(message ? message.split('\n\n').map((t) => h('p', {}, t)) : [])),
        ...body,
        error,
        h('div', { className: 'dialog-actions' }, ...buttons),
      );
      const input = form.querySelector('input:not([type="checkbox"])');

      const setBusy = (busy) => {
        this._busy = busy;
        for (const b of buttons) b.disabled = busy;
        okBtn.textContent = busy ? 'Please wait…' : ok;
      };
      const finish = (result) => {
        this._cancel = () => {};
        this.dialog.close();
        resolve(result);
      };
      this._cancel = () => {
        if (!this._busy) finish(false);
      };
      cancelBtn?.addEventListener('click', this._cancel);
      otherBtn?.addEventListener('click', () => finish('other'));
      form.addEventListener('submit', async (e) => {
        e.preventDefault();
        if (this._busy) return;
        if (!submit) return finish(true);
        setBusy(true);
        error.textContent = '';
        try {
          const result = await submit();
          setBusy(false);
          finish(result ?? true);
        } catch (reason) {
          setBusy(false);
          error.textContent = errorText(reason);
          (input ?? okBtn).focus(); // der gesperrte Knopf hatte den Fokus verloren
        }
      });

      this.dialog.replaceChildren(form);
      this.dialog.showModal();
      (input ?? (danger ? cancelBtn : okBtn)).focus();
      input?.select();
    });
  }

  /** @returns {Promise<boolean>} */
  confirm({ title, message, confirmText = 'Continue', danger }) {
    return this._ask({ title, message, ok: confirmText, danger });
  }

  /**
   * Rückfrage, die offen bleibt, bis `submit` durch ist.
   * @param {boolean} [secret] fragt nach Passphrase oder Recovery-Code, `submit` bekommt die Eingabe unverändert
   * @returns {Promise<any>} false bei Abbruch, sonst das Ergebnis von `submit` oder true
   */
  async confirmAsync({ title, message, confirmText, danger, cancel, secret, submit }) {
    if (!secret) return this._ask({ title, message, ok: confirmText, danger, cancel, submit });
    const input = secretInput('dialog-input');
    const done = await this._ask({
      title,
      message,
      body: [h('label', { htmlFor: 'dialog-input' }, 'Passphrase or recovery code'), withEye(input)],
      ok: confirmText,
      submit: () => {
        if (!input.value) throw new Error('Enter the passphrase or the recovery code.');
        return submit(input.value);
      },
    });
    input.value = '';
    return done;
  }

  // ── Verschlüsselung einschalten: drei Dialoge, Escape beendet jeden ohne Folgen ────────────────

  /** @returns {Promise<any>} false bei Abbruch, sonst das Ergebnis von `submit(passphrase)` */
  async newPassphrase(submit) {
    const [first, second] = [secretInput('dialog-input'), secretInput('dialog-repeat')];
    const done = await this._ask({
      title: 'Turn on encryption',
      message:
        'Update Simple Notes on all your devices first. They stop syncing until you enter the passphrase there.\n\n' +
        'The readable notes, images and Markdown files already on the server stay there. No new Markdown files are written.\n\n' +
        'If you lose both the passphrase and the recovery code, nobody can read the notes on the server any more.',
      body: [
        h('label', { htmlFor: 'dialog-input' }, 'Passphrase ', h('small', {}, `At least ${MIN_PASSPHRASE} characters`)),
        withEye(first, second),
        h('label', { htmlFor: 'dialog-repeat' }, 'Repeat passphrase'),
        second,
      ],
      ok: 'Next',
      submit: () => {
        if (first.value.length < MIN_PASSPHRASE) throw new Error(`Use at least ${MIN_PASSPHRASE} characters.`);
        if (first.value !== second.value) throw new Error('The passphrases don’t match.');
        return submit(first.value);
      },
    });
    first.value = '';
    second.value = '';
    return done;
  }

  /** @returns {Promise<boolean>} */
  showRecoveryCode(code) {
    const copy = button('recovery-copy', 'btn-secondary', 'Copy');
    copy.setAttribute('aria-live', 'polite');
    copy.addEventListener('click', async () => {
      try {
        await writeText(code);
        copy.textContent = 'Copied';
      } catch (error) {
        console.error('Failed to copy:', error);
        copy.textContent = 'Not copied';
      }
    });
    return this._ask({
      title: 'Your recovery code',
      message:
        'Write this code down and keep it somewhere safe. If you forget the passphrase, it is the only way to read the notes on the server.',
      body: [h('div', { className: 'recovery' }, h('code', { id: 'recovery-code' }, code), copy)],
      ok: 'Next',
    });
  }

  /**
   * @param {Function} submit läuft erst, wenn der Code stimmt
   * @returns {Promise<any>} false bei Abbruch, 'back' für „noch einmal zeigen", sonst das Ergebnis von `submit`
   */
  async typeRecoveryCode(code, submit) {
    const input = h('input', { type: 'text', id: 'dialog-input', autocomplete: 'off', spellcheck: false });
    const done = await this._ask({
      title: 'Type the recovery code',
      message:
        'This makes sure that you have it. The app then checks the server and syncs once more, which can take a moment.',
      body: [h('label', { htmlFor: 'dialog-input' }, 'Recovery code'), input],
      other: 'Show code again',
      otherDanger: false,
      ok: 'Turn on',
      submit: () => {
        if (normalizeCode(input.value) !== normalizeCode(code)) throw new Error('This is not the code shown before.');
        return submit();
      },
    });
    return done === 'other' ? 'back' : done;
  }

  /** Meldung mit einem Knopf. `message`: eigener Satz oder ein Fehler vom Backend. */
  error({ title = 'That did not work', message }) {
    return this._ask({ title, message: errorText(message), ok: 'OK', cancel: null });
  }

  confirmDeletion(count = 1) {
    return this.confirm(
      count === 1
        ? {
            title: 'Move to trash?',
            message: 'The note stays in the trash for 30 days. Until then you can restore it.',
            confirmText: 'Move to trash',
            danger: true,
          }
        : {
            title: `Move ${count} notes to trash?`,
            message: 'The notes stay in the trash for 30 days. Until then you can restore them.',
            confirmText: 'Move to trash',
            danger: true,
          },
    );
  }

  /**
   * Name für einen neuen Ordner, mit `name` für einen umbenannten.
   * @param {string[]} taken vorhandene Ordner, Groß- und Kleinschreibung zählt wie im Backend nicht
   * @returns {Promise<{name: string, localOnly: boolean}|null>}
   */
  async promptFolderName({ name = '', taken = [] } = {}) {
    const input = h('input', { type: 'text', id: 'dialog-input', value: name, maxLength: 64, autocomplete: 'off' });
    const local = h('input', { type: 'checkbox', id: 'dialog-local-only' });
    const result = await this._ask({
      title: name ? 'Rename folder' : 'New folder',
      body: [
        h('label', { htmlFor: 'dialog-input' }, 'Name'),
        input,
        ...(name ? [] : [h('label', { className: 'dialog-tick' }, local, 'Keep on this device, never sync')]),
      ],
      ok: name ? 'Rename' : 'Create',
      submit: () => {
        const value = input.value.trim();
        if (!value) throw new Error('Enter a name.');
        if (!isValid(value)) throw new Error('The characters / \\ : * ? " < > | are not allowed.');
        if (value !== name && taken.some((other) => other.toLowerCase() === value.toLowerCase())) {
          throw new Error('There is already a folder with this name.');
        }
        return { name: value, localOnly: local.checked };
      },
    });
    return result || null;
  }

  /** @returns {Promise<{confirmed: boolean, keepNotes: boolean}>} */
  async confirmFolderDelete({ folderName, isNotEmpty }) {
    const keep = h('input', { type: 'checkbox', id: 'dialog-keep-notes', checked: true });
    const confirmed = await this._ask({
      title: `Delete folder “${folderName}”?`,
      message: isNotEmpty ? '' : 'The folder is empty.',
      body: isNotEmpty
        ? [
            h('label', { className: 'dialog-tick' }, keep, 'Keep its notes and move them out of the folder'),
            h('p', { className: 'dialog-fine' }, 'Without the tick the notes go to the trash.'),
          ]
        : [],
      ok: 'Delete folder',
      danger: true,
    });
    return { confirmed, keepNotes: keep.checked };
  }

  /**
   * Ordner nicht mehr syncen: Was passiert mit den Kopien auf dem Server?
   * @returns {Promise<'remove'|'keep'|null>}
   */
  async confirmFolderExclude({ folderName }) {
    const choice = await this._ask({
      title: `Keep “${folderName}” on this device?`,
      message:
        'Its notes stay here and are no longer synced. The copies on the server can stay there for your other devices, or be removed.',
      other: 'Remove copies',
      ok: 'Keep copies',
    });
    return choice === 'other' ? 'remove' : choice ? 'keep' : null;
  }

  /**
   * Anderer Server oder Ordner: Notizen mitnehmen oder nicht?
   * @param {{kind: 'server'|'folder'|'both', atRisk: number}} opts
   * @returns {Promise<'migrate'|'replace'|null>}
   */
  async confirmRemoteTargetChange({ kind, atRisk }) {
    const titles = { server: 'Change server', folder: 'Change sync folder', both: 'Change server and folder' };
    const place = kind === 'folder' ? 'folder' : 'server';
    const unsynced =
      atRisk > 0 ? ` ${atRisk === 1 ? '1 note is' : `${atRisk} notes are`} not synced yet and would be lost.` : '';
    const choice = await this._ask({
      title: titles[kind],
      body: [
        h(
          'p',
          {},
          h('b', {}, 'Take notes along'),
          ` uploads your current notes to the new ${place} and merges them with the notes already there.`,
        ),
        h(
          'p',
          {},
          h('b', {}, 'Don’t take along'),
          ` removes the notes on this computer and loads those of the new ${place}.${unsynced}`,
        ),
      ],
      other: 'Don’t take along',
      ok: 'Take notes along',
    });
    return choice === 'other' ? 'replace' : choice ? 'migrate' : null;
  }

  /**
   * Beide Fassungen eines Konflikts nebeneinander, mit derselben Wahl wie im Hinweis über der Notiz.
   * @returns {Promise<'keep_mine'|'use_server'|null>}
   */
  async compareVersions(mine, server) {
    const [mineLines, serverLines] = noteDiff(mine, server);
    const same = ![...mineLines, ...serverLines].some((line) => line.differs);
    const version = (label, note, lines) => {
      const box = h(
        'section',
        { tabIndex: 0 }, // sonst mit der Tastatur nicht zu scrollen
        h('header', {}, h('b', {}, label), h('small', {}, `Edited ${ago(editedAt(note))}`)),
        ...lines.map(({ text, checked, level, title, differs }) => {
          const line = h('p', { className: [title && 'title', differs && 'differs'].filter(Boolean).join(' ') }, text);
          if (level) line.style.marginLeft = '20px';
          if (checked !== undefined) line.insertAdjacentHTML('afterbegin', icon(checked ? 'boxon' : 'box', 15));
          return line;
        }),
      );
      box.setAttribute('aria-label', label);
      return box;
    };
    const choice = await this._ask({
      title: 'Compare versions',
      message: same
        ? 'The text is the same in both versions. Something else was changed, like the order, the color or the folder.'
        : 'Lines that differ are highlighted.',
      body: [
        h(
          'div',
          { className: 'versions' },
          version('Your version', mine, mineLines),
          version('Server version', server, serverLines),
        ),
      ],
      other: 'Use server version',
      otherDanger: false,
      ok: 'Keep mine',
      wide: true,
    });
    return choice === 'other' ? 'use_server' : choice ? 'keep_mine' : null;
  }

  /** `meta` kommt aus `get_image_metadata`, verkleinerte Bilder haben keine Kameradaten mehr. */
  imageInfo(meta) {
    const rows = [
      ['Dimensions', `${meta.widthPx} × ${meta.heightPx} px`],
      ['File size', formatFileSize(meta.fileSizeBytes)],
    ];
    if (meta.dateTaken) rows.push(['Date taken', meta.dateTaken]);
    const camera = [meta.cameraMake, meta.cameraModel].filter(Boolean).join(' ');
    if (camera) rows.push(['Camera', camera]);
    if (meta.iso) rows.push(['ISO', `ISO ${meta.iso}`]);
    if (meta.exposureTime) rows.push(['Exposure time', meta.exposureTime]);
    if (meta.focalLengthMm) rows.push(['Focal length', `${Math.round(meta.focalLengthMm)} mm`]);
    if (meta.gps && Number.isFinite(meta.gps[0]) && Number.isFinite(meta.gps[1])) {
      rows.push(['Location', `${meta.gps[0].toFixed(5)}, ${meta.gps[1].toFixed(5)}`]);
    }
    return this._ask({
      title: 'Picture information',
      body: [h('dl', {}, ...rows.flatMap(([label, value]) => [h('dt', {}, label), h('dd', {}, value)]))],
      ok: 'Close',
      cancel: null,
    });
  }
}

function formatFileSize(bytes) {
  if (bytes < 1024) return `${bytes} B`;
  const units = ['KB', 'MB', 'GB'];
  let value = bytes / 1024;
  let unit = 0;
  while (value >= 1024 && unit < units.length - 1) {
    value /= 1024;
    unit++;
  }
  return `${value.toFixed(1)} ${units[unit]}`;
}

export const dialogService = new DialogService();
