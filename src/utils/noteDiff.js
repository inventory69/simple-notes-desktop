import { byOrder, normalize } from './checklistNesting.js';
import { imagePlaceholderText } from './imageAltTokens.js';

/** Eine Notiz als Zeilen, wie man sie liest: Titel, dann Einträge oder Text ohne Leerzeilen. */
function lines(note) {
  const body =
    note.noteType === 'CHECKLIST'
      ? normalize(byOrder(note.checklistItems ?? [])).map((item) => ({
          text: item.text.trim(),
          checked: item.isChecked,
          level: item.indentationLevel ?? 0,
        }))
      : imagePlaceholderText(note.content ?? '')
          .split('\n')
          .map((text) => ({ text: text.trimEnd() }));
  return [{ text: note.title?.trim() || 'Untitled', title: true }, ...body].filter((line) => line.text);
}

/**
 * Die Zeilen beider Fassungen. `differs`: Diese Zeile hat in der anderen kein Gegenstück.
 * ponytail: verschobene Zeilen gelten als gleich, für die Entscheidung reicht das.
 */
export function noteDiff(a, b) {
  const sides = [lines(a), lines(b)];
  const [keysA, keysB] = sides.map((side) => side.map((line) => JSON.stringify(line)));
  return [
    [sides[0], keysA, [...keysB]],
    [sides[1], keysB, [...keysA]],
  ].map(([side, keys, rest]) =>
    side.map((line, i) => {
      const at = rest.indexOf(keys[i]);
      if (at >= 0) rest.splice(at, 1); // jede Zeile zählt nur einmal
      return { ...line, differs: at < 0 };
    }),
  );
}
