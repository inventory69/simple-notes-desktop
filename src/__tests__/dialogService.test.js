import { beforeEach, describe, expect, it, vi } from 'vitest';
import { dialogService } from '../services/DialogService.js';

const $ = (id) => document.getElementById(id);
const ok = () => $('dialog-confirm-btn');
const cancel = () => $('dialog-cancel-btn');
const input = () => $('dialog-input');
const error = () => $('dialog-error').textContent;
const pressEscape = () => $('universal-dialog').dispatchEvent(new Event('cancel', { cancelable: true }));

describe('dialogs', () => {
  beforeEach(() => {
    document.body.innerHTML = '';
    dialogService._last = null;
  });

  it('asks and answers', async () => {
    const yes = dialogService.confirm({ title: 'T', message: 'One\n\nTwo', confirmText: 'Go' });
    expect(dialogService.isOpen).toBe(true);
    expect($('dialog-title').textContent).toBe('T');
    expect([...$('dialog-message').children].map((p) => p.textContent)).toEqual(['One', 'Two']);
    ok().click();
    await expect(yes).resolves.toBe(true);
    expect(dialogService.isOpen).toBe(false);

    const no = dialogService.confirm({ title: 'T' });
    cancel().click();
    await expect(no).resolves.toBe(false);
    const left = dialogService.confirm({ title: 'T' });
    pressEscape();
    await expect(left).resolves.toBe(false);
  });

  it('puts the actions on the right and the focus on the safe choice', async () => {
    const actions = () => [...document.querySelectorAll('.dialog-actions button')].map((b) => b.className);
    dialogService.confirm({ title: 'T' });
    expect(actions()).toEqual(['btn-secondary', 'btn-primary']);
    expect(document.activeElement).toBe(ok());
    cancel().click();
    await Promise.resolve();

    const deletion = dialogService.confirmDeletion(2);
    expect($('dialog-title').textContent).toBe('Move 2 notes to trash?');
    expect(actions()).toEqual(['btn-secondary', 'btn-danger']);
    expect(document.activeElement).toBe(cancel());
    cancel().click();
    await deletion;

    const message = dialogService.error({ message: 'M' });
    expect(actions()).toEqual(['btn-primary']);
    ok().click();
    await message;

    const change = dialogService.confirmRemoteTargetChange({ kind: 'folder', atRisk: 1 });
    expect(actions()).toEqual(['btn-secondary', 'btn-danger', 'btn-primary']);
    expect(document.activeElement).toBe(ok());
    expect($('universal-dialog').textContent).toContain('1 note is not synced yet');
    $('dialog-other-btn').click();
    await expect(change).resolves.toBe('replace');
  });

  it('shows a second dialog after the first instead of over it', async () => {
    const first = dialogService.confirm({ title: 'First' });
    const second = dialogService.error({ title: 'Second', message: 'M' });
    expect($('dialog-title').textContent).toBe('First');
    ok().click();
    await expect(first).resolves.toBe(true);
    await vi.waitFor(() => expect($('dialog-title').textContent).toBe('Second'));
    ok().click();
    await second;
    expect(dialogService.isOpen).toBe(false);
  });

  it('never shows a name as HTML', () => {
    dialogService.confirmFolderDelete({ folderName: '<img src=x>', isNotEmpty: true });
    expect($('dialog-title').textContent).toContain('<img src=x>');
    expect(document.querySelector('.dialog img')).toBeNull();
  });

  it('keeps the dialog open on an error and passes the secret untrimmed', async () => {
    const submit = vi.fn().mockRejectedValueOnce('Wrong passphrase').mockResolvedValueOnce(undefined);
    const done = dialogService.confirmAsync({ title: 'T', confirmText: 'Unlock', secret: true, submit });
    expect(input().type).toBe('password');
    expect(document.activeElement).toBe(input());
    ok().click();
    await vi.waitFor(() => expect(error()).toContain('Enter the passphrase'));
    expect(submit).not.toHaveBeenCalled();

    input().value = ' wrong ';
    ok().click();
    await vi.waitFor(() => expect(error()).toBe('Wrong passphrase.'));
    expect(submit).toHaveBeenCalledWith(' wrong ');
    expect(dialogService.isOpen).toBe(true);
    expect(ok().disabled).toBe(false);
    expect(ok().textContent).toBe('Unlock');

    const field = input();
    ok().click();
    await expect(done).resolves.toBe(true);
    expect(field.value).toBe('');
  });

  it('cannot be left while submit is running', async () => {
    let finish;
    const submit = vi.fn(() => new Promise((resolve) => (finish = resolve)));
    const done = dialogService.confirmAsync({ title: 'T', confirmText: 'Go', submit });
    ok().click();
    pressEscape();
    expect(dialogService.isOpen).toBe(true);
    expect(cancel().disabled).toBe(true);
    document.querySelector('.dialog form').dispatchEvent(new Event('submit', { cancelable: true }));
    expect(submit).toHaveBeenCalledTimes(1);
    finish();
    await expect(done).resolves.toBe(true);
  });

  it('checks a folder name before it closes', async () => {
    const taken = ['Work', 'Travel'];
    const created = dialogService.promptFolderName({ taken });
    for (const [name, reason] of [
      [' ', 'Enter a name'],
      ['a/b', 'not allowed'],
      ['work', 'already a folder'],
    ]) {
      input().value = name;
      ok().click();
      await vi.waitFor(() => expect(error()).toContain(reason));
    }
    input().value = ' Home ';
    $('dialog-local-only').checked = true;
    ok().click();
    await expect(created).resolves.toEqual({ name: 'Home', localOnly: true });

    const renamed = dialogService.promptFolderName({ name: 'Work', taken });
    expect(input().value).toBe('Work');
    ok().click();
    await expect(renamed).resolves.toEqual({ name: 'Work', localOnly: false });
    const dropped = dialogService.promptFolderName({ taken });
    cancel().click();
    await expect(dropped).resolves.toBeNull();
  });
});
