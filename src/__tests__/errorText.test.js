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
    ['WebDAV error: PUT http://nas/notes-e2ee/a.json: 507 Insufficient Storage', 'The server has no space left.'],
    ['WebDAV error: PUT failed (507 Insufficient Storage)', 'The server has no space left.'],
    ['WebDAV error: PUT http://nas/notes-e2ee-assets/a.png: 423 Locked', 'The server has locked a file.'],
    [
      'WebDAV error: GET e2ee.json: 301 Moved Permanently to https://nas.example/dav/notes-e2ee/e2ee.json',
      'The server redirects to https://nas.example/dav.',
    ],
    ['The server redirects to https://nas.example/dav.', 'The server redirects to https://nas.example/dav.'],
    [
      'The server redirects to a different page, https://nas.example/login.',
      'The server redirects to a different page, https://nas.example/login.',
    ],
    ['WebDAV error: GET http://nas:3070/x: 404 Not Found', 'WebDAV error: GET http://nas:3070/x: 404 Not Found.'],
  ];
  for (const [error, text] of cases) expect(errorText(error)).toBe(text);
});
