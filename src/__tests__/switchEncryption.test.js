import { beforeEach, describe, expect, it, vi } from 'vitest';

vi.mock('@tauri-apps/plugin-opener', () => ({ openUrl: vi.fn() }));
vi.mock('../services/noteService.js', () => ({ default: { reload: vi.fn() } }));

import { App } from '../main.js';
import noteService from '../services/noteService.js';

describe('switching the encryption with a note open', () => {
  let app;
  let calls;
  let saved;
  const run = () => calls.push('run');

  beforeEach(() => {
    calls = [];
    saved = true;
    noteService.reload.mockReset().mockImplementation(async () => calls.push('reload'));
    // Without the constructor, which needs the whole page.
    app = Object.assign(Object.create(App.prototype), {
      _ensureConnected: async () => {},
      noteEditor: {
        flush: async () => {
          calls.push('flush');
          return saved;
        },
        refresh: async () => calls.push('refresh'),
      },
    });
  });

  it('saves before and shows the merged text after', async () => {
    await app._switchEncryption(run);
    expect(calls).toEqual(['flush', 'run', 'reload', 'refresh']);
  });

  it('does not start if the open note cannot be saved', async () => {
    saved = false;
    await expect(app._switchEncryption(run)).rejects.toThrow('could not be saved');
    expect(calls).toEqual(['flush']);
  });
});
