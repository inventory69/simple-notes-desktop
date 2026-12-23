import { errorText, REDIRECT, redirectHint } from './errorText.js';

/** Texts for the state from `e2ee_status` (reasons: `AppError::e2ee_why` in error.rs). */
const BLOCKED = {
  e2ee_active: {
    text: 'This sync folder is end-to-end encrypted. Enter the passphrase or the recovery code to sync on this computer.',
    action: 'unlock',
    label: 'Unlock',
  },
  e2ee_marker_gone: {
    text: 'The encryption file e2ee.json is missing on the server. Was encryption turned off, here or on another device?',
    action: 'leave',
    label: 'Sync without encryption',
  },
  e2ee_newer_version: {
    text: 'This sync folder uses a newer encryption format. Update the app to sync.',
  },
};

/** Was nach einem Halt weiterhilft, steht hinter dem Grund: beim Einschalten, beim Ausschalten. */
const REMEDIES = [
  [/^Network error/, 'This continues by itself once it answers.', 'Try again once it answers.'],
  [
    /^Invalid credentials$/,
    'Enter the current password under Connection, then choose Connect.',
    'Enter the current password under Connection, then try again.',
  ],
  [/^The server has locked a file/, 'This continues by itself in a few minutes.', 'Try again in a few minutes.'],
  [
    /^The server has no space left/,
    'The encrypted copy needs as much space again as your notes and images. Free some space, then continue, or cancel.',
    'The readable copy needs as much space again as your notes and images. Free some space, then try again.',
  ],
  [
    REDIRECT,
    'Cancel, enter that address under Connection, then turn on encryption again.',
    'Enter that address under Connection, then turn off encryption again.',
  ],
  [/^These files on the server can't be read/, 'Check them there, then continue.', 'Check them there, then try again.'],
  [
    /^The disk is full/,
    'Free some space on this computer, then continue.',
    'Free some space on this computer, then try again.',
  ],
];

/** `reason` als Satz und was hilft. */
function withRemedy(reason, off) {
  const sentence = errorText(reason);
  const remedy = REMEDIES.find(([pattern]) => pattern.test(reason) || pattern.test(sentence));
  return remedy ? `${sentence} ${remedy[off ? 2 : 1]}` : sentence;
}

const TURNING_ON = {
  title: 'Encrypting your notes',
  verb: 'Encrypting',
  begin: 'Preparing the encrypted folder',
  end: 'Finishing',
};
const TURNING_OFF = {
  title: 'Turning off encryption',
  verb: 'Decrypting',
  begin: 'Reading the encrypted notes',
  end: 'Removing the encrypted copy',
};

function describeProgress({ off, phase, done, total }) {
  const { title, verb, begin, end } = off ? TURNING_OFF : TURNING_ON;
  const doing = { COPY: verb, VERIFY: 'Checking' }[phase];
  const count = doing && total > 0 ? `${doing} ${done} of ${total}` : null;
  const last = phase === 'PUBLISH';
  return {
    title,
    text: 'You can keep writing. New changes are uploaded when this is done.',
    progress: doing ? `${count ?? doing} files` : last ? end : begin,
    short: count ?? (last ? 'Finishing…' : `${verb}…`), // für die Fußzeile, dort ist wenig Platz
    done,
    total: count ? total : 0,
    cancel: !last, // dort ist es zu spät, solange der Server antwortet
  };
}

/** Dieses Gerät schaltet gerade ein oder aus, `migration` aus `e2ee_status`. */
function describeMigration(migration, syncError) {
  const { off, running, phase, error, ask } = migration;
  if (running) return describeProgress(migration);
  if (off) {
    return {
      title: 'Encryption is still on',
      text: withRemedy(error, off),
      paused: false, // verschlüsselt geht es normal weiter
      cancel: true,
      action: 'retry_off',
      label: 'Try again',
    };
  }
  if (!phase) {
    return {
      title: 'Encryption can’t continue',
      text: 'The saved progress on this computer can’t be read. Cancel, then turn on encryption again. Your notes are not affected.',
      short: 'Encryption stopped',
      action: 'cancel',
      label: 'Cancel',
    };
  }
  const next =
    ask === 'replace_leftover' ? { action: 'replace', label: 'Replace…' } : { action: 'continue', label: 'Continue' };
  // Ohne Verbindung läuft der Auftrag gar nicht erst an, dann kennt nur der letzte Sync den Grund
  const reason = error ?? (syncError?.startsWith('Sync paused') ? null : syncError);
  if (!reason) {
    return {
      title: 'Encryption is not finished yet',
      text: 'It continues as soon as the server answers.',
      short: 'Encryption paused',
      cancel: true,
      ...next,
    };
  }
  return {
    title: 'Encryption has stopped',
    text: withRemedy(reason),
    short: 'Encryption stopped',
    cancel: true,
    ...next,
  };
}

/**
 * What the user has to know or do, `null` if sync just runs.
 * @param {Object} status from `e2eeStatus`
 * @param {?string} [syncError] why the last sync failed
 */
export function encryptionWarning({ blocked, undecryptable, migration }, syncError) {
  if (migration) return { paused: true, ...describeMigration(migration, syncError) };
  if (blocked) {
    const reason = BLOCKED[blocked] ?? { text: 'This sync folder is end-to-end encrypted.' };
    return { title: 'Sync is paused', paused: true, ...reason };
  }
  if (!undecryptable) return null;
  const notes = undecryptable === 1 ? '1 note' : `${undecryptable} notes`;
  return {
    title: `${notes} can’t be decrypted`,
    text: 'The files on the server and any local copies stay unchanged. Check the activity log for details.',
  };
}

/** The same for the settings, where the normal state is shown too. Offline there is only unfinished encryption. */
export function describeEncryption(status, { offline = false, syncError } = {}) {
  if (offline) {
    if (!status.migration || status.migration.off) return null;
    return { title: 'Encryption is not finished yet', text: 'It continues when you turn off offline mode.', state: '' };
  }
  const warning = encryptionWarning(status, syncError);
  if (warning?.paused) return { ...warning, state: status.encrypted ? 'On' : '' };
  return status.encrypted
    ? {
        state: 'On',
        text: 'Notes, folders and images are encrypted before they are uploaded',
        action: 'turn_off',
        label: 'Turn off',
        ...warning,
      }
    : {
        state: 'Off',
        text: 'Your notes are stored readable on the server',
        action: 'turn_on',
        label: 'Turn on',
      };
}

/**
 * Hinweis in der Liste und Einstellungen zeigen dasselbe, jeder in seinen Elementen. Texte nur anfassen, wenn
 * sie neu sind, sonst liest ein Screenreader sie bei jeder kopierten Datei vor.
 */
export function showEncryption({ title, text, progress, button, cancel }, view, onAction) {
  const put = (el, value) => {
    if (el.textContent !== value) el.textContent = value;
  };
  if (title) put(title, view.title);
  put(text, title || !view.title ? view.text : `${view.title}. ${view.text}`);

  const [label, bar] = progress.children;
  progress.hidden = !view.progress;
  put(label, view.progress ?? '');
  if (view.total) {
    bar.max = view.total;
    bar.value = view.done;
  } else {
    bar.removeAttribute('value');
  }

  const focused = document.activeElement;
  put(button, view.label ?? '');
  button.hidden = !view.action;
  const main = ['unlock', 'continue', 'replace', 'retry_off'].includes(view.action);
  button.className = main ? 'btn-primary' : 'btn-secondary';
  button.onclick = () => onAction(view.action);
  if (!cancel) return;
  cancel.hidden = !view.cancel;
  cancel.onclick = () => onAction('cancel');
  // Verschwindet der Knopf mit dem Fokus, bekommt ihn der andere
  if (focused === button && button.hidden && !cancel.hidden) cancel.focus();
  if (focused === cancel && cancel.hidden && !button.hidden) button.focus();
}

/**
 * Rückfrage vom Backend als Dialog.
 * @param {{ask: string, text: string}} question
 * @param {string} folder Sync-Ordner
 */
export function questionText({ ask, text }, folder) {
  const reason = errorText(text);
  return {
    replace_leftover: {
      title: 'Replace old encrypted notes?',
      message: `${reason}\n\nIf you continue, that folder is deleted. The notes on this computer and the readable ones on the server stay.`,
      confirmText: 'Delete and turn on',
      danger: true,
    },
    skip_missing_images: {
      title: 'Continue without these images?',
      message: `${reason}\n\nIf another device still has them, it uploads them once you enter the passphrase there.`,
      confirmText: 'Continue without them',
    },
    delete_unproven: {
      title: 'Delete the unfinished copy?',
      message: `${reason}\n\nOnly delete it if no other device is doing that.`,
      confirmText: 'Delete copy',
      danger: true,
    },
    // Nach PUBLISH können andere Geräte schon beigetreten sein, dann vernichtete Löschen ihre Notizen
    only_here: {
      title: 'Cancel only on this computer?',
      message: `${reason.replace(/\.$/, '')}, so the encrypted copy can’t be deleted now. Your notes on this computer stay as they are.\n\nIf the server comes back and asks for the passphrase, enter it first. Only if the app then says that the other device hasn’t finished encrypting yet, delete the folders “${folder}-e2ee” and “${folder}-e2ee-assets” on the server. In any other case, deleting them can destroy notes.`,
      confirmText: 'Cancel here',
      danger: true,
    },
  }[ask];
}

/** Warum das Ein- oder Ausschalten nicht begann. Eine Umleitung fällt schon vorher auf. */
export function startError(error) {
  const hint = redirectHint(error);
  return `${errorText(error)}${hint && `${hint} Nothing was changed.`}`;
}

/** Recovery-Code in jeder Schreibweise, wie `normalize_recovery_code` in crypto.rs. */
export const normalizeCode = (input) =>
  input
    .replace(/[^a-z0-9]/gi, '')
    .toUpperCase()
    .replace(/O/g, '0')
    .replace(/[IL]/g, '1');
