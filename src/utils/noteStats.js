import { ago } from './time.js';

const words = (text = '') =>
  text
    .replace(/!\[[^\]]*\]\([^)]*\)/g, '')
    .replace(/[#*|_~`>[\]-]+/g, ' ')
    .split(/\s+/)
    .filter(Boolean).length;

/** Zeile unter dem Titel: "Edited 5 min ago · 68 words · Travel". `at`: Zeitpunkt der letzten Änderung. */
export function noteStats(note, at) {
  const parts = [`Edited ${ago(at)}`];
  if (note.noteType === 'CHECKLIST') {
    const items = note.checklistItems ?? [];
    const done = items.filter((item) => item.isChecked).length;
    parts.push(`${items.length - done} open`, `${done} done`);
  } else {
    const count = words(note.content);
    parts.push(`${count} ${count === 1 ? 'word' : 'words'}`);
  }
  if (note.folderName) parts.push(note.folderName);
  return parts.join(' · ');
}
