import { expect, it } from 'vitest';
import { noteStats } from '../utils/noteStats.js';

it('counts words without markdown and pictures', () => {
  const content =
    '# Two words\n\n- [ ] **three** `more` items\n\n![a photo|50%](.assets/x.png)\n\n| a | b |\n| --- | --- |';
  expect(noteStats({ noteType: 'TEXT', content, folderName: 'Work' }, Date.now())).toBe(
    'Edited just now · 7 words · Work',
  );
  expect(noteStats({ noteType: 'TEXT', content: 'Hi' }, Date.now())).toBe('Edited just now · 1 word');
});
