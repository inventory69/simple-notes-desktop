import { dialogService } from '../services/DialogService.js';
import noteService from '../services/noteService.js';
import { openMenu } from './menu.js';

/** Fragt nach einem Namen und legt den Ordner an. Gibt den Namen zurück, null bei Abbruch. */
export async function createFolder() {
  const taken = noteService.getFolders().map((f) => f.name);
  const folder = await dialogService.promptFolderName({ taken });
  if (!folder) return null;
  await noteService.createFolder(folder.name, null, folder.localOnly);
  return folder.name;
}

/**
 * Ordnerwahl für eine oder mehrere Notizen.
 * @param {string|null} [current] bekommt den Haken, undefined: keiner
 * @param {(name: string|null) => void} done null heißt „kein Ordner"
 */
export function pickFolder(anchor, current, done) {
  const entry = (name, extra) => ({
    ...extra,
    label: name ?? 'No folder',
    on: current === undefined ? undefined : name?.toLowerCase() === current?.toLowerCase(),
    run: () => done(name),
  });
  openMenu(anchor, [
    entry(null),
    ...noteService.getFolders().map((folder) => entry(folder.name, { icon: 'folder' })),
    null,
    {
      icon: 'plus',
      label: 'New folder',
      run: async () => {
        try {
          const name = await createFolder();
          if (name) done(name);
        } catch (error) {
          await dialogService.error({ title: 'Folder not created', message: error.message || String(error) });
        }
      },
    },
  ]);
}
