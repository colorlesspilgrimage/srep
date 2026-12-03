import { expect, test, type Page } from '@playwright/test';
import { signInViaApi } from './support/api-signin';
import { E2E_ORIGIN, resetAuthViaCli } from './support/cli';
import { BASIC_ID, createDeck, csrf, removeRootDecks } from './support/study-screen';

const CLIENT_IP = '198.51.100.61';

let page: Page;

async function post(path: string, data: unknown): Promise<void> {
  const response = await page.request.post(path, {
    headers: {
      origin: E2E_ORIGIN,
      'x-srep-csrf': await csrf(page),
      'content-type': 'application/json',
    },
    data,
  });
  expect(response.ok()).toBeTruthy();
}

async function addNote(deckId: string, front: string, tags: string[]): Promise<void> {
  const response = await page.request.post('/api/notes', {
    headers: {
      origin: E2E_ORIGIN,
      'x-srep-csrf': await csrf(page),
      'content-type': 'application/json',
    },
    data: { noteTypeId: BASIC_ID, deckId, fields: [front, `${front}-back`], tags: [] },
  });
  expect(response.status()).toBe(201);
  const body: { note: { id: string } } = await response.json();
  if (tags.length > 0) {
    await post('/api/notes/tags', { noteIds: [body.note.id], add: tags, remove: [] });
  }
}

function dataRows() {
  return page.getByRole('row').filter({ has: page.getByRole('checkbox') });
}

async function search(q: string): Promise<void> {
  const field = page.getByLabel('Search', { exact: true });
  await field.fill(q);
  const pending = page.waitForResponse((response) => {
    const url = new URL(response.url());
    return (
      response.request().method() === 'GET' &&
      url.pathname === '/api/browse' &&
      (url.searchParams.get('q') ?? '') === q
    );
  });
  await field.press('Enter');
  await pending;
}

function fitsWidth() {
  return page.evaluate(
    () => document.documentElement.scrollWidth <= document.documentElement.clientWidth + 1,
  );
}

