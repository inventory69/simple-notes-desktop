import DOMPurify from 'dompurify';
import { marked } from 'marked';
import changelogMd from '../../CHANGELOG.md?raw';
import shortBlurb from '../../changelog-short.txt?raw';
import * as tauri from '../services/tauri.js';
import { parseChangelog, shouldShowChangelogTeaser } from '../utils/changelogParser.js';

const LAST_SEEN_KEY = 'changelogLastSeenVersion';

/** Alle Versionen als HTML, für die Seite „What's new" in den Einstellungen. */
export function changelogHtml() {
  const versions = parseChangelog(changelogMd).map(
    ({ version, date, body }) =>
      `<h2>${version} <small>${date}</small></h2><div class="preview">${marked.parse(body)}</div>`,
  );
  return DOMPurify.sanitize(versions.join(''));
}

/**
 * Hinweis in der Seitenleiste, einmal nach einem Update. Entspricht UpdateChangelogSheet in Android; der
 * Text kommt hier aus changelog-short.txt, die nur die aktuelle Version beschreibt.
 */
export class ChangelogDialog {
  constructor() {
    this.teaserEl = document.getElementById('changelog-teaser');
    this.teaserTitleEl = document.getElementById('changelog-teaser-title');
    this.teaserTextEl = document.getElementById('changelog-teaser-text');
    this.onViewAllCallback = null;

    document.getElementById('changelog-teaser-view-btn').addEventListener('click', () => {
      this.hideTeaser();
      this.onViewAllCallback?.();
    });
    document.getElementById('changelog-teaser-dismiss').addEventListener('click', () => this.hideTeaser());
  }

  onViewAll(callback) {
    this.onViewAllCallback = callback;
  }

  async maybeShowTeaser() {
    let current;
    try {
      current = await tauri.getAppVersion();
    } catch (_e) {
      return;
    }
    const lastSeen = localStorage.getItem(LAST_SEEN_KEY);
    if (!shouldShowChangelogTeaser(current, lastSeen)) return;

    this.teaserTitleEl.textContent = `New in version ${current}`;
    // Drei Punkte reichen als Hinweis, der Rest steht hinter dem Knopf
    this.teaserTextEl.replaceChildren(
      ...shortBlurb
        .trim()
        .split('\n')
        .slice(0, 3)
        .map((line) => {
          const li = document.createElement('li');
          li.textContent = line.replace(/^-\s*/, '');
          return li;
        }),
    );
    this.teaserEl.classList.remove('hidden');
    // Marked as seen at show-time (not dismiss-time): simplest option, and avoids the
    // teaser re-appearing on every relaunch if the user closes the app without dismissing it.
    localStorage.setItem(LAST_SEEN_KEY, current);
  }

  hideTeaser() {
    this.teaserEl.classList.add('hidden');
  }
}
