/**
 * Unterpunkte in Checklisten, Android-Parität (models/ChecklistNesting.kt + ChecklistSorter.kt, v2.24.0).
 *
 * Genau eine Ebene, das Modell bleibt eine flache Liste mit `indentationLevel` (0 oder 1). Eine
 * **Gruppe** ist ein Oberpunkt plus die direkt folgenden Zeilen mit Ebene 1; Zugehörigkeit ergibt
 * sich allein aus der Position in der Liste (nach `order`). Der **Abschnitt** einer Zeile (über oder
 * unter dem Trenner) ist der Zustand ihres Oberpunkts: ein abgehakter Unterpunkt bleibt bei seinem
 * offenen Oberpunkt, nur ganze Gruppen wandern.
 *
 * Alle Funktionen sind rein: sie geben neue Arrays zurück und kopieren nur geänderte Einträge.
 */

export const MAX_LEVEL = 1;

/** Einzug je Ebene in Markdown und Text (GFM-verschachtelte Task-Liste), wie Android. */
export const TEXT_INDENT = '  ';

const isChild = (item) => (item.indentationLevel ?? 0) > 0;

/**
 * Ebene auf 0..MAX_LEVEL kappen, die erste Zeile ist immer Oberpunkt (Keep-Import kennt bis zu 3
 * Ebenen). Unterpunkte eines abgehakten Oberpunkts werden abgehakt (Invariante wie Android): sonst
 * stünde ein offener Eintrag unter dem Trenner.
 */
export function normalize(items) {
  let parentChecked = false;
  return items.map((item, i) => {
    const raw = item.indentationLevel ?? 0;
    const level = i === 0 ? 0 : Math.min(Math.max(raw, 0), MAX_LEVEL);
    if (level === 0) parentChecked = item.isChecked;
    const checked = item.isChecked || (level > 0 && parentChecked);
    return level === raw && checked === item.isChecked
      ? item
      : { ...item, indentationLevel: level, isChecked: checked };
  });
}

/** Strukturreihenfolge: nach `order`, so wie Android die Liste speichert. */
export function byOrder(items) {
  return [...items].sort((a, b) => (a.order ?? 0) - (b.order ?? 0));
}

/** Index des Oberpunkts der Gruppe von `index`. */
export function groupStart(items, index) {
  let i = index;
  while (i > 0 && isChild(items[i])) i--;
  return i;
}

/** [start, end) der Gruppe von `index`. */
export function groupRange(items, index) {
  const start = groupStart(items, index);
  let end = start + 1;
  while (end < items.length && isChild(items[end])) end++;
  return [start, end];
}

/** true, wenn `index` im erledigten Abschnitt steht (sein Oberpunkt ist abgehakt). */
export function inCheckedSection(items, index) {
  return items[groupStart(items, index)].isChecked;
}

/** Zeilen in Gruppen mit offenem Oberpunkt. Ersetzt `filter(!isChecked).length` als Trenner-Position. */
export function openRowCount(items) {
  let parentChecked = false;
  let count = 0;
  items.forEach((item, i) => {
    if (i === 0 || !isChild(item)) parentChecked = item.isChecked;
    if (!parentChecked) count++;
  });
  return count;
}

/** Zerlegt `items` in Gruppen (Oberpunkt zuerst). */
export function groups(items) {
  const result = [];
  items.forEach((item) => {
    if (result.length === 0 || !isChild(item)) result.push([item]);
    else result[result.length - 1].push(item);
  });
  return result;
}

const manualKey = (item) => item.originalOrder ?? item.order ?? 0;

/**
 * Anzeige-Reihenfolge für `sortOption`: sortiert werden Gruppen nach ihrem Oberpunkt, Unterpunkte
 * bleiben in ihrer Gruppe in ihrer Reihenfolge. Flache Listen = Gruppen der Größe 1, also
 * dasselbe Ergebnis wie die bisherige flache Sortierung.
 */
