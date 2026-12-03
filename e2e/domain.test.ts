import { expect, test, type BrowserContext, type Page } from '@playwright/test';
import { E2E_ORIGIN, resetAuthViaCli } from './support/cli';
import { cardsOfNote, removeRootDecks } from './support/study-screen';
import { addAuthenticator, enableWebAuthn } from './support/virtual-authenticator';

let counter = 0;
const unique = (name: string) => `${name}-${process.pid}-${(counter += 1)}`;

const BASIC_ID = '00000000-0000-4000-8000-000000000011';
const BASIC_REVERSED_ID = '00000000-0000-4000-8000-000000000012';
const PNG = Buffer.from(
  '89504e470d0a1a0a0000000d49484452000000010000000108060000001f15c4890000000b49444154789c6360000200000500017a5eab3f0000000049454e44ae426082',
  'hex',
);

// v2's create-note response is the bare note: it has no `cards` (v1 did), so the
// cards are read back through /api/browse and /api/study/next.
type Note = { id: string };

test.describe.serial('decks, notes and media', () => {
  let context: BrowserContext;
  let page: Page;

  test.beforeAll(async ({ browser }) => {
    const setupToken = resetAuthViaCli();
    context = await browser.newContext();
    page = await context.newPage();
    const cdp = await enableWebAuthn(page);
    await addAuthenticator(cdp, 'platform');
    await page.goto('/setup');
    await page.getByLabel('Setup token').fill(setupToken);
    await page.getByLabel('Nickname').fill('Domain');
    await page.getByRole('button', { name: 'Create' }).click();
    await expect(page.getByText('Save these codes now. They are shown once.')).toBeVisible();
  });

  test.afterAll(async () => {
    await removeRootDecks(page);
    await context.close();
  });

  async function headers(extra: Record<string, string> = {}) {
    const status = await page.request.get('/api/auth/status');
    const { csrfToken }: { csrfToken: string } = await status.json();
    return { origin: E2E_ORIGIN, 'x-srep-csrf': csrfToken, ...extra };
  }

  async function post<T>(path: string, data: unknown, expected = 201): Promise<T> {
    const response = await page.request.post(path, { headers: await headers(), data });
    expect(response.status(), path).toBe(expected);
    return response.json();
  }

  test('1. the domain routes need a session', async ({ request }) => {
    for (const path of ['/api/decks', '/api/note-types', `/api/media/${'0'.repeat(64)}`]) {
      const response = await request.get(path);
      expect(response.status(), path).toBe(401);
    }
  });

  test('2. decks and notes give the expected cards', async () => {
    const { deck: root } = await post<{ deck: { id: string; path: string } }>('/api/decks', {
      name: unique('E2E'),
    });
    const { deck: child } = await post<{ deck: { id: string; path: string } }>('/api/decks', {
      name: 'Japanese',
      parentId: root.id,
    });
    expect(child.path).toBe(`${root.path}::Japanese`);

    const create = (noteTypeId: string, fields: string[]) =>
      post<{ note: Note }>('/api/notes', { noteTypeId, deckId: child.id, fields, tags: ['E2E'] });
    const basic = (await create(BASIC_ID, ['犬', 'dog'])).note;
    const reversed = (await create(BASIC_REVERSED_ID, ['犬', 'dog'])).note;
    const cards = await Promise.all([basic, reversed].map((n) => cardsOfNote(page, n.id)));
    expect(cards.map((c) => c.length)).toEqual([1, 2]);
    for (const card of cards.flat()) {
      expect(card.deckId).toBe(child.id);
      expect(card.deckPath).toBe(child.path);
      // v2 keeps the tag as typed (v1 lower-cased it); tag search ignores case.
      expect(card.tags).toEqual(['E2E']);
    }
    const tagged = await page.request.get('/api/browse?q=tag:e2e');
    const { rows }: { rows: { noteId: string }[] } = await tagged.json();
    expect(rows.map((row) => row.noteId).sort()).toEqual(
      [...cards.flat().map((card) => card.noteId)].sort(),
    );

    const read = await page.request.get(`/api/notes/${basic.id}`);
    const { note }: { note: Note } = await read.json();
    expect(note.id).toBe(basic.id);

    const renamed = await page.request.patch(`/api/decks/${root.id}`, {
      headers: await headers(),
      data: { name: unique('Lang') },
    });
    const { decks }: { decks: { path: string }[] } = await renamed.json();
    expect(decks).toHaveLength(2);
    expect(decks[1]?.path).toBe(`${decks[0]?.path}::Japanese`);
  });

  test('3. media upload and download', async () => {
    const upload = await page.request.post('/api/media', {
      headers: await headers({ 'content-type': 'image/png', 'x-filename': 'dot.png' }),
      data: PNG,
    });
    expect([200, 201]).toContain(upload.status());
    const { media }: { media: { sha256: string } } = await upload.json();
    const download = await page.request.get(`/api/media/${media.sha256}`);
    expect(download.status()).toBe(200);
    expect(Buffer.from(await download.body())).toEqual(PNG);
    expect(download.headers()['x-content-type-options']).toBe('nosniff');
    expect(download.headers()['content-security-policy']).toBe("sandbox; default-src 'none'");

    const svg = await page.request.post('/api/media', {
      headers: await headers({ 'content-type': 'image/svg+xml' }),
      data: Buffer.from('<svg xmlns="http://www.w3.org/2000/svg"/>'),
    });
    expect(svg.status()).toBe(415);
  });
});
