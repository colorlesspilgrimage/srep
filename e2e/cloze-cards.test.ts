import { expect, test, type BrowserContext, type Page } from '@playwright/test';
import { signInViaApi } from './support/api-signin';
import { E2E_ORIGIN, resetAuthViaCli } from './support/cli';
import {
  cardsOfNote,
  createDeck,
  createNoteWithCards,
  removeRootDecks,
} from './support/study-screen';

/**
 * KNOWN v2 BUG - this spec fails today and is deliberately excluded from CI
 * (KNOWN_BUGS in playwright.config.ts). It pins the cloze behaviour v1 had and
 * the domain rewrite dropped:
 *
 *  1. `desired_cards` (crates/srep-domain/src/core/card_plan.rs) skips every
 *     template whose front contains `{{cloze:`, so `POST /api/notes` with the
 *     built-in Cloze note type creates a note with zero cards.
 *  2. `render_pair` (crates/srep-study/src/service.rs) only substitutes plain
 *     `{{Field}}` tokens, so a cloze card (for example one imported from an
 *     .apkg) is served with the literal front `{{cloze:Text}}`.
 *
 * Remove the KNOWN_BUGS entry when both are fixed so the spec gates again.
 */

const CLOZE_ID = '00000000-0000-4000-8000-000000000013';
const CLIENT_IP = '198.51.100.72';

let context: BrowserContext;
let page: Page;

test.describe.serial('cloze notes', () => {
  test.beforeAll(async ({ browser }) => {
    const setupToken = resetAuthViaCli();
    context = await browser.newContext({ extraHTTPHeaders: { 'x-forwarded-for': CLIENT_IP } });
    page = await context.newPage();
    await signInViaApi(page, setupToken, 'Cloze');
    await removeRootDecks(page);
  });

  test.afterAll(async () => {
    await removeRootDecks(page);
    await context.close();
  });

  test('a cloze note gets one card per gap, rendered with a gap', async () => {
    const deckId = await createDeck(page, 'Cloze e2e');
    const { noteId, cardIds } = await createNoteWithCards(
      page,
      deckId,
      ['{{c1::Tokyo}} is the capital of {{c2::Japan}}', ''],
      { noteTypeId: CLOZE_ID },
    );
    expect(cardIds).toHaveLength(2);
    expect(await cardsOfNote(page, noteId)).toHaveLength(2);

    const fronts: string[] = [];
    for (let shown = 0; shown < 2; shown += 1) {
      const next = await page.request.get(`/api/study/next?deckId=${deckId}`);
      const reply: { status: string; card: { id: string; front: string; reps: number } } =
        await next.json();
      expect(reply.status).toBe('card');
      fronts.push(reply.card.front);
      const answered = await page.request.post('/api/study/answer', {
        headers: {
          origin: E2E_ORIGIN,
          'x-srep-csrf': (await (await page.request.get('/api/auth/status')).json()).csrfToken,
          'content-type': 'application/json',
        },
        data: { cardId: reply.card.id, rating: 3, reps: reply.card.reps, elapsedMs: 1000 },
      });
      expect(answered.ok()).toBeTruthy();
    }
    expect(fronts.sort()).toEqual(
      [
        '<span class="cloze">[...]</span> is the capital of Japan',
        'Tokyo is the capital of <span class="cloze">[...]</span>',
      ].sort(),
    );
  });
});
