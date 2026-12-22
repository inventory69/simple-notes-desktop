import { expect, it } from 'vitest';
import { noteDiff } from '../utils/noteDiff.js';

const marked = (a, b) => noteDiff(a, b).map((side) => side.filter((line) => line.differs).map((line) => line.text));

it('marks the lines of a text that the other version does not have', () => {
  const a = { title: 'Trip', content: 'Train\n\nHotel\nHotel\nMuseum' };
  const b = { title: 'Trip', content: 'Hotel\nTrain\nBeach' };
  expect(marked(a, b)).toEqual([['Hotel', 'Museum'], ['Beach']]);
  expect(marked(a, { ...a, color: '#FF0000' })).toEqual([[], []]);
  expect(marked({ title: '', content: '' }, { title: 'Trip', content: '' })).toEqual([['Untitled'], ['Trip']]);
});

it('compares items of a checklist with their tick and level', () => {
  const item = (text, isChecked, order, indentationLevel) => ({ text, isChecked, order, indentationLevel });
  const list = (...checklistItems) => ({ title: 'Shop', noteType: 'CHECKLIST', checklistItems });
  const a = list(item('Basil', false, 1, 1), item('Market', false, 0), item('Milk', true, 2));
  const b = list(item('Market', false, 0), item('Basil', false, 1), item('Milk', false, 2));
  const [mine] = noteDiff(a, b);
  expect(mine.map((line) => [line.text, line.differs])).toEqual([
    ['Shop', false],
    ['Market', false],
    ['Basil', true],
    ['Milk', true],
  ]);
});
