import { test, expect, type Browser, type Page } from '@playwright/test';
import { JotteryPage } from './page-objects';
import { ACCOUNT_PASSWORD, RealServer, SERVER_BINARY } from './real-server';

/**
 * Upgrading an account, joining it from another device, replacing its key and uploading to an
 * emptied server, through the interface and against the real server. Each window is a browser of
 * its own, so a device of its own.
 */

const NOTES_PASSWORD = 'notes-password-one';
const NEW_PASSWORD = 'notes-password-two';

test.skip(!SERVER_BINARY, 'E2E_SYNC_SERVER names no server');
test.describe.configure({ mode: 'default', timeout: 120_000 });

/** For looking at the screens: SHOTS is the folder to put them in */
async function shoot(page: Page, name: string): Promise<void> {
  const folder = process.env.SHOTS;
  if (!folder) return;
  const size = page.viewportSize()!;
  const look = async (kind: string) => page.screenshot({ path: `${folder}/${name}-${kind}.png` });
  const dark = (isOn: boolean) => page.evaluate(on => document.documentElement.classList.toggle('dark', on), isOn).then(() => page.waitForTimeout(400));
  await page.waitForTimeout(250);
  await look('light');
  await dark(true);
  await look('dark');
  await page.setViewportSize({ width: 320, height: 640 });
  await page.waitForTimeout(150);
  await look('narrow-dark');
  await dark(false);
  await look('narrow');
  // The largest text that browsers offer, twice the usual
  await page.evaluate(() => { document.documentElement.style.fontSize = '32px'; });
  await page.setViewportSize({ width: 400, height: 800 });
  await page.waitForTimeout(150);
  await look('large-text');
  await page.evaluate(() => { document.documentElement.style.fontSize = ''; });
  await page.setViewportSize(size);
  await page.waitForTimeout(150);
}

class Device {
  private constructor(readonly page: Page, readonly app: JotteryPage) {}
  readonly dialog = () => this.page.getByTestId('account-dialog');
  /** The one at the top of the app, and not the settings' */
  readonly notice = () => this.page.locator('[role="status"] > [data-testid^="account-card"]');

  static async open(browser: Browser): Promise<Device> {
    const context = await browser.newContext({ baseURL: test.info().project.use.baseURL });
    const page = await context.newPage();
    return new Device(page, new JotteryPage(page));
  }

  /**
   * A vault of its own, connected in the settings, as the account's first device unless it `isMade`.
   * To a sealed account with a wrong password first
   */
  static async first(browser: Browser, server: RealServer, email: string, { sealed = false, isMade = false } = {}): Promise<Device> {
    const device = await Device.open(browser);
    const { page, app } = device;
    await app.setup(NOTES_PASSWORD);
    await device.settings('Sync');
    await page.locator('label:has(input.sr-only)').first().click();
    await page.locator('#sync-endpoint').fill(server.endpoint);
    await page.getByTestId('btn-reload-for-server').click();
    await device.unlock(NOTES_PASSWORD);
    await expect(page.locator('#sync-endpoint')).toHaveValue(server.endpoint, { timeout: 30_000 });
    await page.locator('#sync-device-name').fill('First laptop');
    if (sealed) {
      await page.getByRole('button', { name: /Connect to existing account/ }).click();
      await page.locator('#existing-email').fill(email);
      await page.locator('#existing-password').fill(ACCOUNT_PASSWORD);
      await device.connect(NEW_PASSWORD);
      // The account would be under a password that unlocks nothing
      await expect(page.getByText(isMade ? /This notes password can't open your account's key/ : /That is not the password that unlocks your notes on this device/).first()).toBeVisible({ timeout: 30_000 });
      await device.connect(NOTES_PASSWORD);
      await expect(page.getByText('Sync Enabled').first()).toBeVisible({ timeout: 30_000 });
      await device.closeSettings();
      return device;
    }
    await page.evaluate(async ({ endpoint, email: address, password, notesPassword }) => {
      // What the form does for an account that was approved meanwhile, which needs an administrator in between
      const { authService } = await import('/src/lib/services/authService.ts' as string);
      const { syncRepository } = await import('/src/lib/services/syncRepository.ts' as string);
      const { settingsRepository } = await import('/src/lib/services/settingsRepository.ts' as string);
      const { cryptoService } = await import('/src/lib/services/crypto.ts' as string);
      const { keyManager } = await import('/src/lib/services/keyManager.ts' as string);
      const { uploadWrappedKeyToServer } = await import('/src/lib/services/initService.ts' as string);
      const { apiKey, clientId, userId } = await authService.registerDevice(endpoint, address, password, 'First laptop');
      await syncRepository.updateMetadata({
        syncEnabled: true, syncEndpoint: endpoint, clientId, userId, userEmail: address,
        apiKey: JSON.stringify(await cryptoService.encryptText(apiKey, keyManager.getMasterKey().key)),
      });
      await settingsRepository.update({ syncEnabled: true, syncEndpoint: endpoint });
      await uploadWrappedKeyToServer(notesPassword);
    }, { endpoint: server.endpoint, email, password: ACCOUNT_PASSWORD, notesPassword: NOTES_PASSWORD });
    await device.restart(NOTES_PASSWORD);
    return device;
  }

