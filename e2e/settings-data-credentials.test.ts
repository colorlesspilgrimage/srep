import { mkdtempSync, readFileSync, rmSync, truncateSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import {
  expect,
  test,
  type Browser,
  type BrowserContext,
  type CDPSession,
  type Page,
} from '@playwright/test';
import { E2E_ORIGIN, resetAuthViaCli } from './support/cli';
import { addNote, createDeck, csrf } from './support/study-screen';
import {
  addAuthenticator,
  enableWebAuthn,
  getCredentials,
  removeAuthenticator,
} from './support/virtual-authenticator';

/**
 * Settings → Data (export / import / backup hint) and Settings → Security
 * (add a passkey or security key, regenerate recovery codes), driven through
 * the real screens. Adding a second credential needs a second virtual
 * authenticator: a security key goes to a USB authenticator, and a passkey
 * goes to a fresh platform authenticator (the first one already holds a
 * credential that the server asks the browser to exclude).
 */

const CLIENT_IP = '198.51.100.71';
const CODE = /^[0-9A-HJKMNP-TV-Z]{5}-[0-9A-HJKMNP-TV-Z]{5}$/;

let context: BrowserContext;
let page: Page;
let cdp: CDPSession;
let platformId = '';
let setupCodes: string[] = [];
let deckId = '';
const deckName = `Data e2e ${Date.now()}`;

function fitsWidth() {
  return page.evaluate(
    () => document.documentElement.scrollWidth <= document.documentElement.clientWidth + 1,
  );
}

async function openSettings(): Promise<void> {
  await page.goto('/settings');
  await expect(page.getByRole('heading', { name: 'Preferences' })).toBeVisible();
}

/**
 * A signed-in copy of the session with the service worker blocked: Playwright's
 * `route` cannot see requests that pass through the worker's `fetch`.
 */
async function withoutServiceWorker(
  browser: Browser,
  run: (copy: Page) => Promise<void>,
): Promise<void> {
  const copy = await browser.newContext({
    storageState: await context.storageState(),
    serviceWorkers: 'block',
    extraHTTPHeaders: { 'x-forwarded-for': CLIENT_IP },
    viewport: { width: 1440, height: 900 },
  });
  try {
    const copyPage = await copy.newPage();
    await copyPage.goto('/settings');
    await expect(copyPage.getByRole('heading', { name: 'Preferences' })).toBeVisible();
    await run(copyPage);
  } finally {
    await copy.close();
  }
}

async function credentialsApi(): Promise<{ nickname: string; kind: string }[]> {
  const response = await page.request.get('/api/auth/credentials');
  const body: { credentials: { nickname: string; kind: string }[] } = await response.json();
  return body.credentials;
}

async function addCredential(nickname: string, kind: 'Passkey' | 'Security key'): Promise<void> {
  await page.getByLabel('Nickname').fill(nickname);
  await page.getByLabel('Credential type').selectOption({ label: kind });
  await page.getByRole('button', { name: 'Add credential' }).click();
}

test.describe.serial('settings: data pane and credentials', () => {
  test.beforeAll(async ({ browser }) => {
    const setupToken = resetAuthViaCli();
    context = await browser.newContext({
      extraHTTPHeaders: { 'x-forwarded-for': CLIENT_IP },
      viewport: { width: 1440, height: 900 },
    });
    await context.grantPermissions(['clipboard-read', 'clipboard-write'], {
      origin: E2E_ORIGIN,
    });
    page = await context.newPage();
    cdp = await enableWebAuthn(page);
    platformId = await addAuthenticator(cdp, 'platform');
    await page.goto('/setup');
    await page.getByLabel('Setup token').fill(setupToken);
    await page.getByLabel('Nickname').fill('Laptop');
    await page.getByRole('button', { name: 'Create' }).click();
    await expect(page.getByText('Save these codes now. They are shown once.')).toBeVisible();
    setupCodes = ((await page.getByLabel('Recovery codes').textContent()) ?? '')
      .trim()
      .split('\n');
    expect(setupCodes).toHaveLength(10);
    await page.getByRole('button', { name: 'I saved the codes, continue' }).click();
    await expect(page.getByRole('heading', { name: 'Your library' })).toBeVisible();

    deckId = await createDeck(page, deckName);
    await addNote(page, deckId, 'export-front-1', 'export-back-1');
    await addNote(page, deckId, 'export-front-2', 'export-back-2');
  });

  test.afterAll(async () => {
    await context.close();
  });

  // ------------------------------------------------------------------ data

  test('the Data pane explains export, import and the CLI backup', async () => {
    await openSettings();
    const data = page.locator('.data-pane');
    await expect(data.getByRole('heading', { name: 'Data', level: 2 })).toBeVisible();
    await expect(data.getByRole('heading', { name: 'Export' })).toBeVisible();
    await expect(data.getByRole('heading', { name: 'Import' })).toBeVisible();
    await expect(data.getByRole('heading', { name: 'Backup and restore' })).toBeVisible();
    await expect(data.getByText('srep backup --out backup.zip')).toBeVisible();
    await expect(data.getByText('srep restore --from backup.zip --yes')).toBeVisible();
    await expect(data.getByText('pg_dump')).toBeVisible();
    await expect(data.getByRole('list', { name: 'Export formats' }).getByRole('listitem')).toHaveCount(
      5,
    );
    // Nothing is selected yet, so there is nothing to preview.
    await expect(page.getByRole('button', { name: 'Preview import' })).toBeDisabled();
  });

  test('export downloads the srep archive and a per-deck CSV', async () => {
    await openSettings();
    const archive = page.waitForEvent('download');
    await page.getByRole('button', { name: 'Download srep archive (.zip)' }).click();
    const file = await archive;
    expect(file.suggestedFilename()).toBe('srep-export.zip');
    const path = await file.path();
    expect(readFileSync(path).subarray(0, 2).toString()).toBe('PK');
    await expect(page.getByText(/^Downloaded srep-export\.zip \(/)).toBeVisible();
    await expect(page.getByRole('button', { name: 'Download srep archive (.zip)' })).toBeEnabled();

    await page.getByLabel('Decks to export').selectOption({ label: deckName });
    const request = page.waitForRequest((r) => r.url().includes('/api/export?format=csv'));
    const csv = page.waitForEvent('download');
    await page.getByRole('button', { name: 'Download CSV (.csv)' }).click();
    expect((await request).url()).toContain(`deck_id=${deckId}`);
    const csvFile = await csv;
    expect(csvFile.suggestedFilename()).toBe('export.csv');
    const text = readFileSync(await csvFile.path(), 'utf8');
    expect(text).toContain('export-front-1');
    expect(text).toContain('export-back-2');
  });

  test('export shows progress, disables the other formats, and surfaces errors', async ({
    browser,
  }) => {
    await withoutServiceWorker(browser, async (copy) => {
      await copy.route('**/api/export?format=tsv', async (route) => {
        await new Promise((resolve) => setTimeout(resolve, 800));
        await route.fulfill({
          status: 500,
          contentType: 'application/json',
          body: '{"error":"internal_error"}',
        });
      });
      const tsv = copy.getByRole('button', { name: 'Download Tab-separated (.tsv)' });
      await tsv.click();
      await expect(tsv).toHaveText('Preparing…');
      await expect(copy.getByRole('button', { name: 'Download CSV (.csv)' })).toBeDisabled();
      await expect(copy.getByLabel('Decks to export')).toBeDisabled();
      await expect(copy.getByRole('alert').filter({ hasText: 'The export failed' })).toBeVisible();
      await expect(copy.getByRole('button', { name: 'Download CSV (.csv)' })).toBeEnabled();
      await expect(tsv).toHaveText('Download');
    });
  });

  test('import a CSV: choose a deck, preview, apply, then see it is a no-op the second time', async () => {
    await openSettings();
    const rows = 'Front,Back\nimport-q1,import-a1\nimport-q2,import-a2\nimport-q3,import-a3\n';
    await page
      .getByLabel('Import file')
      .setInputFiles({ name: 'cards.csv', mimeType: 'text/csv', buffer: Buffer.from(rows) });
    await expect(page.locator('.data-picked')).toContainText('cards.csv');

    // A spreadsheet needs a target deck: the page says so instead of guessing.
    await page.getByRole('button', { name: 'Preview import' }).click();
    await expect(page.getByRole('alert')).toContainText('Choose a target deck');

    await page.getByLabel('Target deck').selectOption({ label: deckName });
    await page.getByRole('button', { name: 'Preview import' }).click();
    const preview = page.getByRole('region', { name: 'Import preview' });
    await expect(preview).toContainText('This CSV file would add:');
    await expect(preview.locator('dt', { hasText: 'Notes' }).locator('xpath=..')).toContainText('3');
    // Nothing is written by the preview.
    const before = await page.request.get('/api/browse?q=import-q');
    expect(((await before.json()) as { rows: unknown[] }).rows).toHaveLength(0);

    await page.getByRole('button', { name: 'Import now' }).click();
    const done = page.getByRole('status', { name: 'Import result' });
    await expect(done).toContainText('Imported cards.csv.');
    await expect(done.locator('dt', { hasText: 'Notes added' }).locator('xpath=..')).toContainText(
      '3',
    );
    const after = await page.request.get('/api/browse?q=import-q');
    expect(((await after.json()) as { rows: unknown[] }).rows).toHaveLength(3);

    // The same file again adds nothing and the page says why.
    await page.getByRole('button', { name: 'Import another file' }).click();
    await page
      .getByLabel('Import file')
      .setInputFiles({ name: 'cards.csv', mimeType: 'text/csv', buffer: Buffer.from(rows) });
    await page.getByLabel('Target deck').selectOption({ label: deckName });
    await page.getByRole('button', { name: 'Preview import' }).click();
    await expect(preview).toContainText('Nothing new in this CSV file.');
    await expect(preview).toContainText('Everything in this file is already in your library.');
    await expect(page.getByRole('button', { name: 'Import now' })).toBeDisabled();
    await page.getByRole('button', { name: 'Discard preview' }).click();
    await expect(preview).toHaveCount(0);
  });

  test('importing an srep archive reports what was skipped', async () => {
    await openSettings();
    const exported = await page.request.get('/api/export?format=native');
    expect(exported.status()).toBe(200);
    await page.getByLabel('Import file').setInputFiles({
      name: 'srep-export.zip',
      mimeType: 'application/zip',
      buffer: await exported.body(),
    });
    await page.getByRole('button', { name: 'Preview import' }).click();
    const preview = page.getByRole('region', { name: 'Import preview' });
    await expect(preview).toContainText('srep archive');
    // Every note in the archive is already here.
    await expect(preview).toContainText('already exist');
  });

  test('bad files produce a specific error and leave the form usable', async () => {
    await openSettings();
    const input = page.getByLabel('Import file');
    await input.setInputFiles({
      name: 'mystery.bin',
      mimeType: 'application/octet-stream',
      buffer: Buffer.from([0, 1, 2, 3, 250, 251, 252, 253]),
    });
    await page.getByRole('button', { name: 'Preview import' }).click();
    await expect(page.getByRole('alert')).toContainText('This file type is not recognised');
    await expect(page.getByRole('button', { name: 'Preview import' })).toBeEnabled();

    await input.setInputFiles({ name: 'empty.zip', mimeType: 'application/zip', buffer: Buffer.alloc(0) });
    await page.getByRole('button', { name: 'Preview import' }).click();
    await expect(page.getByRole('alert')).toContainText('The file is empty.');

    await input.setInputFiles({
      name: 'broken.apkg',
      mimeType: 'application/octet-stream',
      buffer: Buffer.from('this is not a zip'),
    });
    await page.getByRole('button', { name: 'Preview import' }).click();
    await expect(page.getByRole('alert')).toContainText('could not be read');
    await expect(page.getByRole('button', { name: 'Import now' })).toHaveCount(0);
  });

  test('a preview in flight locks the form and can be cancelled', async ({ browser }) => {
    await withoutServiceWorker(browser, async (copy) => {
      let release: () => void = () => undefined;
      const held = new Promise<void>((resolve) => {
        release = resolve;
      });
      await copy.route('**/api/import/dry-run*', async (route) => {
        await held;
        await route.abort();
      });
      await copy.getByLabel('Import file').setInputFiles({
        name: 'slow.csv',
        mimeType: 'text/csv',
        buffer: Buffer.from('Front,Back\na,b\n'),
      });
      await copy.getByLabel('Target deck').selectOption({ label: deckName });
      await copy.getByRole('button', { name: 'Preview import' }).click();
      await expect(copy.getByLabel('Import file')).toBeDisabled();
      await expect(copy.getByLabel('Target deck')).toBeDisabled();
      await expect(copy.getByRole('button', { name: 'Preview import' })).toHaveCount(0);
      await copy.getByRole('button', { name: /^Cancel (upload|preview)$/ }).click();
      await expect(copy.getByText('Cancelled. Nothing was added.')).toBeVisible();
      await expect(copy.getByLabel('Import file')).toBeEnabled();
      await expect(copy.getByRole('button', { name: 'Preview import' })).toBeEnabled();
      release();
    });
  });

  test('a large file gets a heads-up, uploads without being read into the page, and is rejected cleanly', async () => {
    await openSettings();
    const dir = mkdtempSync(join(tmpdir(), 'srep-e2e-'));
    const big = join(dir, 'big.apkg');
    writeFileSync(big, '');
    truncateSync(big, 51 * 1024 * 1024);
    await page.getByLabel('Import file').setInputFiles(big);
    await expect(page.locator('.data-picked')).toContainText('51.0 MB');
    await expect(page.getByText('This is a large file.')).toBeVisible();
    await expect(page.getByLabel('Import review history')).toBeChecked();
    await page.getByRole('button', { name: 'Preview import' }).click();
    // 51 MB of zeros is not an Anki package: the server says so and nothing is added.
    await expect(page.getByRole('alert')).toContainText('could not be read', { timeout: 30_000 });
    await expect(page.getByRole('button', { name: 'Preview import' })).toBeEnabled();
    rmSync(dir, { recursive: true, force: true });
  });

  // ----------------------------------------------------------- credentials

  test('Security pane: a security key is added through a second authenticator', async () => {
    await openSettings();
    const list = page.getByRole('list', { name: 'Credentials' });
    await expect(list.getByRole('listitem')).toHaveCount(1);

    // An empty nickname never reaches the browser.
    await page.getByRole('button', { name: 'Add credential' }).click();
    await expect(page.getByRole('alert')).toContainText('nickname of 1 to 64 characters');
    expect(await credentialsApi()).toHaveLength(1);

    const usb = await addAuthenticator(cdp, 'usb-uv');
    await addCredential('Desk key', 'Security key');
    await expect(page.getByRole('status').filter({ hasText: 'Added “Desk key”.' })).toBeVisible();
    await expect(list.getByRole('listitem')).toHaveCount(2);
    await expect(list).toContainText('Desk key');
    await expect(list).toContainText('Security key');
    await expect(page.getByLabel('Nickname')).toHaveValue('');
    expect(await getCredentials(cdp, usb)).toHaveLength(1);
    expect(await credentialsApi()).toMatchObject([
      { nickname: 'Laptop', kind: 'passkey' },
      { nickname: 'Desk key', kind: 'security_key' },
    ]);
    await removeAuthenticator(cdp, usb);
  });

  test('Security pane: registering the same authenticator twice is refused', async () => {
    await openSettings();
    await addCredential('Laptop again', 'Passkey');
    await expect(page.getByRole('alert')).toContainText('already registered');
    await expect(page.getByRole('button', { name: 'Add credential' })).toBeEnabled();
    await expect(page.getByLabel('Nickname')).toHaveValue('Laptop again');
    expect(await credentialsApi()).toHaveLength(2);
  });

  test('Security pane: a passkey from a new authenticator is added and can log in', async () => {
    await openSettings();
    await removeAuthenticator(cdp, platformId);
    const fresh = await addAuthenticator(cdp, 'platform');
    await addCredential('Second laptop', 'Passkey');
    await expect(page.getByRole('status').filter({ hasText: 'Added “Second laptop”.' })).toBeVisible();
    const list = page.getByRole('list', { name: 'Credentials' });
    await expect(list.getByRole('listitem')).toHaveCount(3);
    expect(await getCredentials(cdp, fresh)).toHaveLength(1);

    // The new passkey is a real login method: sign out, then back in with it.
    await page.getByRole('button', { name: 'Log out', exact: true }).click();
    await expect(page).toHaveURL(/\/login$/);
    await page.getByRole('button', { name: 'Log in with a passkey' }).click();
    await expect(page.getByRole('heading', { name: 'Your library' })).toBeVisible();
  });

  // ---------------------------------------------------------- recovery codes

  test('Recovery codes: regenerate, copy, download, confirm, and the old set is dead', async ({
    playwright,
  }) => {
    await openSettings();
    const status = page.getByRole('status', { name: 'Recovery codes' });
    await expect(status).toHaveText('10 unused recovery codes.');

    // Backing out changes nothing.
    await page.getByRole('button', { name: 'Regenerate recovery codes' }).click();
    await expect(page.getByRole('alert')).toContainText('replaces every recovery code');
    await page.getByRole('button', { name: 'Cancel' }).click();
    await expect(page.getByRole('button', { name: 'Regenerate recovery codes' })).toBeVisible();
    await expect(page.getByLabel('New recovery codes')).toHaveCount(0);

    await page.getByRole('button', { name: 'Regenerate recovery codes' }).click();
    await page.getByRole('button', { name: 'Confirm regenerate' }).click();
    await expect(page.getByText(/^Save these codes now\. They are shown once/)).toBeVisible();
    const shown = ((await page.getByLabel('New recovery codes').textContent()) ?? '')
      .trim()
      .split('\n');
    expect(shown).toHaveLength(10);
    for (const code of shown) {
      expect(code).toMatch(CODE);
    }
    expect(new Set(shown).size).toBe(10);
    expect(shown.some((code) => setupCodes.includes(code))).toBe(false);
    // The regenerate button is gone until the person confirms.
    await expect(page.getByRole('button', { name: 'Regenerate recovery codes' })).toHaveCount(0);

    await page.getByRole('button', { name: 'Copy codes' }).click();
    await expect(page.getByText('Codes copied to the clipboard.')).toBeVisible();
    expect(await page.evaluate(() => navigator.clipboard.readText())).toBe(shown.join('\n'));

    const download = page.waitForEvent('download');
    await page.getByRole('button', { name: 'Download codes' }).click();
    const saved = await download;
    expect(saved.suggestedFilename()).toBe('srep-recovery-codes.txt');
    const text = readFileSync(await saved.path(), 'utf8');
    for (const code of shown) {
      expect(text).toContain(code);
    }

    await page.getByRole('button', { name: 'I saved these codes' }).click();
    await expect(page.getByLabel('New recovery codes')).toHaveCount(0);
    await expect(status).toHaveText('10 unused recovery codes.');
    await page.reload();
    await expect(page.getByLabel('New recovery codes')).toHaveCount(0);
    await expect(page.getByRole('status', { name: 'Recovery codes' })).toHaveText(
      '10 unused recovery codes.',
    );

    // The old set no longer logs anyone in; a new code does, once. Each attempt
    // is a fresh client, since a successful login sets a session cookie.
    const attempt = async (code: string) => {
      const anonymous = await playwright.request.newContext({
        baseURL: E2E_ORIGIN,
        extraHTTPHeaders: { 'x-forwarded-for': '198.51.100.72' },
      });
      try {
        const response = await anonymous.post('/api/auth/recovery/login', {
          headers: { origin: E2E_ORIGIN, 'content-type': 'application/json' },
          data: { code },
        });
        return { status: response.status(), body: (await response.json()) as unknown };
      } finally {
        await anonymous.dispose();
      }
    };
    expect(await attempt(setupCodes[0] ?? '')).toEqual({
      status: 401,
      body: { error: 'recovery_failed' },
    });
    expect((await attempt(shown[0] ?? '')).status).toBe(200);
    expect((await attempt(shown[0] ?? '')).status).toBe(401);
  });

  test('the regenerate call needs the CSRF header', async () => {
    const response = await page.request.post('/api/auth/recovery/regenerate', {
      headers: { origin: E2E_ORIGIN, 'content-type': 'application/json' },
      data: {},
    });
    expect(response.status()).toBe(403);
    expect(await response.json()).toEqual({ error: 'csrf' });
    const ok = await page.request.post('/api/auth/recovery/regenerate', {
      headers: {
        origin: E2E_ORIGIN,
        'content-type': 'application/json',
        'x-srep-csrf': await csrf(page),
      },
      data: {},
    });
    expect(ok.status()).toBe(200);
    expect(((await ok.json()) as { recoveryCodes: string[] }).recoveryCodes).toHaveLength(10);
  });

  test('Recovery codes: the status resolves after every reload, service worker included', async () => {
    await openSettings();
    const status = page.getByRole('status', { name: 'Recovery codes' });
    await expect(status).toHaveText('10 unused recovery codes.');
    for (let i = 0; i < 8; i++) {
      await page.reload();
      await expect(page.getByRole('heading', { name: 'Preferences' })).toBeVisible();
      await expect(status).toHaveText('10 unused recovery codes.');
    }
  });

  test('Recovery codes: a check that gets no answer ends in an error with Check again', async ({
    browser,
  }) => {
    const copy = await browser.newContext({
      storageState: await context.storageState(),
      serviceWorkers: 'block',
      extraHTTPHeaders: { 'x-forwarded-for': CLIENT_IP },
      viewport: { width: 1440, height: 900 },
    });
    try {
      const copyPage = await copy.newPage();
      // The app's request timer runs on the page clock, so the test can run
      // out the deadline instead of waiting for it.
      await copyPage.clock.install();
      let hanging = true;
      await copyPage.route('**/api/auth/recovery', async (route) => {
        if (hanging) {
          return; // never answered: the request stays pending
        }
        await route.continue();
      });
      await copyPage.goto('/settings');
      await expect(copyPage.getByRole('heading', { name: 'Preferences' })).toBeVisible();
      const status = copyPage.getByRole('status', { name: 'Recovery codes' });
      await expect(status).toHaveText('Checking recovery codes…');

      // The first attempt times out and is repeated once; the second one ends it.
      await expect(async () => {
        await copyPage.clock.fastForward(11_000);
        await expect(status).toHaveText('Could not check the recovery codes.', { timeout: 500 });
      }).toPass({ timeout: 20_000 });

      hanging = false;
      await copyPage.getByRole('button', { name: 'Check again' }).click();
      await expect(status).toHaveText('10 unused recovery codes.');
      await expect(copyPage.getByRole('button', { name: 'Check again' })).toHaveCount(0);
    } finally {
      await copy.close();
    }
  });

  // ---------------------------------------------------------------- layout

  test('at 390px the Settings screen fits, with the tab bar clear of the last section', async () => {
    await page.setViewportSize({ width: 390, height: 844 });
    await openSettings();
    expect(await fitsWidth()).toBe(true);
    await page.getByRole('button', { name: 'Regenerate recovery codes' }).click();
    await page.getByRole('button', { name: 'Confirm regenerate' }).click();
    await expect(page.getByLabel('New recovery codes')).toBeVisible();
    expect(await fitsWidth()).toBe(true);
    await page.getByRole('button', { name: 'I saved these codes' }).click();
    await page
      .getByLabel('Import file')
      .setInputFiles({ name: 'cards.csv', mimeType: 'text/csv', buffer: Buffer.from('Front\nq\n') });
    expect(await fitsWidth()).toBe(true);
    const last = page.getByText('and copy the media directory yourself.', { exact: false });
    await last.scrollIntoViewIfNeeded();
    await page.evaluate(() => window.scrollTo(0, document.body.scrollHeight));
    const lastBox = await last.boundingBox();
    const bar = await page.locator('.app-nav').boundingBox();
    expect(lastBox).not.toBeNull();
    expect(bar).not.toBeNull();
    expect((lastBox?.y ?? 0) + (lastBox?.height ?? 0)).toBeLessThanOrEqual(bar?.y ?? 0);
    await page.setViewportSize({ width: 1440, height: 900 });
  });
});
