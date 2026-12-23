import { assetUrl } from '../services/tauri.js';

const MIN_SCALE = 1;
const MAX_SCALE = 5;
const DOUBLE_TAP_SCALE = 2.5;

/**
 * Fullscreen image viewer: click backdrop, the button or Esc closes, double-click toggles 1x/2.5x,
 * wheel zooms 1x-5x, drag pans (clamped) while scale > 1. Port of Android `ImageViewerDialog.kt`.
 * <dialog> brings Esc, the focus and the top layer.
 */
class ImageViewerDialog {
  constructor() {
    this.overlay = null;
    this.scale = MIN_SCALE;
    this.offsetX = 0;
    this.offsetY = 0;
    this._dragging = false;
  }

  _ensureOverlay() {
    if (this.overlay) return;
    this.overlay = document.getElementById('image-viewer');
    this.img = this.overlay.querySelector('#image-viewer-img');

    this.overlay.addEventListener('click', (e) => {
      if (e.target === this.overlay) this.overlay.close();
    });
    this.overlay.querySelector('#image-viewer-close').addEventListener('click', () => this.overlay.close());
    this.overlay.addEventListener('close', () => {
      this.img.src = '';
    });
    // Escape und Kürzel gehören dem Bild, nicht der Liste dahinter
    this.overlay.addEventListener('keydown', (e) => e.stopPropagation());
    this.overlay.addEventListener('dblclick', (e) => {
      if (e.target !== this.img) return;
      if (this.scale > MIN_SCALE) {
        this._setTransform(MIN_SCALE, 0, 0);
      } else {
        this._setTransform(DOUBLE_TAP_SCALE, 0, 0);
      }
    });
    this.overlay.addEventListener('wheel', (e) => {
      e.preventDefault();
      const next = Math.min(MAX_SCALE, Math.max(MIN_SCALE, this.scale - e.deltaY * 0.01));
      this._setTransform(next, this.offsetX, this.offsetY);
    });
    this.img.addEventListener('mousedown', (e) => {
      if (this.scale <= MIN_SCALE) return;
      this._dragging = true;
      this._dragStart = { x: e.clientX - this.offsetX, y: e.clientY - this.offsetY };
    });
    window.addEventListener('mousemove', (e) => {
      if (!this._dragging) return;
      this._setTransform(this.scale, e.clientX - this._dragStart.x, e.clientY - this._dragStart.y);
    });
    window.addEventListener('mouseup', () => {
      this._dragging = false;
    });
  }

  _setTransform(scale, offsetX, offsetY) {
    this.scale = scale;
    const rect = this.overlay.getBoundingClientRect();
    const maxX = ((scale - 1) * rect.width) / 2;
    const maxY = ((scale - 1) * rect.height) / 2;
    this.offsetX = Math.min(maxX, Math.max(-maxX, offsetX));
    this.offsetY = Math.min(maxY, Math.max(-maxY, offsetY));
    this.img.style.transform = `translate(${this.offsetX}px, ${this.offsetY}px) scale(${this.scale})`;
  }

  show(assetName, alt = '') {
    this._ensureOverlay();
    this.img.src = assetUrl(assetName);
    this.img.alt = alt;
    this.overlay.showModal();
    this._setTransform(MIN_SCALE, 0, 0);
  }
}

export const imageViewerDialog = new ImageViewerDialog();