  /** From the first screen, as somebody with an account does it */
  static async another(browser: Browser, server: RealServer, email: string, notesPassword: string, name = 'Second phone'): Promise<Device> {
    const device = await Device.open(browser);
    const { page } = device;
    // Only the landing page has it. It is at the other notebooks' addresses too
    await page.goto('/second', { waitUntil: 'domcontentloaded' });
    await page.getByText('Already using Jottery?').click();
    await page.getByRole('button', { name: /Connect existing account/i }).first().click();
    await page.locator('#connect-endpoint').fill(server.endpoint);
    await page.locator('#connect-device-name').fill(name);
    await page.locator('#connect-email').fill(email);
    await page.locator('#connect-server-password').fill(ACCOUNT_PASSWORD);
    await page.locator('#connect-notes-password').fill(notesPassword);
    await page.getByRole('button', { name: /Connect & Sync/ }).click();
    return device;
  }

  private async connect(notesPassword: string): Promise<void> {
    await this.page.locator('#existing-notes-password').fill(notesPassword);
    await this.page.getByRole('button', { name: /Connect device/ }).click();
  }

  async unlock(password: string): Promise<void> {
    const field = this.page.locator('#password');
    await expect(field).toBeVisible({ timeout: 30_000 });
    await field.fill(password);
    await field.press('Enter');
    await expect(this.app.appLoaded.first()).toBeVisible({ timeout: 30_000 });
  }

  /** Close the app and open it again */
  async restart(password: string): Promise<void> {
    await this.page.reload({ waitUntil: 'domcontentloaded' });
    await this.unlock(password);
  }

  async settings(tab: 'Sync' | 'General' | 'Advanced'): Promise<void> {
    await this.app.openSettings();
    await this.app.dialog.first().locator('button, [role="tab"]').filter({ hasText: new RegExp(`^${tab}$`) }).first().click();
  }

  async closeSettings(): Promise<void> {
    await this.page.getByRole('button', { name: 'Close settings' }).click();
  }

  /**
   * A whole sync that begins now. One that runs already, as the server told of a change, may have
   * read what there is before this, so it is waited for and doesn't count
   * @param ending - Of one that is to be refused, or to stop until the person has answered something
   */
  async sync(ending: object = { success: true }): Promise<void> {
    let answer: { success: boolean; error?: string } | undefined;
    await expect.poll(async () => {
      answer = await this.page.evaluate(async () => {
        const { syncService } = await import('/src/lib/services/syncService.ts' as string);
        return syncService.syncNow();
      });
      return answer!.error;
    }, { timeout: 30_000, intervals: [50] }).not.toBe('Sync already in progress');
    expect(answer).toEqual(ending);
  }

  async answer(password: string, button: RegExp | string): Promise<void> {
    await this.dialog().locator('input[type="password"]').first().fill(password);
    await this.dialog().getByRole('button', { name: button, exact: typeof button === 'string' }).click();
  }

  hasNote = (text: string) => expect(this.app.noteListItems.filter({ hasText: text }).first()).toBeVisible({ timeout: 30_000 });
}

let server: RealServer;
let email: string;
test.beforeEach(async ({ baseURL }) => {
  server = await RealServer.start({ sealed: false, origin: new URL(baseURL!).origin });
  email = await server.account();
});
test.afterEach(async () => { await server.stop(); });