export function sortGroups(items, sortOption) {
  const all = groups(normalize(byOrder(items)));
  const open = all.filter((g) => !g[0].isChecked);
  const done = all.filter((g) => g[0].isChecked);
  const by =
    (key, desc = false) =>
    (a, b) =>
      desc ? key(b[0]) - key(a[0]) : key(a[0]) - key(b[0]);
  let sorted;
  switch (sortOption) {
    case 'ALPHABETICAL_ASC':
      sorted = [...all].sort((a, b) => a[0].text.localeCompare(b[0].text));
      break;
    case 'ALPHABETICAL_DESC':
      sorted = [...all].sort((a, b) => b[0].text.localeCompare(a[0].text));
      break;
    case 'UNCHECKED_FIRST':
      sorted = [...open, ...done];
      break;
    case 'UNCHECKED_FIRST_ALPHABETICAL': {
      const alpha = (a, b) => a[0].text.localeCompare(b[0].text);
      sorted = [...open.sort(alpha), ...done.sort(alpha)];
      break;
    }
    case 'CHECKED_FIRST':
      sorted = [...done, ...open];
      break;
    case 'CREATION_DATE':
      sorted = [...open.sort(by((i) => i.createdAt ?? 0)), ...done.sort(by((i) => i.createdAt ?? 0))];
      break;
    case 'CREATION_DATE_DESC':
      sorted = [...open.sort(by((i) => i.createdAt ?? 0, true)), ...done.sort(by((i) => i.createdAt ?? 0, true))];
      break;
    default:
      // MANUAL (Android ChecklistSorter): Gruppen je Abschnitt nach originalOrder des Oberpunkts
      sorted = [...open.sort(by(manualKey)), ...done.sort(by(manualKey))];
  }
  return sorted.flat();
}

/**
 * Abhaken mit Gruppenregeln: Oberpunkt abhaken hakt alle Unterpunkte mit ab, aufhaken ändert nur
 * ihn. Unterpunkt aufhaken unter abgehaktem Oberpunkt hakt auch den Oberpunkt auf. Sonst ändert sich
 * nur die Zeile. `items` in Strukturreihenfolge.
 */
export function toggle(items, id, checked) {
  const index = items.findIndex((i) => i.id === id);
  if (index < 0) return items;
  const [start, end] = groupRange(items, index);
  const isParent = index === start;
  return items.map((item, i) => {
    if (i === index) return { ...item, isChecked: checked };
    if (isParent && checked && i >= start && i < end && !item.isChecked) return { ...item, isChecked: true };
    if (!isParent && !checked && i === start && item.isChecked) return { ...item, isChecked: false };
    return item;
  });
}

/**
 * Ein Zug beim Ziehen (Anzeige-Liste). Wechselt die Zeile den Abschnitt, übernimmt sie dessen
 * Zustand. Ein Unterpunkt, der dabei an einen Oberpunkt des anderen Abschnitts geriete (direkt unter
 * den Trenner oder ganz nach oben), wird selbst Oberpunkt und übernimmt den Zustand seines Abschnitts.
 * Ohne `normalize` (anders als Android): die Unterpunkte eines gezogenen Oberpunkts stehen hier noch
 * verwaist und würden unter einem abgehakten Vorgänger mit abgehakt. Erst `finishDrag` räumt auf.
 */
export function move(items, fromIndex, toIndex) {
  if (fromIndex < 0 || toIndex < 0 || fromIndex >= items.length || toIndex >= items.length) return items;
  const fromChecked = inCheckedSection(items, fromIndex);
  const toChecked = inCheckedSection(items, toIndex);
  const list = [...items];
  const [item] = list.splice(fromIndex, 1);
  list.splice(toIndex, 0, fromChecked !== toChecked ? { ...item, isChecked: toChecked } : item);
  if (isChild(list[toIndex]) && inCheckedSection(list, toIndex) !== toChecked) {
    list[toIndex] = { ...list[toIndex], indentationLevel: 0, isChecked: toChecked };
  }
  return list;
}

