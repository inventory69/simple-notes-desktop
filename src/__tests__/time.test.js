import { expect, it } from 'vitest';
import { ago } from '../utils/time.js';

it('names the time since a change, after two weeks the date', () => {
  const now = new Date(2026, 5, 30, 12).getTime();
  const at = (minutes) => ago(now - minutes * 60000, now);
  expect(at(0)).toBe('just now');
  expect(at(5)).toBe('5 min ago');
  expect(at(60)).toBe('1 hour ago');
  expect(at(60 * 24 * 3)).toBe('3 days ago');
  expect(at(60 * 24 * 14)).toBe('16 Jun 2026');
  expect(ago(undefined, now)).toBe('');
});