test('an account is upgraded while another device joins it, and then its key is replaced', async ({ browser }) => {
  const laptop = await Device.first(browser, server, email);
  await laptop.app.createNote('Shopping from the laptop');
  await laptop.sync();
  const phone = await Device.another(browser, server, email, NOTES_PASSWORD);
  await phone.hasNote('Shopping from the laptop');
  // With such a server there is nothing new to see
  await expect(laptop.notice()).toHaveCount(0);

  await server.restart({ sealed: true });
  await laptop.restart(NOTES_PASSWORD);
  await expect(laptop.notice()).toContainText('Upgrade your synced notes');
  await shoot(laptop.page, '01-notice-upgrade');
  await laptop.notice().getByRole('button', { name: 'Upgrade' }).click();
  await expect(laptop.dialog()).toContainText('Notes on the server: 1');
  await shoot(laptop.page, '02-upgrade');
  await laptop.answer('not the password', 'Upgrade');
  await expect(laptop.dialog()).toContainText('That isn\'t the password that unlocks this device');
  await shoot(laptop.page, '03-upgrade-wrong');
  await laptop.answer(NOTES_PASSWORD, 'Upgrade');
  await expect(laptop.dialog()).toContainText('Your synced notes are upgraded', { timeout: 30_000 });
  await shoot(laptop.page, '04-upgrade-done');
  await laptop.dialog().getByRole('button', { name: 'Close' }).click();

  // The phone finds out as it syncs, and is asked
  await phone.sync({ success: false, error: expect.stringContaining('update_required') });
  await expect(phone.notice()).toContainText('Enter your notes password to carry on syncing.');
  await shoot(phone.page, '05-notice-password');
  await phone.notice().getByRole('button', { name: 'Enter password' }).click();
  await shoot(phone.page, '06-password');
  await phone.answer('not the password', 'Carry on');
  await expect(phone.dialog()).toContainText('That password doesn\'t open your account\'s encryption key. Nothing has changed.');
  // What the server has takes its time to arrive, and nobody has to wait for it
  let letIn = () => {};
  const isLetIn = new Promise<void>(resolve => { letIn = resolve; });
  await phone.page.route('**/api/v2/sync/pull', async route => { await isLetIn; await route.continue(); });
  await phone.answer(NOTES_PASSWORD, 'Carry on');
  await expect(phone.dialog()).toContainText('Getting your synced notes');
  await expect(phone.dialog().getByRole('button', { name: 'Hide' })).toBeVisible({ timeout: 30_000 });
  await shoot(phone.page, '06b-joining');
  await phone.dialog().getByRole('button', { name: 'Hide' }).click();
  await expect(phone.dialog()).toHaveCount(0);
  await expect(phone.notice()).toContainText('Getting your synced notes');
  await shoot(phone.page, '06c-joining-hidden');
  await phone.app.createNote('Written on the phone');
  letIn();
  await expect(phone.notice()).toContainText('Your notes are syncing again.', { timeout: 30_000 });
  await shoot(phone.page, '06d-joined');
  await phone.notice().getByRole('button', { name: 'Close' }).click();
  await phone.sync();
  await laptop.sync();
  await laptop.hasNote('Written on the phone');

  await laptop.restart(NOTES_PASSWORD);
  await laptop.settings('General');
  await shoot(laptop.page, '07-settings-general');
  await laptop.page.getByTestId('replace-key-panel').getByRole('button').click();
  await shoot(laptop.page, '08-replace');
  await fits(laptop);
  await laptop.answer(NOTES_PASSWORD, 'Continue');
  await laptop.dialog().getByText('Choose a new password').click();
  await shoot(laptop.page, '09-replace-choice');
  await fits(laptop);
  await laptop.dialog().locator('input[type="password"]').nth(1).fill(NEW_PASSWORD);
  await laptop.answer(NEW_PASSWORD, 'Replace key');
  await expect(laptop.dialog()).toContainText('Your encryption key is replaced', { timeout: 30_000 });
  await shoot(laptop.page, '10-replace-done');
  await laptop.dialog().getByRole('button', { name: 'Close' }).click();

  await phone.sync({ success: false, error: undefined });
  await expect(phone.notice()).toContainText('Your encryption key was replaced');
  await shoot(phone.page, '11-notice-replaced');
  await phone.notice().getByRole('button', { name: 'Enter password' }).click();
  await phone.answer(NEW_PASSWORD, 'Carry on');
  await expect(phone.dialog()).toHaveCount(0, { timeout: 30_000 });
  await laptop.closeSettings();
  await laptop.app.createNote('Under the new key');
  await laptop.sync();
  await phone.sync();
  await phone.hasNote('Under the new key');

  // The phone still opens with its own password, and says that the account has another
  await phone.settings('Sync');
  await expect(phone.page.getByTestId('account-card-passwordCase')).toBeVisible();
  await shoot(phone.page, '12-settings-other-password');
});

