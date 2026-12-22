import { describe, expect, it } from 'vitest';
import { describeEncryption, encryptionWarning } from '../utils/encryption.js';

const state = (over) => ({ blocked: null, encrypted: false, undecryptable: 0, ...over });

describe('encryption state', () => {
  it('should name every reason and only offer what helps', () => {
    expect(encryptionWarning(state({ blocked: 'e2ee_active' })).action).toBe('unlock');
    expect(encryptionWarning(state({ blocked: 'e2ee_marker_gone' })).action).toBe('leave');
    const newer = encryptionWarning(state({ blocked: 'e2ee_newer_version' }));
    expect(newer.text).toContain('Update the app');
    expect(newer.action).toBeUndefined();
    const unknown = encryptionWarning(state({ blocked: 'unknown' }));
    expect(unknown.title).toBe('Sync is paused');
    expect(unknown.text).toContain('encrypted');
  });

  it('should count notes that do not decrypt', () => {
    expect(encryptionWarning(state({ undecryptable: 1 })).title).toMatch(/^1 note can/);
    expect(encryptionWarning(state({ undecryptable: 2 })).title).toMatch(/^2 notes can/);
    expect(encryptionWarning(state({ undecryptable: 2 })).paused).toBeUndefined();
  });

  it('should stay quiet while sync runs', () => {
    expect(encryptionWarning(state())).toBeNull();
    expect(describeEncryption(state()).text).toMatch(/^Off/);
    expect(describeEncryption(state({ encrypted: true })).text).toMatch(/^On/);
  });
});