test.describe.serial('browse, stats and security screens', () => {
  test.beforeAll(async ({ browser }) => {
    const setupToken = resetAuthViaCli();
    const context = await browser.newContext({
      extraHTTPHeaders: { 'x-forwarded-for': CLIENT_IP },
      viewport: { width: 1440, height: 900 },
    });
    page = await context.newPage();
    await signInViaApi(page, setupToken, 'Screens');
    await removeRootDecks(page);
    const spanish = await createDeck(page, 'Spanish');
    const french = await createDeck(page, 'French');
    await addNote(spanish, 'gato', ['animals']);
    await addNote(spanish, 'perro', []);
    await addNote(spanish, 'casa', []);
    await addNote(french, '<b>chat</b>', ['animals']);
  });

  test.afterAll(async () => {
    await page.context().close();
  });

  test('browse searches, filters and rejects bad queries', async () => {
    await page.goto('/browse');
    await expect(page.getByRole('heading', { name: 'Browse', level: 1 })).toBeVisible();
    await expect(dataRows()).toHaveCount(4);
    // Markup in a field is shown as text, never rendered.
    await expect(page.locator('.browse-grid b')).toHaveCount(0);
    await search('tag:animals');
    await expect(dataRows()).toHaveCount(2);
    await search('deck:Spanish gato');
    await expect(dataRows()).toHaveCount(1);
    await search('prop:lapses>');
    await expect(page.getByText('The search is not valid.')).toBeVisible();
    await search('');
    await expect(dataRows()).toHaveCount(4);
  });

  test('browse bulk tag, suspend, move and confirmed delete', async () => {
    await page.goto('/browse');
    await expect(dataRows()).toHaveCount(4);

    await dataRows().filter({ hasText: 'perro' }).getByRole('checkbox').check();
    await page.getByLabel('Tag', { exact: true }).fill('bulk');
    await page.getByRole('button', { name: 'Add tag', exact: true }).click();
    await search('tag:bulk');
    await expect(dataRows()).toHaveCount(1);
    await search('');

    await dataRows().filter({ hasText: 'gato' }).getByRole('checkbox').check();
    await page.getByRole('button', { name: 'Suspend', exact: true }).click();
    await search('is:suspended');
    await expect(dataRows()).toHaveCount(1);
    await search('');

    await dataRows().filter({ hasText: 'gato' }).getByRole('checkbox').check();
    await page.getByLabel('Deck', { exact: true }).selectOption({ label: 'French' });
    await page.getByRole('button', { name: 'Move', exact: true }).click();
    await search('deck:French');
    await expect(dataRows()).toHaveCount(2);
    await search('');

    await page.keyboard.press('Escape');
    await dataRows().filter({ hasText: 'casa' }).getByRole('checkbox').check();
    await page.getByRole('button', { name: 'Delete', exact: true }).click();
    const dialog = page.getByRole('dialog', { name: 'Delete selected notes' });
    await expect(dialog).toBeVisible();
    await page.keyboard.press('Escape');
    await expect(dialog).toBeHidden();
    await expect(dataRows()).toHaveCount(4);
    await page.getByRole('button', { name: 'Delete', exact: true }).click();
    await page.getByRole('button', { name: 'Confirm delete' }).click();
    await expect(dataRows()).toHaveCount(3);
  });

  test('browse grid keys select without deleting', async () => {
    await page.goto('/browse');
    await expect(dataRows()).toHaveCount(3);
    await dataRows().first().getByRole('gridcell').nth(1).click();
    await expect(page.getByRole('grid', { name: 'Cards' })).toBeFocused();
    await page.keyboard.press('Control+a');
    await expect(page.getByRole('checkbox', { checked: true })).toHaveCount(3);
    for (const key of ['Delete', 'Backspace']) {
      await page.keyboard.press(key);
    }
    await expect(dataRows()).toHaveCount(3);
    await page.keyboard.press('Escape');
    await expect(page.getByRole('checkbox', { checked: true })).toHaveCount(0);
  });

  test('browse fits 360px with 44px controls', async () => {
    await page.setViewportSize({ width: 360, height: 800 });
    await page.goto('/browse');
    await expect(dataRows()).toHaveCount(3);
    expect(await fitsWidth()).toBe(true);
    for (const name of ['Search', 'Move', 'Add tag', 'Remove tag', 'Suspend', 'Delete']) {
      const box = await page.getByRole('button', { name, exact: true }).boundingBox();
      expect(box?.height).toBeGreaterThanOrEqual(44);
    }
    await page.setViewportSize({ width: 1440, height: 900 });
  });

  test('stats renders every panel and explains the optimizer gate', async () => {
    await post('/api/study/rebuild', {});
    await page.goto('/stats');
    await expect(page.getByRole('heading', { name: 'Stats', level: 1 })).toBeVisible();
    for (const name of [
      'Today',
      'Streaks',
      'Retention',
      'Review heatmap',
      'Forecast',
      'Card distribution',
      'FSRS optimizer',
    ]) {
      await expect(page.getByRole('heading', { name, level: 2 })).toBeVisible();
    }
    // No review history yet: the heatmap and forecast are replaced by an explanation.
    await expect(page.getByText('No reviews yet')).toBeVisible();
    await expect(page.getByText('Nothing scheduled')).toBeVisible();
    await expect(page.getByRole('img', { name: /Review heatmap/ })).toHaveCount(0);
    await expect(page.getByRole('alert')).toHaveCount(0);
    await page.getByRole('button', { name: 'Preview optimizer' }).click();
    await expect(page.getByText(/Not enough review history yet/)).toBeVisible();
    await page.setViewportSize({ width: 360, height: 800 });
    await page.goto('/stats');
    await expect(page.getByRole('heading', { name: 'Card distribution' })).toBeVisible();
    expect(await fitsWidth()).toBe(true);
    await page.setViewportSize({ width: 1440, height: 900 });
  });

  test('settings security: last credential cannot be revoked, rename works', async () => {
    await page.goto('/settings');
    await expect(page.getByRole('heading', { name: 'Security' })).toBeVisible();
    await expect(page.getByRole('status', { name: 'Recovery codes' })).toContainText(
      /unused recovery codes/,
    );
    await page.getByRole('button', { name: /^Revoke / }).first().click();
    await page.getByRole('button', { name: 'Confirm revoke' }).click();
    await expect(page.getByText(/only credential/)).toBeVisible();
    await page.getByRole('button', { name: /^Rename / }).first().click();
    await page.getByLabel('Credential name').fill('Laptop key');
    await page.getByRole('button', { name: 'Save name' }).click();
    await expect(page.getByText('Laptop key')).toBeVisible();
  });

  test('settings pair app: code, QR, paired token, revoke', async ({ playwright }) => {
    await page.goto('/settings');
    await page.getByLabel('Device name (optional)').fill('Phone');
    await page.getByRole('button', { name: 'Create pairing code' }).click();
    const group = page.getByRole('group', { name: 'Pairing code' });
    await expect(group.getByRole('img', { name: 'Pairing QR code' })).toBeVisible();
    const code = (await group.locator('code').innerText()).trim();
    // The mobile app has no session cookie, so exchange from a clean request context.
    const anonymous = await playwright.request.newContext({
      baseURL: E2E_ORIGIN,
      extraHTTPHeaders: { 'x-forwarded-for': '198.51.100.62' },
    });
    const exchange = await anonymous.post('/api/auth/pairing/exchange', {
      headers: { origin: E2E_ORIGIN, 'content-type': 'application/json' },
      data: { code, name: 'Phone' },
    });
    expect(exchange.status()).toBe(200);
    await anonymous.dispose();
    await page.reload();
    await expect(page.getByRole('list', { name: 'Paired apps' }).getByRole('listitem')).toHaveCount(1);
    await page.getByRole('button', { name: 'Revoke Phone' }).click();
    await page.getByRole('button', { name: 'Confirm revoke' }).click();
    await expect(page.getByText(/revoked /)).toBeVisible();
  });

  test('settings log out returns to the login screen', async () => {
    await page.goto('/settings');
    await page.getByRole('button', { name: 'Log out', exact: true }).click();
    await expect(page).toHaveURL(/\/(login|setup)$/);
  });
});
