import { expect, it } from 'vitest';
import { errorText } from '../utils/errorText.js';

it('turns errors of the backend into sentences', () => {
  const cases = [
    ['Network error: error sending request for url (http://nas/)', 'The server could not be reached.'],
    ['Invalid credentials', 'The username or password is wrong.'],
    ['Storage error: local.json: No space left on device (os error 28)', 'The disk is full.'],
    ['Storage error: settings.json: Permission denied (os error 13)', 'The app cannot write to its data folder.'],
    [new Error('Note not found: 1'), 'Note not found: 1.'],
    ['Wrong passphrase or recovery code.', 'Wrong passphrase or recovery code.'],
  ];
  for (const [error, text] of cases) expect(errorText(error)).toBe(text);
});
