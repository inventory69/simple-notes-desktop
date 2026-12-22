import * as tauri from '../services/tauri.js';

/** Hinweis in der Seitenleiste, wenn beim Start ein Update verfügbar ist (nur Windows). */
export class UpdateToast {
  constructor() {
    this.toast = document.getElementById('update-toast');
    this.titleEl = document.getElementById('update-toast-title');
    this.textEl = document.getElementById('update-toast-text');
    this.installBtn = document.getElementById('update-toast-install');
    this.dismissBtn = document.getElementById('update-toast-dismiss');

    this.installBtn.addEventListener('click', () => this._handleInstall());
    this.dismissBtn.addEventListener('click', () => this.hide());
  }

  show(version) {
    this.titleEl.textContent = `Version ${version} is available`;
    this.textEl.textContent = 'The app closes for a moment while it installs.';
    this.installBtn.disabled = false;
    this.installBtn.textContent = 'Install';
    this.toast.classList.remove('hidden');
  }

  hide() {
    this.toast.classList.add('hidden');
  }

  async _handleInstall() {
    this.installBtn.disabled = true;
    this.installBtn.textContent = 'Installing…';
    try {
      await tauri.installUpdate();
      // App wird beendet — dieser Code wird normalerweise nicht erreicht
    } catch (error) {
      this.titleEl.textContent = 'The update could not be installed';
      this.textEl.textContent = error.message || error;
      this.installBtn.disabled = false;
      this.installBtn.textContent = 'Retry';
    }
  }
}