test('the app is closed in the middle of an upgrade, and goes on by itself', async ({ browser }) => {
  const laptop = await Device.first(browser, server, email);
  await laptop.app.createNote('Half way');
  await laptop.sync();
  await server.restart({ sealed: true });
  await laptop.restart(NOTES_PASSWORD);
  // The server takes no switch for as long as this lasts
  let isHeld = true;
  const isAsked = new Promise<void>(resolve => {
    laptop.page.route('**/api/v2/vault/next/commit', route => {
      if (!isHeld) return route.continue();
      resolve(); // and it is never answered
    });
  });
  await laptop.notice().getByRole('button', { name: 'Upgrade' }).click();
  await laptop.answer(NOTES_PASSWORD, 'Upgrade');
  await isAsked;
  await expect(laptop.dialog()).toContainText('You can stop at any time');
  await shoot(laptop.page, '20-running');
  await laptop.dialog().getByRole('button', { name: 'Hide' }).click();
  await expect(laptop.notice()).toContainText('Your changes wait on this device until this is done.');
  await shoot(laptop.page, '21-notice-running');
  laptop.page.on('dialog', dialog => dialog.accept());
  isHeld = false;
  await laptop.restart(NOTES_PASSWORD);
  await expect(laptop.notice()).toContainText('Your synced notes are upgraded', { timeout: 30_000 });
  await laptop.hasNote('Half way');
});

test('the app is locked in the middle of an upgrade: nothing of it stays open, and it goes on after', async ({ browser }) => {
  const laptop = await Device.first(browser, server, email);
  await laptop.app.createNote('Half way');
  await laptop.sync();
  await server.restart({ sealed: true });
  await laptop.restart(NOTES_PASSWORD);
  let isHeld = true;
  const isAsked = new Promise<void>(resolve => {
    laptop.page.route('**/api/v2/vault/next/commit', route => {
      if (!isHeld) return route.continue();
      resolve();
    });
  });
  await laptop.notice().getByRole('button', { name: 'Upgrade' }).click();
  await laptop.answer(NOTES_PASSWORD, 'Upgrade');
  await isAsked;
  await laptop.page.evaluate(async () => {
    const { keyManager } = await import('/src/lib/services/keyManager.ts' as string);
    keyManager.clearMasterKey(); // as the time limit does
  });
  await expect(laptop.page.locator('#password')).toBeVisible();
  // The move has the password for as long as it runs
  expect(await laptop.page.evaluate(async () => {
    const read = (store: { subscribe: (run: (value: unknown) => void) => () => void }) => { let now: unknown; store.subscribe(value => { now = value; })(); return now; };
    const { moveView } = await import('/src/lib/services/accountMove.ts' as string);
    const { accountNeed } = await import('/src/lib/services/syncAccount.ts' as string);
    const { accountDialog } = await import('/src/lib/services/accountScreens.ts' as string);
    return [read(moveView), read(accountNeed), read(accountDialog)];
  })).toEqual([null, { kind: 'none' }, null]);
  isHeld = false;
  await laptop.unlock(NOTES_PASSWORD);
  await expect(laptop.notice()).toContainText('Your synced notes are upgraded', { timeout: 30_000 });
  await laptop.hasNote('Half way');
});

test('"Later" can\'t be pressed once the upgrade has begun, which would go on behind the closed dialogue', async ({ browser }) => {
  const laptop = await Device.first(browser, server, email);
  await laptop.app.createNote('Not yet');
  await laptop.sync();
  await server.restart({ sealed: true });
  await laptop.restart(NOTES_PASSWORD);
  // The second tap of a double one lands beside the dialogue that the first has opened
  await laptop.notice().getByRole('button', { name: 'Upgrade' }).dblclick();
  await expect(laptop.dialog()).toBeVisible();
  await laptop.dialog().locator('input[type="password"]').fill(NOTES_PASSWORD);
  await laptop.page.evaluate(() => {
    const buttons = [...document.querySelectorAll<HTMLButtonElement>('[data-testid="account-dialog"] button')];
    const named = (name: string) => buttons.find(({ textContent }) => textContent?.trim() === name)!;
    named('Upgrade').click();
    return new Promise<void>(resolve => { queueMicrotask(() => { named('Later').click(); resolve(); }); });
  });
  await expect(laptop.dialog()).toContainText('Your synced notes are upgraded', { timeout: 30_000 });
});

