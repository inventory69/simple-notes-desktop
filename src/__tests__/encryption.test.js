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
    expect(encryptionWarning(state({ blocked: 'unknown' })).text).toContain('Sync paused');
  });

  it('should count notes that do not decrypt', () => {
    expect(encryptionWarning(state({ undecryptable: 1 })).text).toMatch(/^1 note on/);
    expect(encryptionWarning(state({ undecryptable: 2 })).text).toMatch(/^2 notes on/);
  });

  it('should stay quiet while sync runs', () => {
    expect(encryptionWarning(state())).toBeNull();
    expect(describeEncryption(state()).text).toMatch(/^Off/);
    expect(describeEncryption(state({ encrypted: true })).text).toMatch(/^On/);
  });
});
