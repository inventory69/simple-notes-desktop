/** Fehler vom Backend als Satz für den Nutzer. Der genaue Text steht im Protokoll. */
export function connectionErrorText(error) {
  const text = error?.message || String(error);
  if (text.startsWith('Network error')) return 'The server could not be reached.';
  if (text === 'Invalid credentials') return 'The username or password is wrong.';
  return text.replace(/\.?$/, '.');
}
