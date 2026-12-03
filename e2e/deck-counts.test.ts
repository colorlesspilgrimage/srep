import { expect, test, type BrowserContext, type Page } from '@playwright/test';
import { signInViaApi } from './support/api-signin';
import { E2E_ORIGIN, resetAuthViaCli } from './support/cli';

/**
 * Per-deck New / Learning / Due counts on the deck list, and the screen's
 * loading, empty, error and overflow states. Data goes in through the API;
 * everything asserted is what the Leptos deck screen renders.
 */

const BASIC_ID = '00000000-0000-4000-8000-000000000011';
const CLIENT_IP = '198.51.100.52';
const LONG_NAME =
  'Pharmacology and therapeutics of the autonomic nervous system and its many receptor subtypes';

let context: BrowserContext;
let page: Page;
let csrf = '';

type Json = Record<string, unknown>;

async function post(path: string, data: Json, status = 201): Promise<Json> {
  const response = await page.request.post(path, {
    headers: { origin: E2E_ORIGIN, 'x-srep-csrf': csrf, 'content-type': 'application/json' },
    data,
  });
  expect(response.status(), `${path}: ${await response.text()}`).toBe(status);
  return (await response.json()) as Json;
}

async function createPreset(name: string, newPerDay: number): Promise<string> {
  const body = await post('/api/presets', {
    name,
    newPerDay,
    reviewsPerDay: 200,
    desiredRetention: 0.9,
    learningSteps: [1, 10],
    relearningSteps: [10],
    maxInterval: 36500,
    fsrsParams: null,
    burySiblings: false,
    newOrder: 'added',
  });
  return (body.preset as { id: string }).id;
}

async function createDeck(name: string, parentId?: string, presetId?: string): Promise<string> {
  const body = await post('/api/decks', {
    name,
    ...(parentId ? { parentId } : {}),
    ...(presetId ? { presetId } : {}),
  });
  return (body.deck as { id: string }).id;
}

async function addNotes(deckId: string, count: number): Promise<void> {
  for (let i = 0; i < count; i += 1) {
    await post('/api/notes', {
      noteTypeId: BASIC_ID,
      deckId,
      fields: [`front ${deckId.slice(0, 4)} ${i}`, 'back'],
      tags: [],
    });
  }
}

async function removeRootDecks(): Promise<void> {
  const listed = (await (await page.request.get('/api/decks')).json()) as {
    decks: { id: string; parentId: string | null }[];
  };
  for (const deck of listed.decks.filter((d) => d.parentId === null)) {
    const response = await page.request.delete(`/api/decks/${deck.id}`, {
      headers: { origin: E2E_ORIGIN, 'x-srep-csrf': csrf, 'content-type': 'application/json' },
      data: { action: 'trash' },
    });
    expect(response.ok()).toBeTruthy();
  }
}

function row(name: string) {
  return page.locator('.deck-tree-item').filter({
    has: page.locator('.deck-name', { hasText: new RegExp(`^${name}$`) }),
  });
}

async function openDecks(): Promise<void> {
  await page.goto('/');
  await expect(page.getByRole('heading', { name: 'Your library' })).toBeVisible();
}

test('the counts endpoint needs a session', async ({ request }) => {
  const response = await request.get('/api/decks/counts', {
    headers: { 'x-forwarded-for': CLIENT_IP },
  });
  expect(response.status()).toBe(401);
});

