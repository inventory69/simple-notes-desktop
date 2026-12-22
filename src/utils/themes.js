// Die Farben stehen in styles.css unter [data-theme]
export const THEMES = [
  { id: 'system', label: 'System', mode: 'auto' },
  { id: 'light', label: 'Light', mode: 'light' },
  { id: 'dark', label: 'Dark', mode: 'dark' },
  { id: 'breeze-light', label: 'Breeze Light', mode: 'light' },
  { id: 'breeze-dark', label: 'Breeze Dark', mode: 'dark' },
  { id: 'catppuccin-latte', label: 'Catppuccin Latte', mode: 'light' },
  { id: 'catppuccin-frappe', label: 'Catppuccin Frappé', mode: 'dark' },
  { id: 'catppuccin-macchiato', label: 'Catppuccin Macchiato', mode: 'dark' },
  { id: 'catppuccin-mocha', label: 'Catppuccin Mocha', mode: 'dark' },
  { id: 'nord', label: 'Nord', mode: 'dark' },
  { id: 'gruvbox-dark', label: 'Gruvbox Dark', mode: 'dark' },
  { id: 'gruvbox-light', label: 'Gruvbox Light', mode: 'light' },
  { id: 'tokyo-night', label: 'Tokyo Night', mode: 'dark' },
  { id: 'rose-pine', label: 'Rosé Pine', mode: 'dark' },
  { id: 'rose-pine-dawn', label: 'Rosé Pine Dawn', mode: 'light' },
];

export const THEME_IDS = new Set(THEMES.map((t) => t.id));
export const MODE_BY_ID = Object.fromEntries(THEMES.map((t) => [t.id, t.mode]));