test('the server\'s notes are deleted: nothing goes up before the answer', async ({ browser }) => {
  await server.restart({ sealed: true });
  const laptop = await Device.first(browser, server, email, { sealed: true });
  await laptop.app.createNote('Only here now');
  await laptop.sync();
  // In the settings, as one does after the server was put back to an old backup: the account is to end above what this device has seen
  await laptop.settings('Sync');
  await laptop.page.getByRole('button', { name: 'Manage Your Account' }).click();
  await laptop.page.locator('#account-email').fill(email);
  await laptop.page.locator('#account-password').fill(ACCOUNT_PASSWORD);
  await laptop.page.getByRole('button', { name: 'Log In to View Account' }).click();
  await laptop.page.getByRole('button', { name: 'Delete All Notes from Server' }).click();
  await laptop.page.locator('#confirm-input').fill('DELETE');
  const [deletion] = await Promise.all([
    laptop.page.waitForRequest(request => request.method() === 'DELETE' && request.url().endsWith('/user/notes')),
    laptop.page.getByRole('button', { name: 'Delete from Server' }).click(),
  ]);
  expect(deletion.postDataJSON()).toEqual({ atLeastGeneration: 1 });
  await expect(laptop.notice()).toContainText('Sync is paused', { timeout: 30_000 });
  await laptop.closeSettings();
  await expect(laptop.notice()).toContainText('The notes on the server were deleted. Upload this device\'s notes?');
  await shoot(laptop.page, '30-notice-emptied');
  await laptop.notice().getByRole('button', { name: 'Keep sync paused' }).click();
  await expect(laptop.notice()).toHaveCount(0);
  await laptop.restart(NOTES_PASSWORD);
  await laptop.settings('Sync');
  const card = laptop.page.getByTestId('account-card-need');
  await expect(card).toContainText('Sync is paused');
  await shoot(laptop.page, '31-settings-paused');
  await card.getByRole('button', { name: 'Upload' }).click();
  await shoot(laptop.page, '32-upload');
  await laptop.answer(NOTES_PASSWORD, 'Upload');
  await expect(laptop.dialog()).toHaveCount(0, { timeout: 30_000 });
  await expect(card).toHaveCount(0);

  const phone = await Device.another(browser, server, email, NOTES_PASSWORD);
  await phone.hasNote('Only here now');
});

/** At the narrowest, and with the largest text that browsers offer */
async function fits(device: Device): Promise<void> {
  const { page } = device;
  const size = page.viewportSize()!;
  await page.setViewportSize({ width: 320, height: 640 });
  await page.evaluate(() => { document.documentElement.style.fontSize = '32px'; });
  const frame = device.dialog();
  await expect.poll(() => frame.evaluate(({ scrollWidth, clientWidth }) => scrollWidth - clientWidth)).toBe(0);
  await page.evaluate(() => { document.documentElement.style.fontSize = ''; });
  await page.setViewportSize(size);
}

test('a note that was deleted on one device and written on in another can be settled in the smallest window', async ({ browser }) => {
  await server.restart({ sealed: true });
  const laptop = await Device.first(browser, server, email, { sealed: true });
  await laptop.app.createNote('For both of them');
  await laptop.sync();
  const phone = await Device.another(browser, server, email, NOTES_PASSWORD);
  await phone.hasNote('For both of them');
  // Both write on it, and then the phone deletes it
  const act = (isDeletion: boolean) => phone.page.evaluate(async isDeleted => {
    const { noteService } = await import('/src/lib/services/noteService.ts' as string);
    const [{ id }] = await noteService.getAllNotes();
    if (!isDeleted) return void await noteService.updateNote(id, { content: 'Written on the phone' });
    await noteService.deleteNote(id);
    await noteService.permanentlyDeleteNote(id);
  }, isDeletion);
  await act(false);
  await phone.sync();
  await laptop.app.noteListItems.first().click();
  await laptop.app.editorContent.click();
  await laptop.page.keyboard.type('Written on the laptop. ');
  await laptop.sync();
  await act(true);
  await phone.sync();
  await laptop.sync();
  const { page } = laptop;
  await page.setViewportSize({ width: 320, height: 640 });
  await page.getByRole('button', { name: /conflict/i }).first().click();
  const window = page.getByRole('dialog');
  const deletion = page.getByTestId('conflict-server-deleted');
  await page.mouse.move(160, 320);
  for (const part of [window.getByText('Written on the laptop.').last(), deletion, window.getByRole('button', { name: 'Delete it here too' }), window.getByRole('button', { name: 'Keep Mine' })]) {
    // With the wheel, as a person does it: a script can also scroll to what is cut off for everybody else
    await expect(async () => {
      await page.mouse.wheel(0, 60);
      await expect(part).toBeInViewport({ ratio: 0.9, timeout: 200 });
    }).toPass({ timeout: 8000 });
  }
  await deletion.scrollIntoViewIfNeeded();
  await shoot(page, '40-conflict');
  await page.setViewportSize({ width: 320, height: 640 });
  await window.getByRole('button', { name: 'Keep Mine' }).click();
  await expect(window).toHaveCount(0);
});

