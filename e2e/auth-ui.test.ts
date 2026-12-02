import {
  expect,
  test,
  type BrowserContext,
  type CDPSession,
  type Page,
} from '@playwright/test';
import { E2E_ORIGIN, resetAuthViaCli } from './support/cli';
import {
  addAuthenticator,
  enableWebAuthn,
  getCredentials,
  removeAuthenticator,
} from './support/virtual-authenticator';

/**
 * Drives the real Leptos login/setup screens (no API shortcuts) with a
 * virtual authenticator: setup, passkey login, security-key login, and
 * recovery-code login.
 */

async function logOut(page: Page): Promise<void> {
  const status = await page.request.get('/api/auth/status');
  const { csrfToken }: { csrfToken: string } = await status.json();
  const response = await page.request.post('/api/auth/logout', {
    headers: { origin: E2E_ORIGIN, 'x-srep-csrf': csrfToken },
    data: {},
  });
  expect(response.status()).toBe(200);
}

async function expectSignedIn(page: Page): Promise<void> {
  await expect(page).toHaveURL(/\/$/);
  await expect(page.getByRole('heading', { name: 'Your library' })).toBeVisible();
}

test.describe.serial('auth UI: passkey + recovery codes', () => {
  let context: BrowserContext;
  let page: Page;
  let cdp: CDPSession;
  let platformId: string;
  let setupToken = '';
  let recoveryCodes: string[] = [];

  test.beforeAll(async ({ browser }) => {
    setupToken = resetAuthViaCli();
    context = await browser.newContext();
    page = await context.newPage();
    cdp = await enableWebAuthn(page);
    platformId = await addAuthenticator(cdp, 'platform');
  });

  test.afterAll(async () => {
    await context.close();
  });

  test('unauthenticated visitors are sent to /setup before setup is done', async () => {
    await page.goto('/');
    await expect(page).toHaveURL(/\/setup$/);
    await page.goto('/login');
    await expect(page).toHaveURL(/\/setup$/);
    await expect(page.getByLabel('Setup token')).toBeEnabled();
  });

  test('setup: a wrong token is rejected, the right token enrolls a passkey', async ({
    request,
  }) => {
    await page.goto('/setup');
    await page.getByLabel('Setup token').fill('wrong-token');
    await page.getByLabel('Nickname').fill('Laptop');
    await page.getByRole('button', { name: 'Create' }).click();
    await expect(page.getByRole('alert')).toHaveText('The setup token is not correct.');
    expect(await (await request.get('/api/auth/status')).json()).toEqual({
      setupComplete: false,
      authenticated: false,
    });

    await page.getByLabel('Setup token').fill(setupToken);
    await page.getByRole('button', { name: 'Create' }).click();
    await expect(page.getByText('Save these codes now. They are shown once.')).toBeVisible();
    const text = (await page.getByLabel('Recovery codes').textContent()) ?? '';
    recoveryCodes = text.trim().split('\n');
    expect(recoveryCodes).toHaveLength(10);
    for (const code of recoveryCodes) {
      expect(code).toMatch(/^[0-9A-HJKMNP-TV-Z]{5}-[0-9A-HJKMNP-TV-Z]{5}$/);
    }
    expect(await getCredentials(cdp, platformId)).toHaveLength(1);

    await page.getByRole('button', { name: 'I saved the codes, continue' }).click();
    await expectSignedIn(page);
  });

  test('setup is locked once it has completed', async ({ request }) => {
    await page.goto('/setup');
    await expectSignedIn(page);
    const response = await request.post('/api/auth/setup/options', {
      headers: { origin: E2E_ORIGIN },
      data: { setupToken, kind: 'passkey', nickname: 'Again' },
    });
    expect(response.status()).toBe(403);
    expect(await response.json()).toEqual({ error: 'setup_locked' });
  });

  test('log out, then log in with the passkey', async () => {
    await logOut(page);
    await page.goto('/');
    await expect(page).toHaveURL(/\/login$/);
    await page.getByRole('button', { name: 'Log in with a passkey' }).click();
    await expectSignedIn(page);
    const session = (await context.cookies()).find((c) => c.name === 'srep_session');
    expect(session).toMatchObject({ httpOnly: true, sameSite: 'Strict', path: '/' });
  });

  test('an already signed-in user is bounced off /login', async () => {
    await page.goto('/login');
    await expectSignedIn(page);
  });

  test('a recovery code logs in once', async ({ browser }) => {
    const other = await browser.newContext();
    const otherPage = await other.newPage();
    const code = recoveryCodes[0] ?? '';

    await otherPage.goto('/login');
    await otherPage.getByText('Use a recovery code').click();
    await otherPage.getByLabel('Recovery code').fill('AAAAA-AAAAA');
    await otherPage.getByRole('button', { name: 'Log in with code' }).click();
    await expect(otherPage.getByRole('alert')).toHaveText(
      'The recovery code is not valid or was used before.',
    );

    await otherPage.getByLabel('Recovery code').fill(code);
    await otherPage.getByRole('button', { name: 'Log in with code' }).click();
    await expectSignedIn(otherPage);
    await logOut(otherPage);

    await otherPage.goto('/login');
    await otherPage.getByText('Use a recovery code').click();
    await otherPage.getByLabel('Recovery code').fill(code);
    await otherPage.getByRole('button', { name: 'Log in with code' }).click();
    await expect(otherPage.getByRole('alert')).toHaveText(
      'The recovery code is not valid or was used before.',
    );
    await other.close();
  });

  test('without any matching authenticator the passkey button reports an error, not a hang', async () => {
    await logOut(page);
    await removeAuthenticator(cdp, platformId);
    await page.goto('/login');
    // No authenticator: the virtual WebAuthn environment has nothing to answer,
    // so the browser rejects (NotAllowedError) and the UI must recover.
    const cdp2 = await enableWebAuthn(page);
    await addAuthenticator(cdp2, 'usb');
    await page.getByRole('button', { name: 'Log in with a passkey' }).click();
    await expect(page.getByRole('alert')).toBeVisible({ timeout: 20_000 });
    await expect(page.getByRole('button', { name: 'Log in with a passkey' })).toBeEnabled();
  });
});