/**
 * Drag-Ende. `formerChildIds` sind die Unterpunkte, die der gezogene Oberpunkt beim Start hatte; sie
 * rücken direkt hinter ihn. Landet die Zeile mitten in einer Gruppe (Nachfolger hat Ebene 1), wird
 * sie Unterpunkt. Ist der neue Oberpunkt abgehakt, werden alle Zeilen der Gruppe abgehakt.
 */
export function finishDrag(items, draggedId, formerChildIds) {
  const children = formerChildIds.map((id) => items.find((i) => i.id === id)).filter(Boolean);
  const list = items.filter((i) => !formerChildIds.includes(i.id));
  const at = list.findIndex((i) => i.id === draggedId);
  if (at < 0) return normalize(items);
  const intoGroup = list[at + 1] !== undefined && isChild(list[at + 1]);
  let level = list[at].indentationLevel ?? 0;
  if (intoGroup) level = 1;
  else if (children.length > 0) level = 0;
  list[at] = { ...list[at], indentationLevel: level };
  list.splice(at + 1, 0, ...children.map((c) => ({ ...c, indentationLevel: 1 })));
  const normalized = normalize(list);
  const [start, end] = groupRange(
    normalized,
    normalized.findIndex((i) => i.id === draggedId),
  );
  if (!normalized[start].isChecked) return normalized;
  return normalized.map((item, i) => (i >= start && i < end && !item.isChecked ? { ...item, isChecked: true } : item));
}

/** Einrücken nur, wenn darüber eine Zeile desselben Abschnitts steht (nicht die erste Zeile einer Sektion). */
export function canIndent(items, index) {
  return (
    index > 0 &&
    (items[index].indentationLevel ?? 0) < MAX_LEVEL &&
    inCheckedSection(items, index - 1) === items[index].isChecked
  );
}

/** Einrücken: die Zeile wird Unterpunkt der Gruppe darüber, eigene Unterpunkte gehen mit. */
export function indent(items, id) {
  const index = items.findIndex((i) => i.id === id);
  if (index < 0 || !canIndent(items, index)) return items;
  return items.map((item, i) => (i === index ? { ...item, indentationLevel: 1 } : item));
}

/**
 * Ausrücken: die Zeile wird Oberpunkt und rückt ans Ende ihrer bisherigen Gruppe, damit die folgenden
 * Geschwister bei ihrem Oberpunkt bleiben.
 */
export function outdent(items, id) {
  const index = items.findIndex((i) => i.id === id);
  if (index < 0 || !isChild(items[index])) return items;
  const groupEnd = groupRange(items, index)[1] - 1;
  const list = [...items];
  const [row] = list.splice(index, 1);
  list.splice(groupEnd, 0, { ...row, indentationLevel: 0 });
  return list;
}

/** Ebene einer neuen Zeile hinter `index`: erbt die Folgezeile, wenn die Unterpunkt ist, sonst die aktuelle Zeile. */
export function levelForNewRowAfter(items, index) {
  return items[index + 1] !== undefined && isChild(items[index + 1]) ? 1 : (items[index].indentationLevel ?? 0);
}

/** Löschen: Unterpunkte eines gelöschten Oberpunkts werden Oberpunkte. */
export function remove(items, id) {
  const index = items.findIndex((i) => i.id === id);
  if (index < 0) return items;
  const [start, end] = isChild(items[index]) ? [0, 0] : groupRange(items, index);
  return normalize(
    items
      .map((item, i) => {
        if (i === index) return null;
        if (i >= start && i < end && isChild(item)) return { ...item, indentationLevel: 0 };
        return item;
      })
      .filter(Boolean),
  );
}

/** Leere Zeilen entfernen wie `remove` (Speichern verwirft sie): Unterpunkte eines leeren Oberpunkts werden Oberpunkte. */
export function withoutBlank(items) {
  return items.filter((i) => i.text.trim() === '').reduce((acc, blank) => remove(acc, blank.id), items);
}
