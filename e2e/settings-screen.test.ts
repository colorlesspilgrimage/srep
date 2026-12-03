import { expect, test, type Browser, type BrowserContext, type Page } from '@playwright/test';
import { E2E_ORIGIN, resetAuthViaCli } from './support/cli';
import { addAuthenticator, enableWebAuthn } from './support/virtual-authenticator';

/**
 * The v2 Settings screen: Appearance (theme, kept in this browser), Study day
 * (timezone and rollover hour, kept on the server), and the Security, Pair app
 * and Data panes (those have their own specs: settings-data-credentials and
 * browse-stats-settings). v1's keybinding, display, preset and trash panes no
 * longer exist, so they are not tested here.
 */

const CLIENT_IP = '198.51.100.47';

let context: BrowserContext;
let page: Page;

async function signIn(browser: Browser): Promise<void> {
  const setupToken = resetAuthViaCli();
  context = await browser.newContext({
    extraHTTPHeaders: { 'x-forwarded-for': CLIENT_IP },
    viewport: { width: 1440, height: 900 },
  });
  page = await context.newPage();
  const cdp = await enableWebAuthn(page);
  await addAuthenticator(cdp, 'platform');
  await page.goto('/setup');
  await page.getByLabel('Setup token').fill(setupToken);
  await page.getByLabel('Nickname').fill('Settings');
  await page.getByRole('button', { name: 'Create' }).click();
  await expect(page.getByText('Save these codes now. They are shown once.')).toBeVisible();
}

async function restoreDefaults(): Promise<void> {
  const status = await page.request.get('/api/auth/status');
  const { csrfToken }: { csrfToken: string } = await status.json();
  const study = await page.request.put('/api/settings/study', {
    headers: { origin: E2E_ORIGIN, 'x-srep-csrf': csrfToken, 'content-type': 'application/json' },
    data: { rolloverHour: 4, timezone: 'UTC' },
  });
  expect(study.status()).toBe(200);
  await context.close();
}

async function openSettings(): Promise<void> {
  await page.goto('/settings');
  await page.waitForFunction(() => document.body.classList.contains('tui-page'));
  await expect(page.getByRole('heading', { name: 'Preferences', level: 1 })).toBeVisible();
}

function themeOption(name: string) {
  return page.getByRole('listbox', { name: 'Theme' }).getByRole('option', { name });
}

test('a guest who opens /settings is sent to setup or login', async ({ browser }) => {
  // v2 serves the static app shell and the browser does the redirect.
  const guest = await browser.newContext({ extraHTTPHeaders: { 'x-forwarded-for': CLIENT_IP } });
  try {
    const guestPage = await guest.newPage();
    await guestPage.goto('/settings');
    await expect(guestPage).toHaveURL(/\/(setup|login)$/);
  } finally {
    await guest.close();
  }
});

test.describe.serial('settings screen', () => {
  test.beforeAll(async ({ browser }) => {
    await signIn(browser);
  });

  test.afterAll(async () => {
    await restoreDefaults();
  });

  test('the Settings link opens every pane at 360px', async () => {
    await page.setViewportSize({ width: 360, height: 800 });
    await page.goto('/');
    await page.waitForFunction(() => document.body.classList.contains('tui-page'));
    await page.getByRole('navigation', { name: 'Main' }).getByRole('link', { name: 'Settings' }).click();
    await expect(page).toHaveURL(/\/settings$/);
    await expect(page.getByRole('heading', { name: 'Preferences', level: 1 })).toBeVisible();
    for (const pane of ['Appearance', 'Study day', 'Security', 'Data']) {
      await expect(page.getByRole('heading', { name: pane, level: 2 })).toBeVisible();
    }
    expect(
      await page.evaluate(
        () => document.documentElement.scrollWidth <= document.documentElement.clientWidth + 1,
      ),
    ).toBe(true);
    await page.setViewportSize({ width: 1440, height: 900 });
  });

  test('choosing xAI Light applies it now and keeps it after reload', async () => {
    await openSettings();
    await expect(themeOption('xAI Dark')).toHaveAttribute('aria-selected', 'true');
    await themeOption('xAI Light').click();
    await expect(page.getByRole('status').filter({ hasText: 'Theme set to xAI Light.' })).toBeVisible();
    await expect(themeOption('xAI Light')).toHaveAttribute('aria-selected', 'true');
    await expect(page.locator('body')).toHaveClass(/tui-theme-xai-light/);
    await page.reload();
    await page.waitForFunction(() => document.body.classList.contains('tui-page'));
    await expect(page.locator('.tui-root')).toHaveClass(/tui-theme-xai-light/);
    await expect(themeOption('xAI Light')).toHaveAttribute('aria-selected', 'true');
    expect(
      await page.locator('.tui-root').evaluate((node) => getComputedStyle(node).backgroundColor),
    ).toBe('rgb(244, 245, 247)');
    await themeOption('xAI Dark').click();
    await expect(page.locator('.tui-root')).toHaveClass(/tui-theme-xai-dark/);
  });

  test('Save study day keeps timezone and rollover after reload', async () => {
    await openSettings();
    await page.getByLabel('Timezone').fill('Europe/Berlin');
    await page.getByLabel('Rollover hour').fill('6');
    await page.getByRole('button', { name: 'Save', exact: true }).click();
    await expect(page.getByRole('status').filter({ hasText: 'Study day settings saved.' })).toBeVisible();
    await page.reload();
    await page.waitForFunction(() => document.body.classList.contains('tui-page'));
    await expect(page.getByLabel('Timezone')).toHaveValue('Europe/Berlin');
    await expect(page.getByLabel('Rollover hour')).toHaveValue('6');
    const read = await page.request.get('/api/settings/study');
    expect(await read.json()).toEqual({
      settings: { rolloverHour: 6, timezone: 'Europe/Berlin' },
    });
  });

  test('a timezone the server rejects shows an alert and keeps the saved value', async () => {
    await openSettings();
    await expect(page.getByLabel('Timezone')).toHaveValue('Europe/Berlin');
    await page.getByLabel('Timezone').fill('Mars/Base');
    await page.getByRole('button', { name: 'Save', exact: true }).click();
    await expect(page.getByRole('alert')).toHaveText('Could not save study day settings.');
    const read = await page.request.get('/api/settings/study');
    expect(await read.json()).toEqual({
      settings: { rolloverHour: 6, timezone: 'Europe/Berlin' },
    });
  });

  test('a rollover hour above 23 is refused before anything is sent', async () => {
    await openSettings();
    await expect(page.getByLabel('Timezone')).toHaveValue('Europe/Berlin');
    const writes: string[] = [];
    page.on('request', (request) => {
      if (request.method() === 'PUT' && request.url().includes('/api/settings/study')) {
        writes.push(request.url());
      }
    });
    await page.getByLabel('Rollover hour').fill('24');
    await page.getByRole('button', { name: 'Save', exact: true }).click();
    await expect(page.getByRole('alert')).toHaveText('Rollover hour must be between 0 and 23.');
    expect(writes).toEqual([]);
  });

  test('the Security pane lists the credential and the recovery codes left', async () => {
    await openSettings();
    const list = page.getByRole('list', { name: 'Credentials' });
    await expect(list.getByRole('listitem')).toHaveCount(1);
    await expect(list).toContainText('Settings');
    await expect(page.getByRole('status', { name: 'Recovery codes' })).toHaveText(
      '10 unused recovery codes.',
    );
  });
});