test('a new device gets into a sealed account only with its notes password', async ({ browser }) => {
  await server.restart({ sealed: true });
  const laptop = await Device.first(browser, server, email, { sealed: true });
  await laptop.app.createNote('Sealed from the start');
  await laptop.sync();
  const phone = await Device.another(browser, server, email, 'not the password');
  await expect(phone.page.getByText(/already connected will fix it/i)).toBeVisible({ timeout: 30_000 });
  await phone.page.locator('#connect-notes-password').fill(NOTES_PASSWORD);
  await phone.page.getByRole('button', { name: /Connect & Sync/ }).click();
  await phone.hasNote('Sealed from the start');
  await expect(phone.notice()).toHaveCount(0);

  // One that has notes already connects in its settings
  const tablet = await Device.first(browser, server, email, { sealed: true, isMade: true });
  await tablet.hasNote('Sealed from the start');
});

test('a conflict that ends as both devices come to have the same note still brings over the file that only one of them holds', async ({ browser }) => {
  await server.restart({ sealed: true });
  const laptop = await Device.first(browser, server, email, { sealed: true });
  await laptop.app.createNote('The plan');
  await laptop.sync();
  const phone = await Device.another(browser, server, email, NOTES_PASSWORD);
  await phone.hasNote('The plan');
  const write = (device: Device, content: string) => device.page.evaluate(async text => {
    const { noteService } = await import('/src/lib/services/noteService.ts' as string);
    const [{ id }] = await noteService.getAllNotes();
    await noteService.updateNote(id, { content: text });
  }, content);
  await write(phone, 'The phone\'s plan');
  await phone.sync();
  await write(laptop, 'The one plan');
  await laptop.sync();
  await expect(laptop.page.getByRole('button', { name: /conflict/i }).first()).toBeVisible();
  // While it waits, nothing of it goes up, so the file stays on the laptop
  const file = await laptop.page.evaluate(async () => {
    const { noteService } = await import('/src/lib/services/noteService.ts' as string);
    const { attachmentService } = await import('/src/lib/services/attachmentService.ts' as string);
    const [{ id }] = await noteService.getAllNotes();
    const attachment = await attachmentService.addAttachment(new File(['the drawing'], 'plan.txt', { type: 'text/plain' }));
    await noteService.updateNote(id, { attachments: [attachment] });
    return { id: attachment.id, mimeType: attachment.mimeType, size: attachment.size };
  });
  await laptop.sync();
  // The phone comes to the very same, and names a file that it has never had
  await phone.page.evaluate(async ({ id: fileId, mimeType, size }) => {
    const { noteService } = await import('/src/lib/services/noteService.ts' as string);
    const { cryptoService } = await import('/src/lib/services/crypto.ts' as string);
    const { keyManager } = await import('/src/lib/services/keyManager.ts' as string);
    const [{ id }] = await noteService.getAllNotes();
    const filename = JSON.stringify(await cryptoService.encryptText('plan.txt', keyManager.getMasterKey().key));
    await noteService.updateNote(id, { content: 'The one plan', attachments: [{ id: fileId, mimeType, size, filename, data: fileId }] });
  }, file);
  await phone.sync();
  const read = (device: Device) => device.page.evaluate(async () => {
    const { noteService } = await import('/src/lib/services/noteService.ts' as string);
    const { attachmentService } = await import('/src/lib/services/attachmentService.ts' as string);
    const { attachments: [attachment] } = (await noteService.getAllNotes())[0];
    return attachmentService.getAttachmentData(attachment).then((blob: Blob) => blob.text(), () => 'missing');
  });
  expect(await read(phone)).toBe('missing');

  await laptop.sync();
  await expect(laptop.page.getByRole('button', { name: /conflict/i })).toHaveCount(0);
  await phone.sync();
  expect(await read(phone)).toBe('the drawing');
  expect(await read(laptop)).toBe('the drawing');
});
