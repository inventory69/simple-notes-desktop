import { HighlightStyle, syntaxHighlighting } from '@codemirror/language';
import { tags as t } from '@lezer/highlight';

const MARKER = 'color-mix(in srgb, currentColor var(--soft, 80%), transparent)';

const mdHighlightStyle = HighlightStyle.define([
  { tag: t.heading, fontWeight: '650' },
  { tag: t.strong, fontWeight: 'bold' },
  { tag: t.emphasis, fontStyle: 'italic' },
  { tag: t.strikethrough, textDecoration: 'line-through' },
  {
    tag: t.monospace,
    font: '0.9em ui-monospace, "Cascadia Mono", Menlo, monospace',
    background: 'var(--field)',
    borderRadius: '4px',
  },
  { tag: t.link, textDecoration: 'underline' },
  { tag: t.url, textDecoration: 'underline' },
  // Dim syntax markers (**, __, ~~, `, #, >, |, list bullets, checkboxes) — matches Android markerColor
  { tag: [t.processingInstruction, t.contentSeparator, t.atom], color: MARKER, fontWeight: 'normal' },
]);

export const markdownHighlightExtensions = [syntaxHighlighting(mdHighlightStyle)];
