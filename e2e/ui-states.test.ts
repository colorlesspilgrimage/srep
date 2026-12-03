import { expect, test, type Browser, type BrowserContext, type Page } from '@playwright/test';
import { resetAuthViaCli } from './support/cli';
import { signInViaApi } from './support/api-signin';
import { studyClockHeader } from './support/study-clock';
import {
  addNote,
  createDeck,
  drainUndo,
  openStudy,
  removeRootDecks,
} from './support/study-screen';

const CLIENT_IP = '198.51.100.71';

let context: BrowserContext;
let page: Page;

async function signIn(browser: Browser): Promise<void> {
  const setupToken = resetAuthViaCli();
  context = await browser.newContext({
    extraHTTPHeaders: { 'x-forwarded-for': CLIENT_IP, ...studyClockHeader() },
    viewport: { width: 1440, height: 900 },
    // Route stubs below must see every request; a service worker would answer first.
    serviceWorkers: 'block',
  });
  page = await context.newPage();
  await signInViaApi(page, setupToken, 'States');
  await removeRootDecks(page);
  await drainUndo(page);
}

const fail = (route: { fulfill: (o: object) => Promise<void> }) =>
  route.fulfill({
    status: 500,
    contentType: 'application/json',
    body: JSON.stringify({ error: 'error' }),
  });