test.describe.serial('deck counts and screen states', () => {
  test.beforeAll(async ({ browser }) => {
    const setupToken = resetAuthViaCli();
    context = await browser.newContext({
      extraHTTPHeaders: { 'x-forwarded-for': CLIENT_IP },
      viewport: { width: 1440, height: 900 },
      // The service worker would answer fetches before page.route sees them.
      serviceWorkers: 'block',
    });
    page = await context.newPage();
    await signInViaApi(page, setupToken, 'Counts');
    const status = await page.request.get('/api/auth/status');
    csrf = ((await status.json()) as { csrfToken: string }).csrfToken;

    await removeRootDecks();

    // Science (default limit of 20 new a day): Science has 1 note, Physics 2.
    const science = await createDeck('Science');
    await addNotes(science, 1);
    await addNotes(await createDeck('Physics', science), 2);

    // Languages with a limit of 1 new card a day per deck: Spanish holds two
    // new cards but only one is offered today.
    const limited = await createPreset(`One a day ${Date.now()}`, 1);
    const languages = await createDeck('Languages', undefined, limited);
    await addNotes(await createDeck('Spanish', languages, limited), 2);
    await addNotes(await createDeck('French', languages, limited), 1);

    await createDeck('Empty');
    await addNotes(await createDeck(LONG_NAME), 1);
  });

  test.afterAll(async () => {
    await context.close();
  });

  test('a parent shows the rolled-up counts of its subdecks', async () => {
    await openDecks();
    await expect(row('Physics')).toContainText('New 2');
    await expect(row('Science')).toContainText('New 3');
    await expect(row('Science')).toContainText('Due 0');
    // Learning only shows when something is in learning.
    await expect(row('Science')).not.toContainText('Learning');
  });

  test('the daily new-card limit caps each deck before the rollup', async () => {
    await openDecks();
    await expect(row('Spanish')).toContainText('New 1');
    await expect(row('French')).toContainText('New 1');
    await expect(row('Languages')).toContainText('New 2');
  });

  test('zero counts are muted and Study stays a link to the deck', async () => {
    await openDecks();
    const empty = row('Empty');
    await expect(empty).toContainText('New 0');
    await expect(empty.locator('.deck-count.is-zero')).toHaveCount(2);
    await expect(row('Science').locator('.deck-count.is-zero[data-kind="due"]')).toHaveCount(1);
    await expect(row('Science').locator('.deck-count.is-zero[data-kind="new"]')).toHaveCount(0);
    await expect(empty.getByRole('link', { name: 'Study' })).toHaveAttribute(
      'href',
      /^\/study\?deck=[0-9a-f-]{36}$/,
    );
  });

  test('the counts API returns own and rolled-up triples', async () => {
    const response = await page.request.get('/api/decks/counts');
    expect(response.status()).toBe(200);
    const { counts } = (await response.json()) as {
      counts: {
        id: string;
        parentId: string | null;
        own: { new: number; learning: number; due: number };
        subtree: { new: number; learning: number; due: number };
      }[];
    };
    const decks = (await (await page.request.get('/api/decks')).json()) as {
      decks: { id: string; name: string }[];
    };
    const idOf = (name: string) => decks.decks.find((deck) => deck.name === name)?.id;
    const science = counts.find((c) => c.id === idOf('Science'));
    expect(science?.own).toEqual({ new: 1, learning: 0, due: 0 });
    expect(science?.subtree).toEqual({ new: 3, learning: 0, due: 0 });
    const languages = counts.find((c) => c.id === idOf('Languages'));
    expect(languages?.own.new).toBe(0);
    expect(languages?.subtree.new).toBe(2);
  });

  test('a failed load shows an error and Retry recovers', async () => {
    let fail = true;
    await page.route('**/api/decks', async (route) => {
      if (fail) {
        await route.fulfill({ status: 500, body: '{"error":"bad_request"}' });
      } else {
        await route.continue();
      }
    });
    await page.goto('/');
    const alert = page.getByRole('alert');
    await expect(alert).toContainText('Could not load your decks');
    await expect(page.locator('.deck-tree-item')).toHaveCount(0);
    fail = false;
    await alert.getByRole('button', { name: 'Retry' }).click();
    await expect(row('Science')).toBeVisible();
    await expect(page.getByRole('alert')).toHaveCount(0);
    await page.unroute('**/api/decks');
  });

  test('a failed counts request still lists the decks', async () => {
    await page.route('**/api/decks/counts', (route) =>
      route.fulfill({ status: 500, body: '{"error":"bad_request"}' }),
    );
    await openDecks();
    await expect(row('Science')).toBeVisible();
    await expect(page.getByText('Counts are unavailable right now.')).toBeVisible();
    await expect(page.locator('.deck-count')).toHaveCount(0);
    await page.unroute('**/api/decks/counts');
  });

  test('loading shows placeholder rows and then the decks', async () => {
    let release: () => void = () => {};
    const gate = new Promise<void>((resolve) => {
      release = resolve;
    });
    await page.route('**/api/decks', async (route) => {
      await gate;
      await route.continue();
    });
    await page.goto('/');
    await expect(page.locator('.deck-tree-skeleton')).toBeVisible();
    await expect(page.getByRole('status')).toContainText('Loading decks');
    release();
    await expect(row('Science')).toBeVisible();
    await expect(page.locator('.deck-tree-skeleton')).toHaveCount(0);
    await page.unroute('**/api/decks');
  });

  test('no decks shows what to do next', async () => {
    await page.route('**/api/decks', (route) =>
      route.fulfill({
        status: 200,
        contentType: 'application/json',
        body: JSON.stringify({ decks: [] }),
      }),
    );
    await page.goto('/');
    const empty = page.getByRole('status').filter({ hasText: 'No decks yet' });
    await expect(empty).toBeVisible();
    await expect(empty.getByRole('link', { name: 'Read the import guide' })).toHaveAttribute(
      'href',
      /import-export\.md$/,
    );
    await page.unroute('**/api/decks');
  });

  for (const width of [1440, 390]) {
    test(`at ${width}px long names truncate and nothing overflows`, async () => {
      await page.setViewportSize({ width, height: 900 });
      await openDecks();
      const long = row(LONG_NAME);
      await expect(long).toBeVisible();
      const name = long.locator('.deck-name');
      const truncated = await name.evaluate((el) => el.scrollWidth > el.clientWidth);
      // A 90-character name only outgrows the row on a phone.
      expect(truncated).toBe(width < 600);
      expect(await name.evaluate((el) => getComputedStyle(el).textOverflow)).toBe('ellipsis');
      // The page never scrolls sideways, and every Study button and count
      // sits fully inside the row at its normal size.
      const fits = await page.evaluate(
        () => document.documentElement.scrollWidth <= document.documentElement.clientWidth + 1,
      );
      expect(fits).toBe(true);
      const boxes = await page.locator('.deck-tree-item').evaluateAll((items) =>
        items.map((item) => {
          const frame = item.getBoundingClientRect();
          const study = item.querySelector('.deck-study')?.getBoundingClientRect();
          const counts = item.querySelector('.deck-counts')?.getBoundingClientRect();
          return {
            studyWidth: study?.width ?? 0,
            studyInside: !!study && study.left >= frame.left && study.right <= frame.right + 0.5,
            countsInside: !counts || (counts.left >= frame.left && counts.right <= frame.right),
          };
        }),
      );
      expect(boxes.length).toBeGreaterThanOrEqual(6);
      for (const box of boxes) {
        expect(box.studyInside).toBe(true);
        expect(box.countsInside).toBe(true);
        expect(box.studyWidth).toBeGreaterThanOrEqual(56);
      }
      await page.setViewportSize({ width: 1440, height: 900 });
    });
  }
});
