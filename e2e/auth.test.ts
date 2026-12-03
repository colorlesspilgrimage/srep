import { randomInt } from 'node:crypto';
import {
  expect,
  test,
  type APIResponse,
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

const sameOrigin = { origin: E2E_ORIGIN };

// The server rate-limits auth requests per client address (20 per 5 minutes) and
// without a forwarded address every visitor shares one bucket, which the
// auth-ui spec has already drawn on. This spec's browsers get an address of their own.
const specAddress = `10.${randomInt(256)}.${randomInt(256)}.${randomInt(1, 255)}`;
const asAddress = { 'x-forwarded-for': specAddress };

test.describe.serial('authentication', () => {
  let context: BrowserContext;
  let page: Page;
  let cdp: CDPSession;
  let platformId: string;
  let setupToken = '';
  let recoveryCodes: string[] = [];
  const consoleErrors: string[] = [];

  test.beforeAll(async ({ browser }) => {
    setupToken = resetAuthViaCli();
    context = await browser.newContext({ extraHTTPHeaders: asAddress });
    page = await context.newPage();
    page.on('console', (message) => {
      if (message.type() === 'error') {
        consoleErrors.push(message.text());
      }
    });
    cdp = await enableWebAuthn(page);
    platformId = await addAuthenticator(cdp, 'platform');
  });

  test.afterAll(async () => {
    await context.close();
  });

  async function csrfToken(): Promise<string> {
    const response = await page.request.get('/api/auth/status');
    const body: { csrfToken: string } = await response.json();
    return body.csrfToken;
  }

  async function openSecurity(): Promise<void> {
    await page.goto('/settings');
    await expect(page.getByRole('heading', { name: 'Security', level: 2 })).toBeVisible();
    await expect(page.getByRole('list', { name: 'Credentials' })).toBeVisible();
  }

  async function logOut(): Promise<void> {
    await openSecurity();
    await page.getByRole('button', { name: 'Log out', exact: true }).click();
    await expect(page).toHaveURL(/\/login$/);
  }

  function credentials() {
    return page.getByRole('list', { name: 'Credentials' });
  }

  async function loginWithRecoveryCode(target: Page, code: string): Promise<void> {
    await target.goto('/login');
    await target.getByText('Use a recovery code').click();
    await target.getByLabel('Recovery code').fill(code);
    await target.getByRole('button', { name: 'Log in with code' }).click();
  }

  test('1. unauthenticated API requests return 401', async ({ request }) => {
    for (const path of ['/api/decks', '/api/auth/credentials', '/api/zzz']) {
      const response = await request.get(path);
      expect(response.status(), path).toBe(401);
      expect(await response.json()).toEqual({ error: 'unauthorized' });
    }
  });

  test('2. setup: wrong token fails, right token enrolls a passkey', async ({ request }) => {
    await page.goto('/');
    await expect(page).toHaveURL(/\/setup$/);

    await page.getByLabel('Setup token').fill('wrong-token');
    await page.getByLabel('Nickname').fill('Laptop');
    await page.getByRole('button', { name: 'Create' }).click();
    await expect(page.getByRole('alert')).toHaveText('The setup token is not correct.');
    const status = await request.get('/api/auth/status');
    expect(await status.json()).toEqual({ setupComplete: false, authenticated: false });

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
  });

  test('3. setup is locked after it completes', async ({ request }) => {
    await page.goto('/setup');
    await expect(page).toHaveURL(/\/$/);
    // The browser holds the new session, so the write needs its CSRF token.
    const response = await page.request.post('/api/auth/setup/options', {
      headers: { ...sameOrigin, 'x-srep-csrf': await csrfToken() },
      data: { setupToken, kind: 'passkey', nickname: 'Again' },
    });
    expect(response.status()).toBe(403);
    expect(await response.json()).toEqual({ error: 'setup_locked' });
    // A visitor without a session is refused for the same reason.
    // (From its own address: the shared test address may have used up its rate limit.)
    const anonymous = await request.post('/api/auth/setup/options', {
      headers: { ...sameOrigin, 'x-forwarded-for': `10.${randomInt(256)}.${randomInt(256)}.${randomInt(1, 255)}` },
      data: { setupToken, kind: 'passkey', nickname: 'Again' },
    });
    expect(anonymous.status()).toBe(403);
    expect(await anonymous.json()).toEqual({ error: 'setup_locked' });
  });

  test('4. log out, then log in with the passkey', async () => {
    await logOut();
    await page.goto('/');
    await expect(page).toHaveURL(/\/login$/);
    await page.getByRole('button', { name: 'Log in with a passkey' }).click();
    await expect(page.getByRole('heading', { name: 'Your library' })).toBeVisible();
    await expect(page).toHaveURL(/\/$/);
    const cookies = await context.cookies();
    const session = cookies.find((c) => c.name === 'srep_session');
    expect(session).toMatchObject({ httpOnly: true, sameSite: 'Strict', path: '/' });
  });

  test('5. add a security key, then log in with it', async () => {
    await openSecurity();
    await expect(credentials().getByRole('listitem')).toHaveCount(1);
    const usbId = await addAuthenticator(cdp, 'usb-uv');
    await page.getByLabel('Nickname', { exact: true }).fill('YubiKey');
    await page.getByLabel('Credential type').selectOption({ label: 'Security key' });
    await page.getByRole('button', { name: 'Add credential' }).click();
    await expect(credentials()).toContainText('YubiKey');
    await expect(credentials().getByRole('listitem')).toHaveCount(2);
    expect(await getCredentials(cdp, usbId)).toHaveLength(1);

    await logOut();
    await removeAuthenticator(cdp, platformId);
    await page.getByRole('button', { name: 'Log in with a security key' }).click();
    await expect(page.getByRole('heading', { name: 'Your library' })).toBeVisible();
  });

  test('6. rename, revoke, and refuse to revoke the last credential', async () => {
    await openSecurity();
    await page.getByRole('button', { name: 'Rename YubiKey' }).click();
    await page.getByLabel('Credential name').fill('Backup key');
    await page.getByRole('button', { name: 'Save name' }).click();
    await expect(credentials()).toContainText('Backup key');

    await page.getByRole('button', { name: 'Revoke Backup key' }).click();
    await page.getByRole('button', { name: 'Confirm revoke' }).click();
    await expect(credentials().getByRole('listitem')).toHaveCount(1);

    await page.getByRole('button', { name: 'Revoke Laptop' }).click();
    await page.getByRole('button', { name: 'Confirm revoke' }).click();
    await expect(page.getByRole('alert')).toHaveText(
      'This is your only credential. Add another before revoking it, or you would be locked out.',
    );
    await expect(credentials()).toContainText('Laptop');

    const list = await page.request.get('/api/auth/credentials');
    const { credentials: rows }: { credentials: { id: string }[] } = await list.json();
    const response = await page.request.delete(`/api/auth/credentials/${rows[0]?.id}`, {
      headers: { ...sameOrigin, 'x-srep-csrf': await csrfToken() },
      data: {},
    });
    expect(response.status()).toBe(409);
    expect(await response.json()).toEqual({ error: 'last_credential' });
  });

  test('7. log out everywhere ends the other session', async ({ browser }) => {
    const other = await browser.newContext({ extraHTTPHeaders: asAddress });
    const otherPage = await other.newPage();
    await loginWithRecoveryCode(otherPage, recoveryCodes[0] ?? '');
    await expect(otherPage).toHaveURL(/\/$/);
    expect((await otherPage.request.get('/api/auth/credentials')).status()).toBe(200);

    await openSecurity();
    await page.getByRole('button', { name: 'Log out everywhere' }).click();
    await expect(page).toHaveURL(/\/login$/);
    expect((await otherPage.request.get('/api/auth/credentials')).status()).toBe(401);
    await other.close();
  });

  test('8. a recovery code works once', async () => {
    const code = recoveryCodes[1] ?? '';
    await loginWithRecoveryCode(page, code);
    await expect(page).toHaveURL(/\/$/);
    await logOut();
    await page.getByText('Use a recovery code').click();
    await page.getByLabel('Recovery code').fill(code);
    await page.getByRole('button', { name: 'Log in with code' }).click();
    await expect(page.getByRole('alert')).toHaveText(
      'The recovery code is not valid or was used before.',
    );
  });

  test('9. a signed-in POST needs the right origin and the CSRF header', async () => {
    // v2 enforces Origin and CSRF on writes that carry a session; the pre-login
    // routes are protected by the WebAuthn origin binding instead.
    await loginWithRecoveryCode(page, recoveryCodes[2] ?? '');
    await expect(page).toHaveURL(/\/$/);
    const csrf = await csrfToken();
    const foreign = await page.request.post('/api/auth/logout', {
      headers: { origin: 'http://evil.example', 'x-srep-csrf': csrf },
      data: {},
    });
    expect(foreign.status()).toBe(403);
    expect(await foreign.json()).toEqual({ error: 'origin' });
    const denied = await page.request.post('/api/auth/logout', { headers: sameOrigin, data: {} });
    expect(denied.status()).toBe(403);
    expect(await denied.json()).toEqual({ error: 'csrf' });
    const allowed = await page.request.post('/api/auth/logout', {
      headers: { ...sameOrigin, 'x-srep-csrf': await csrfToken() },
      data: {},
    });
    expect(allowed.status()).toBe(200);
  });

  test('10. security headers are present and the CSP blocks nothing', async ({ request }) => {
    const response = await request.get('/login');
    const headers = response.headers();
    const csp = headers['content-security-policy'] ?? '';
    const directive = (name: string) =>
      csp
        .split(';')
        .map((part) => part.trim())
        .find((part) => part.startsWith(`${name} `)) ?? '';
    expect(directive('script-src')).toContain("'self'");
    expect(directive('script-src')).not.toContain('unsafe-inline');
    expect(directive('style-src')).not.toContain('unsafe-inline');
    // The WASM bundle needs 'wasm-unsafe-eval' to start; plain eval stays blocked.
    expect(csp).not.toMatch(/(?<!wasm-)unsafe-eval/);
    expect(directive('frame-ancestors')).toBe("frame-ancestors 'none'");
    expect(headers['x-frame-options']).toBe('DENY');
    expect(headers['x-content-type-options']).toBe('nosniff');
    expect(headers['referrer-policy']).toBe('no-referrer');
    expect(headers['strict-transport-security']).toBeUndefined();
    expect(consoleErrors.filter((text) => /content security policy/i.test(text))).toEqual([]);
  });

  test('11. the rate limit returns 429 with Retry-After', async ({ request }) => {
    const address = `10.${randomInt(256)}.${randomInt(256)}.${randomInt(1, 255)}`;
    const responses: APIResponse[] = [];
    for (let i = 0; i < 21; i += 1) {
      responses.push(
        await request.post('/api/auth/login/options', {
          headers: { ...sameOrigin, 'x-forwarded-for': address },
          data: {},
        }),
      );
    }
    const blocked = responses.filter((r) => r.status() === 429);
    expect(blocked.length).toBeGreaterThan(0);
    expect(Number(blocked[0]?.headers()['retry-after'])).toBeGreaterThan(0);
    expect(responses.slice(0, 20).every((r) => r.status() !== 429)).toBe(true);
  });
});
