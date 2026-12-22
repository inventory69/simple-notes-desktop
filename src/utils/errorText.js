/** Fehler vom Backend als Satz für den Nutzer. Der genaue Text steht im Protokoll oder in der Konsole. */
export function errorText(error) {
  const text = error?.message || String(error);
  if (text.startsWith('Network error')) return 'The server could not be reached.';
  if (text === 'Invalid credentials') return 'The username or password is wrong.';
  // Linux und macOS melden 28, Windows 112
  if (/os error (28|112)\b/.test(text)) return 'The disk is full.';
  if (text.startsWith('Storage error')) return 'The app cannot write to its data folder.';
  return /[.!?]$/.test(text) ? text : `${text}.`;
}
