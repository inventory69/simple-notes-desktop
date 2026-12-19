import { describe, expect, it } from 'vitest';
import {
  canIndent,
  finishDrag,
  indent,
  levelForNewRowAfter,
  move,
  normalize,
  openRowCount,
  outdent,
  remove,
  sortGroups,
  toggle,
} from '../utils/checklistNesting.js';

// Kurzschreibweise wie ChecklistNestingTest.kt (Android): `-` vorne = Ebene 1, `*` hinten = abgehakt.
// "A -a1 B*" = offener Oberpunkt A mit Unterpunkt a1, danach abgehakter Oberpunkt B.
const list = (s) =>
  s.split(' ').map((token, i) => {
    const name = token.replace(/^-/, '').replace(/\*$/, '');
    return {
      id: name,
      text: name,
      isChecked: token.endsWith('*'),
      order: i,
      originalOrder: i,
      createdAt: i,
      indentationLevel: token.startsWith('-') ? 1 : 0,
    };
  });
const spec = (items) =>
  items.map((i) => `${(i.indentationLevel ?? 0) > 0 ? '-' : ''}${i.text}${i.isChecked ? '*' : ''}`).join(' ');

describe('checklistNesting (Android-Parität)', () => {
  it('openRowCount zählt Zeilen offener Gruppen samt abgehakter Unterpunkte', () => {
    expect(openRowCount(list('A -a1* -a2 B* -b1*'))).toBe(3);
    expect(openRowCount(list('A* -a1*'))).toBe(0);
  });

  it('normalize kappt Ebenen, macht die erste Zeile zum Oberpunkt und hakt Kinder abgehakter Oberpunkte ab', () => {
    const items = list('-A B C* -c1').map((i) => (i.id === 'B' ? { ...i, indentationLevel: 3 } : i));
    expect(spec(normalize(items))).toBe('A -B C* -c1*');
  });

  it('sortiert in allen Optionen gruppenweise, Unterpunkte bleiben beim Oberpunkt', () => {
    const items = list('B -b1 A* -a1* C');
    expect(spec(sortGroups(items, 'MANUAL'))).toBe('B -b1 C A* -a1*');
    expect(spec(sortGroups(items, 'UNCHECKED_FIRST'))).toBe('B -b1 C A* -a1*');
    expect(spec(sortGroups(items, 'CHECKED_FIRST'))).toBe('A* -a1* B -b1 C');
    expect(spec(sortGroups(items, 'ALPHABETICAL_ASC'))).toBe('A* -a1* B -b1 C');
    expect(spec(sortGroups(items, 'ALPHABETICAL_DESC'))).toBe('C B -b1 A* -a1*');
  });

  it('UNCHECKED_FIRST_ALPHABETICAL sortiert offene und erledigte Gruppen je A bis Z (wie Android)', () => {
    expect(spec(sortGroups(list('c D* b -z A* -x*'), 'UNCHECKED_FIRST_ALPHABETICAL'))).toBe('b -z c A* -x* D*');
  });

  it('flache Listen sortieren wie bisher (MANUAL nach originalOrder)', () => {
    const items = list('A B C*').map((i, n) => ({ ...i, originalOrder: [2, 0, 1][n] }));
    expect(spec(sortGroups(items, 'MANUAL'))).toBe('B A C*');
  });

  it('toggle: Oberpunkt nimmt Unterpunkte mit, Unterpunkt aufhaken hakt den Oberpunkt auf', () => {
    expect(spec(toggle(list('A -a1 -a2'), 'A', true))).toBe('A* -a1* -a2*');
    expect(spec(toggle(list('A* -a1* -a2*'), 'A', false))).toBe('A -a1* -a2*');
    expect(spec(toggle(list('A* -a1* -a2*'), 'a1', false))).toBe('A -a1 -a2*');
    expect(spec(toggle(list('A -a1'), 'a1', true))).toBe('A -a1*');
  });

  it('move über den Trenner übernimmt den Abschnitt, ganz nach oben gezogen wird ein Unterpunkt offen', () => {
    expect(spec(move(list('A B*'), 0, 1))).toBe('B* A*');
    expect(spec(move(list('A -a1* B*'), 1, 0))).toBe('a1 A B*');
  });

  it('finishDrag hängt frühere Unterpunkte hinter den Oberpunkt und rückt mitten in Gruppen ein', () => {
    // A mit a1 hinter B gezogen: Zwischenstand "B A a1 C", a1 wird wieder Unterpunkt von A
    const mid = list('B A a1 C');
    expect(spec(finishDrag(mid, 'A', ['a1']))).toBe('B A -a1 C');
    expect(spec(finishDrag(list('B C -b1'), 'C', []))).toBe('B -C -b1');
  });

  it('Oberpunkt ziehen ändert keine Haken seiner Unterpunkte', () => {
    const drag = (s, id, to, childIds) => {
      const items = list(s);
      const from = items.findIndex((i) => i.id === id);
      return spec(finishDrag(move(items, from, to), id, childIds));
    };
    // Erste Gruppe: der abgehakte a1 steht zwischendurch ohne Oberpunkt ganz oben
    expect(drag('A -a1* -a2 B', 'A', 3, ['a1', 'a2'])).toBe('B A -a1* -a2');
    // Sortierungen ohne Trenner: die Unterpunkte stehen zwischendurch unter einem abgehakten Oberpunkt
    expect(drag('A* B -b1 C', 'B', 3, ['b1'])).toBe('A* C B -b1');
  });

  it('indent/outdent und neue Zeile nach Oberpunkt', () => {
    const items = list('A B -b1 C*');
    expect(canIndent(items, 0)).toBe(false);
    expect(canIndent(items, 3)).toBe(false); // erste Zeile des erledigten Abschnitts
    expect(spec(indent(items, 'B'))).toBe('A -B -b1 C*');
    expect(spec(outdent(list('A -a1 -a2'), 'a1'))).toBe('A -a2 a1');
    expect(levelForNewRowAfter(items, 1)).toBe(1);
    expect(levelForNewRowAfter(items, 0)).toBe(0);
  });

  it('remove macht Unterpunkte eines gelöschten Oberpunkts zu Oberpunkten', () => {
    expect(spec(remove(list('A -a1 -a2 B'), 'A'))).toBe('a1 a2 B');
    expect(spec(remove(list('A -a1 -a2 B'), 'a1'))).toBe('A -a2 B');
  });
});