test.describe.serial('auth UI: security key', () => {
  let context: BrowserContext;
  let page: Page;
  let cdp: CDPSession;
  let setupToken = '';

  test.beforeAll(async ({ browser }) => {
    setupToken = resetAuthViaCli();
    context = await browser.newContext();
    page = await context.newPage();
    cdp = await enableWebAuthn(page);
    await addAuthenticator(cdp, 'usb-uv');
  });

  test.afterAll(async () => {
    await context.close();
  });

  test('setup with a security key, then log in with it', async () => {
    await page.goto('/setup');
    await page.getByLabel('Setup token').fill(setupToken);
    await page.getByLabel('Nickname').fill('YubiKey');
    await page.getByLabel('Credential type').selectOption('security_key');
    await page.getByRole('button', { name: 'Create' }).click();
    await expect(page.getByText('Save these codes now. They are shown once.')).toBeVisible();
    await page.getByRole('button', { name: 'I saved the codes, continue' }).click();
    await expectSignedIn(page);

    const list = await page.request.get('/api/auth/credentials');
    const body: { credentials: { kind: string; nickname: string }[] } = await list.json();
    expect(body.credentials).toMatchObject([{ kind: 'security_key', nickname: 'YubiKey' }]);

    await logOut(page);
    await page.goto('/login');
    await page.getByRole('button', { name: 'Log in with a security key' }).click();
    await expectSignedIn(page);
  });

  test('the generic passkey login also accepts an enrolled security key', async () => {
    await logOut(page);
    await page.goto('/login');
    await page.getByRole('button', { name: 'Log in with a passkey' }).click();
    // Security keys are also valid for the generic login (server lists every
    // credential), so this signs in rather than failing.
    await expectSignedIn(page);
  });
});