test.describe.serial('empty, loading and error states', () => {
  test.beforeAll(async ({ browser }) => {
    await signIn(browser);
  });

  test.afterAll(async () => {
    await context.close();
  });

  test('the answer side shows the question once when the back repeats it', async () => {
    const deckId = await createDeck(page, 'States Basic');
    await addNote(page, deckId, 'gato', 'cat');
    await openStudy(page, deckId);
    await expect(page.locator('.study-front')).toHaveText('gato');
    await page.getByRole('button', { name: 'Reveal' }).click();
    // The built-in back template is `{{Front}}<hr>{{Back}}`: the question comes
    // from the back alone, so there is no separate front block.
    await expect(page.locator('.study-front')).toHaveCount(0);
    await expect(page.locator('.study-back')).toContainText('gato');
    await expect(page.locator('.study-back')).toContainText('cat');
    expect(
      await page.locator('.study-card').evaluate((el) => (el.textContent ?? '').split('gato').length - 1),
    ).toBe(1);
  });

  test('a back that does not repeat the front keeps the front visible', async () => {
    const studyCard = {
      id: '11111111-1111-4111-8111-111111111111',
      noteId: '22222222-2222-4222-8222-222222222222',
      deckId: '33333333-3333-4333-8333-333333333333',
      reps: 0,
      front: 'gato',
      back: 'cat',
      previews: { '1': [0, 1], '2': [0, 6], '3': [0, 10], '4': [0, 11520] },
    };
    await page.route('**/api/study/next**', (route) =>
      route.fulfill({
        contentType: 'application/json',
        body: JSON.stringify({
          status: 'card',
          card: studyCard,
          counts: { new: 1, learning: 0, review: 0 },
          window: {},
        }),
      }),
    );
    try {
      await page.goto('/study');
      await expect(page.locator('.study-front')).toHaveText('gato');
      await page.getByRole('button', { name: 'Reveal' }).click();
      await expect(page.locator('.study-front')).toHaveText('gato');
      await expect(page.locator('.study-back')).toHaveText('cat');
    } finally {
      await page.unroute('**/api/study/next**');
    }
  });

  test('study offers Retry when the queue cannot be loaded, and a way back', async ({
    browser,
  }) => {
    // A fresh browser context: this one has already stored an offline pack, which
    // would (correctly) be shown instead of an error.
    const fresh = await browser.newContext({
      storageState: await context.storageState(),
      extraHTTPHeaders: { 'x-forwarded-for': CLIENT_IP, ...studyClockHeader() },
      serviceWorkers: 'block',
    });
    const other = await fresh.newPage();
    try {
      await other.route('**/api/study/next**', fail);
      await other.goto('/study');
      await expect(other.getByRole('alert')).toContainText('Study is unavailable');
      await expect(other.getByText('Could not load study cards.', { exact: true })).toBeVisible();
      await expect(other.getByRole('link', { name: 'Back to decks' })).toBeVisible();
      await other.unroute('**/api/study/next**');
      await other.getByRole('button', { name: 'Retry' }).click();
      await expect(other.getByRole('alert')).toHaveCount(0);
      await expect(other.locator('.study-card')).toBeVisible();
    } finally {
      await fresh.close();
    }
  });

  test('an invalid deck id explains itself without a Retry', async () => {
    await page.goto('/study?deck=not-a-deck');
    await expect(page.getByText('That deck id is not valid.')).toBeVisible();
    await expect(page.getByRole('button', { name: 'Retry' })).toHaveCount(0);
    await expect(page.getByRole('link', { name: 'Back to decks' })).toBeVisible();
  });

  test('finishing a deck shows a plain completion state with a link to Decks', async () => {
    const deckId = await createDeck(page, 'States Solo');
    await addNote(page, deckId, 'solo front', 'solo back');
    await openStudy(page, deckId);
    await expect(page.locator('.study-front')).toHaveText('solo front');
    await page.keyboard.press('Space');
    await expect(page.locator('.study-back')).toBeVisible();
    await page.keyboard.press('4');
    await expect(page.getByText('All caught up')).toBeVisible();
    await expect(page.getByText('No cards left.', { exact: true })).toBeVisible();
    await page.getByRole('link', { name: 'Back to decks' }).click();
    await expect(page).toHaveURL(/\/$/);
  });

  test('browse explains a search with no matches and clears it', async () => {
    await removeRootDecks(page);
    const deckId = await createDeck(page, 'States Browse');
    await addNote(page, deckId, 'alpha', 'one');
    await addNote(page, deckId, 'beta', 'two');
    await page.goto('/browse');
    await expect(page.locator('.browse-row')).toHaveCount(2);
    await page.getByRole('textbox', { name: 'Search' }).fill('tag:does-not-exist');
    await page.getByRole('button', { name: 'Search', exact: true }).click();
    await expect(page.getByText('No cards match')).toBeVisible();
    await expect(page.locator('.state-query')).toHaveText('tag:does-not-exist');
    await page.getByRole('button', { name: 'Clear search' }).click();
    await expect(page.locator('.browse-row')).toHaveCount(2);
    await expect(page.getByRole('textbox', { name: 'Search' })).toHaveValue('');
  });

  test('browse shows an error with Retry when the first page fails', async () => {
    await page.route('**/api/browse**', fail);
    try {
      await page.goto('/browse');
      await expect(page.getByRole('alert')).toContainText('Cards could not be loaded');
      await expect(page.locator('.browse-row')).toHaveCount(0);
    } finally {
      await page.unroute('**/api/browse**');
    }
    await page.getByRole('button', { name: 'Retry' }).click();
    await expect(page.locator('.browse-row')).toHaveCount(2);
  });

  test('stats show a per-panel error with Retry', async () => {
    await page.route('**/api/stats/streak', fail);
    try {
      await page.goto('/stats');
      await expect(page.getByRole('alert')).toContainText('Could not load Streaks');
    } finally {
      await page.unroute('**/api/stats/streak');
    }
    await page.getByRole('button', { name: 'Retry' }).click();
    await expect(page.getByText('Current streak')).toBeVisible();
    await expect(page.getByRole('alert')).toHaveCount(0);
  });

  test('stats replace blank charts with an explanation when there is no history', async () => {
    await page.route('**/api/stats/heatmap**', (route) =>
      route.fulfill({
        contentType: 'application/json',
        body: JSON.stringify({
          cells: [
            { dayNumber: 20000, date: '2024-10-04', count: 0 },
            { dayNumber: 20001, date: '2024-10-05', count: 0 },
          ],
        }),
      }),
    );
    await page.route('**/api/stats/forecast**', (route) =>
      route.fulfill({
        contentType: 'application/json',
        body: JSON.stringify({ days: [{ date: '2024-10-04', due: 0 }] }),
      }),
    );
    try {
      await page.goto('/stats');
      await expect(page.getByText('No reviews yet')).toBeVisible();
      await expect(page.getByText('Nothing scheduled')).toBeVisible();
      await expect(page.getByRole('img', { name: /Review heatmap/ })).toHaveCount(0);
      await expect(page.locator('svg.stats-forecast')).toHaveCount(0);
      // No NaN ever reaches the SVG.
      expect(await page.locator('svg').evaluateAll((els) => els.map((e) => e.outerHTML).join(''))).not.toContain('NaN');
    } finally {
      await page.unroute('**/api/stats/heatmap**');
      await page.unroute('**/api/stats/forecast**');
    }
  });

  test('settings explain a failed study-day load and keep the form from saving', async () => {
    await page.route('**/api/settings/study', fail);
    try {
      await page.goto('/settings');
      await expect(page.getByText('Could not load study day settings.')).toBeVisible();
      await expect(page.getByRole('textbox', { name: 'Timezone' })).toBeDisabled();
    } finally {
      await page.unroute('**/api/settings/study');
    }
    await page.getByRole('button', { name: 'Retry' }).first().click();
    await expect(page.getByRole('textbox', { name: 'Timezone' })).toBeEnabled();
  });

  test('settings report a failed save as an alert', async () => {
    await page.goto('/settings');
    await expect(page.getByRole('textbox', { name: 'Timezone' })).toBeEnabled();
    await page.route('**/api/settings/study', (route) =>
      route.request().method() === 'PUT' ? fail(route) : route.continue(),
    );
    try {
      await page.getByRole('button', { name: 'Save', exact: true }).click();
      await expect(page.getByRole('alert')).toHaveText('Could not save study day settings.');
    } finally {
      await page.unroute('**/api/settings/study');
    }
  });
});
