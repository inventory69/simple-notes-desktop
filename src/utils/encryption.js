/**
 * Texts for the state from `e2ee_status` (reasons: `AppError::e2ee_why` in error.rs).
 * Turning encryption on and off stays in the Android app.
 */
const BLOCKED = {
  e2ee_active: {
    text: 'Sync paused: this sync folder is end-to-end encrypted. Enter the passphrase or the recovery code to sync on this computer.',
    action: 'unlock',
    label: 'Unlock',
  },
  e2ee_marker_gone: {
    text: 'Sync paused: the encryption file e2ee.json is missing on the server. Was encryption turned off on another device?',
    action: 'leave',
    label: 'Sync without encryption',
  },
  e2ee_newer_version: {
    text: 'Sync paused: this sync folder uses a newer encryption format. Update the app to sync.',
  },
};

/** What the user has to know or do, `null` if sync just runs. */
export function encryptionWarning({ blocked, undecryptable }) {
  if (blocked) return BLOCKED[blocked] ?? { text: 'Sync paused: this sync folder is end-to-end encrypted.' };
  if (!undecryptable) return null;
  const notes = undecryptable === 1 ? '1 note' : `${undecryptable} notes`;
  return {
    text: `${notes} on the server can't be decrypted. The files and any local copies stay unchanged. Check the activity log for details.`,
  };
}

/** The same for the settings, where the normal state is shown too. */
export function describeEncryption(status) {
  return (
    encryptionWarning(status) ?? {
      text: status.encrypted
        ? 'On. Notes, folders and images are encrypted before they are uploaded.'
        : 'Off. You can turn it on in the Android app.',
    }
  );
}
