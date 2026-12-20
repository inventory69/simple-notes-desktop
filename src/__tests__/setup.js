// Mock Tauri API
global.__TAURI__ = {
  core: {
    invoke: vi.fn(),
  },
};

// Mock window.matchMedia
Object.defineProperty(window, 'matchMedia', {
  writable: true,
  value: vi.fn().mockImplementation((query) => ({
    matches: false,
    media: query,
    onchange: null,
    addListener: vi.fn(),
    removeListener: vi.fn(),
    addEventListener: vi.fn(),
    removeEventListener: vi.fn(),
    dispatchEvent: vi.fn(),
  })),
});

// jsdom kennt kein ResizeObserver (NoteEditor passt damit Textfeldhöhen an)
global.ResizeObserver ??= class {
  observe() {}
  disconnect() {}
};
