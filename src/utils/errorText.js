/**
 * Umleitung auf eine andere Adresse, als fertiger Satz oder vom `StrictClient` in webdav.rs, der keiner folgt. Ohne
 * den Teil ab `{sync_folder}-e2ee` ist es die Adresse, die in die Einstellungen gehört.
 */
export const REDIRECT =
  /(?:: 30[12378] .*|^The server redirects) to (\S+?)(?:\/[\w-]+-e2ee(?:-assets)?(?:\/\S*)?)?\.?$/;

/** Fehler vom Backend als Satz für den Nutzer. Der genaue Text steht im Protokoll oder in der Konsole. */
export function errorText(error) {
  const text = error?.message || String(error);
  if (text.startsWith('Network error')) return 'The server could not be reached.';
  if (text === 'Invalid credentials') return 'The username or password is wrong.';
  // Linux und macOS melden 28, Windows 112
  if (/os error (28|112)\b/.test(text)) return 'The disk is full.';
  if (text.startsWith('Storage error')) return 'The app cannot write to its data folder.';
  if (/[:(] ?507 /.test(text)) return 'The server has no space left.';
  // Nextcloud hält eine Datei nach einem abgerissenen Upload noch einige Minuten gesperrt
  if (/[:(] ?423 /.test(text)) return 'The server has locked a file.';
  const redirect = REDIRECT.exec(text);
  if (redirect) return `The server redirects to ${redirect[1]}.`;
  return /[.!?]$/.test(text) ? text : `${text}.`;
}

/** Was bei einer Umleitung zu tun ist, sonst leer. */
export const redirectHint = (error) =>
  REDIRECT.test(error?.message || error) ? ' Enter that address under “WebDAV server”.' : '';
