/**
 * Schmales Fenster: Es ist entweder die Liste oder die Notiz zu sehen, in den Einstellungen die Kategorien oder
 * eine Seite. Das Umschalten macht styles.css, dieselbe Breite steht dort unter „Schmales Fenster".
 */
export const isNarrow = () => window.matchMedia('(max-width: 720px)').matches;
