import { expect, test, type Browser, type BrowserContext, type Page } from '@playwright/test';
import { resetAuthViaCli } from './support/cli';
import { signInViaApi } from './support/api-signin';
import { addNote, createDeck, removeRootDecks } from './support/study-screen';

const CLIENT_IP = '198.51.100.52';

let context: BrowserContext;
let page: Page;
const pageErrors: string[] = [];

function palette() {
  return page.getByRole('dialog', { name: 'Command palette' });
}

function trigger() {
  return page.getByRole('button', { name: 'Search / commands' });
}

function box() {
  return palette().getByRole('combobox', { name: 'Search commands' });
}

function option(name: string | RegExp) {
  return palette().getByRole('option', { name });
}

async function signIn(browser: Browser): Promise<void> {
  const setupToken = resetAuthViaCli();
  context = await browser.newContext({
    extraHTTPHeaders: { 'x-forwarded-for': CLIENT_IP },
    viewport: { width: 1440, height: 900 },
    // page.route() cannot see requests the service worker answers.
    serviceWorkers: 'block',
  });
  // The study screen reads navigator.onLine; make that hold in sandboxes with
  // no network interface besides loopback.
  await context.addInitScript(() => {
    Object.defineProperty(navigator, 'onLine', { get: () => true });
  });
  page = await context.newPage();
  page.on('pageerror', (error) => pageErrors.push(error.message));
  await signInViaApi(page, setupToken, 'Palette');
  await removeRootDecks(page);
}

async function home(): Promise<void> {
  await page.goto('/');
  await expect(trigger()).toBeVisible();
}

async function openWithKeyboard(): Promise<void> {
  await page.keyboard.press('Control+k');
  await expect(palette()).toBeVisible();
}

test('guests get no palette on the auth screens', async ({ browser }) => {
  const guest = await browser.newPage({ extraHTTPHeaders: { 'x-forwarded-for': CLIENT_IP } });
  await guest.goto('/login');
  await expect(guest.getByRole('main').or(guest.locator('.auth-panel')).first()).toBeVisible();
  await guest.keyboard.press('Control+k');
  await expect(guest.getByRole('dialog')).toHaveCount(0);
  await expect(guest.getByRole('button', { name: 'Search / commands' })).toHaveCount(0);
  await guest.close();
});

test.describe.serial('command palette', () => {
  test.beforeAll(async ({ browser }) => {
    await signIn(browser);
  });

  test.afterEach(() => {
    // A panic or a listener called after being dropped must fail the test.
    expect(pageErrors.splice(0)).toEqual([]);
  });

  test.afterAll(async () => {
    await context.close();
  });

  test('opens with Ctrl+K, has dialog and combobox semantics, closes with Escape', async () => {
    await home();
    await expect(palette()).toHaveCount(0);
    await openWithKeyboard();
    await expect(palette()).toHaveAttribute('aria-modal', 'true');
    await expect(box()).toBeFocused();
    await expect(box()).toHaveAttribute('aria-expanded', 'true');
    await expect(palette().getByRole('listbox')).toBeVisible();
    await expect(option('Go to Study')).toBeVisible();
    await expect(option('Theme: xAI Light')).toBeVisible();
    await expect(option('Log out')).toBeVisible();
    // The screen you are on and the theme you use are not offered.
    await expect(option('Go to Decks')).toHaveCount(0);
    await expect(option('Theme: xAI Dark')).toHaveCount(0);
    await page.keyboard.press('Escape');
    await expect(palette()).toHaveCount(0);
  });

  test('Ctrl+K toggles it closed again', async () => {
    await home();
    await openWithKeyboard();
    await page.keyboard.press('Control+k');
    await expect(palette()).toHaveCount(0);
  });

  test('the topbar button opens it and the close button and backdrop dismiss it', async () => {
    await home();
    await trigger().click();
    await expect(palette()).toBeVisible();
    await palette().getByRole('button', { name: 'Close command palette' }).click();
    await expect(palette()).toHaveCount(0);
    await expect(trigger()).toBeFocused();

    await trigger().click();
    await expect(palette()).toBeVisible();
    await page.mouse.click(8, 8);
    await expect(palette()).toHaveCount(0);
  });

  test('focus returns to the element that had it, and Tab stays inside', async () => {
    await home();
    const stats = page.getByRole('link', { name: 'Stats', exact: true });
    await stats.focus();
    await expect(stats).toBeFocused();
    await openWithKeyboard();
    await expect(box()).toBeFocused();
    await page.keyboard.press('Tab');
    await expect(palette().getByRole('button', { name: 'Close command palette' })).toBeFocused();
    await page.keyboard.press('Tab');
    await expect(box()).toBeFocused();
    await page.keyboard.press('Shift+Tab');
    await expect(palette().getByRole('button', { name: 'Close command palette' })).toBeFocused();
    await page.keyboard.press('Escape');
    await expect(palette()).toHaveCount(0);
    await expect(stats).toBeFocused();
  });

  test('focus the person moved before the opening focus settles is not pulled back', async () => {
    await home();
    // Open with a synthetic Ctrl+K and, in the same task, move focus the way a
    // quick Tab would: after the effects have run but before the timer that
    // retries the opening focus. That retry must only fill a gap, never undo a
    // move the person already made.
    const label = await page.evaluate(async () => {
      window.dispatchEvent(
        new KeyboardEvent('keydown', { key: 'k', ctrlKey: true, bubbles: true, cancelable: true }),
      );
      const input = () => document.querySelector<HTMLElement>('.palette-input');
      for (let i = 0; i < 50 && document.activeElement !== input(); i++) {
        await Promise.resolve();
      }
      document.querySelector<HTMLElement>('.palette-close')?.focus();
      // Let the zero-delay retry (and a few frames) run.
      await new Promise((resolve) => setTimeout(resolve, 150));
      return document.activeElement?.getAttribute('aria-label') ?? document.activeElement?.tagName;
    });
    expect(label).toBe('Close command palette');
    await page.keyboard.press('Escape');
    await expect(palette()).toHaveCount(0);
  });

  test('typing filters, shows the count, and Enter navigates', async () => {
    await home();
    await openWithKeyboard();
    await box().fill('sett');
    await expect(option(/^Go to Settings/)).toBeVisible();
    await expect(option(/^Go to Study/)).toHaveCount(0);
    await expect(option(/^Go to Settings/)).toHaveAttribute('aria-selected', 'true');
    await expect(palette().getByText('1 command', { exact: true })).toBeVisible();
    await page.keyboard.press('Enter');
    await expect(page).toHaveURL(/\/settings$/);
    await expect(palette()).toHaveCount(0);
    await expect(page.getByRole('heading', { name: 'Preferences' })).toBeVisible();
  });

  test('fuzzy matching finds subsequences', async () => {
    await home();
    await openWithKeyboard();
    await box().fill('gtst');
    await expect(option(/^Go to Stats/)).toBeVisible();
  });

  test('up and down move the active option; Enter runs it', async () => {
    await home();
    await openWithKeyboard();
    const first = palette().getByRole('option').nth(0);
    const second = palette().getByRole('option').nth(1);
    await expect(first).toHaveAttribute('aria-selected', 'true');
    await expect(box()).toHaveAttribute('aria-activedescendant', (await first.getAttribute('id'))!);
    await page.keyboard.press('ArrowDown');
    await expect(second).toHaveAttribute('aria-selected', 'true');
    await expect(first).toHaveAttribute('aria-selected', 'false');
    await expect(box()).toHaveAttribute(
      'aria-activedescendant',
      (await second.getAttribute('id'))!,
    );
    await page.keyboard.press('ArrowUp');
    await expect(first).toHaveAttribute('aria-selected', 'true');
    // ArrowUp from the first option wraps to the last one.
    await page.keyboard.press('ArrowUp');
    await expect(palette().getByRole('option').last()).toHaveAttribute('aria-selected', 'true');
    // ...and ArrowDown from the last wraps to the first (Go to Study).
    await page.keyboard.press('ArrowDown');
    await expect(first).toHaveAttribute('aria-selected', 'true');
    await page.keyboard.press('Enter');
    await expect(page).toHaveURL(/\/study$/);
  });

  test('clicking an option runs it', async () => {
    await home();
    await trigger().click();
    await option(/^Go to Stats/).click();
    await expect(page).toHaveURL(/\/stats$/);
    await expect(palette()).toHaveCount(0);
  });

  test('a query with no match shows the empty state and still offers a card search', async () => {
    await home();
    await openWithKeyboard();
    await box().fill('zzzqq');
    await expect(palette().getByText('No matching commands')).toBeVisible();
    await expect(palette().getByText('0 commands', { exact: true })).toBeVisible();
    await expect(option(/^Browse: search cards for/)).toHaveCount(1);
  });

  test('switching theme applies and persists it', async () => {
    await home();
    await openWithKeyboard();
    await box().fill('high contrast');
    await option(/^Theme: High Contrast/).click();
    await expect(palette()).toHaveCount(0);
    await expect(page.locator('body')).toHaveClass(/tui-theme-high-contrast/);
    await expect(page.locator('.app-root')).toHaveClass(/tui-theme-high-contrast/);
    expect(await page.evaluate(() => localStorage.getItem('srep-theme'))).toBe('high-contrast');
    await page.reload();
    await expect(trigger()).toBeVisible();
    await expect(page.locator('body')).toHaveClass(/tui-theme-high-contrast/);

    await openWithKeyboard();
    await expect(option(/^Theme: High Contrast/)).toHaveCount(0);
    await box().fill('light');
    await page.keyboard.press('Enter');
    await expect(page.locator('body')).toHaveClass(/tui-theme-xai-light/);
    await openWithKeyboard();
    await box().fill('xai dark');
    await page.keyboard.press('Enter');
    await expect(page.locator('body')).toHaveClass(/tui-theme-xai-dark/);
    expect(await page.evaluate(() => localStorage.getItem('srep-theme'))).toBe('xai-dark');
  });

  test('study deck commands list decks, fuzzy-match them and open Study', async () => {
    const spanish = await createDeck(page, 'Palette Spanish');
    await createDeck(page, 'Palette Rust');
    await addNote(page, spanish, 'gato', 'cat');
    await home();
    await openWithKeyboard();
    await expect(option('Study deck: Palette Rust')).toBeVisible();
    await expect(option('Study deck: Palette Spanish')).toBeVisible();
    await box().fill('pal span');
    await expect(option(/^Study deck: Palette Spanish/)).toHaveAttribute('aria-selected', 'true');
    await expect(option(/^Study deck: Palette Rust/)).toHaveCount(0);
    await page.keyboard.press('Enter');
    await expect(page).toHaveURL(new RegExp(`/study\\?deck=${spanish}$`));
    await expect(page.locator('.study-card')).toContainText('gato');
  });

  test('shows a loading state while decks load, with the static commands usable', async () => {
    let release!: () => void;
    const gate = new Promise<void>((resolve) => {
      release = resolve;
    });
    await page.route('**/api/decks', async (route) => {
      await gate;
      await route.continue();
    });
    await home();
    await openWithKeyboard();
    await expect(palette().getByText('Loading decks…')).toBeVisible();
    await expect(option('Go to Stats')).toBeVisible();
    await expect(option(/^Study deck:/)).toHaveCount(0);
    release();
    await expect(option('Study deck: Palette Rust')).toBeVisible();
    await expect(palette().getByText('Loading decks…')).toHaveCount(0);
    await page.unroute('**/api/decks');
  });

  test('shows an error state when decks fail to load but keeps the static commands', async () => {
    await page.route('**/api/decks', (route) => route.fulfill({ status: 500, body: 'nope' }));
    await home();
    await openWithKeyboard();
    await expect(palette().getByText(/Could not load decks/)).toBeVisible();
    await expect(option('Go to Stats')).toBeVisible();
    await expect(option('Log out')).toBeVisible();
    await expect(option(/^Study deck:/)).toHaveCount(0);
    await page.unroute('**/api/decks');
  });

  test('typing k in the Browse search box does not open the palette', async () => {
    await page.goto('/browse');
    await expect(trigger()).toBeVisible();
    const search = page.getByRole('searchbox').or(page.locator('.browse-search input')).first();
    await search.click();
    await page.keyboard.type('kkk /');
    await expect(search).toHaveValue('kkk /');
    await expect(palette()).toHaveCount(0);
    await page.keyboard.press('Escape');
    await expect(palette()).toHaveCount(0);
  });

  test('Browse: search cards opens Browse with the typed query, also from Browse itself', async () => {
    await home();
    await openWithKeyboard();
    await box().fill('gato');
    await option(/^Browse: search cards for “gato”/).click();
    await expect(page).toHaveURL(/\/browse\?q=gato$/);
    const search = page.locator('.browse-search input').first();
    await expect(search).toHaveValue('gato');
    await expect(page.getByText('gato').first()).toBeVisible();

    // Same screen, new query: applied in place, without a page load.
    await page.evaluate(() => {
      (window as unknown as { __softNav: number }).__softNav = 1;
    });
    await openWithKeyboard();
    await box().fill('tag:none');
    await option(/^Browse: search cards for/).click();
    await expect(page).toHaveURL(/\/browse\?q=tag%3Anone$/);
    await expect(page.locator('.browse-search input').first()).toHaveValue('tag:none');
    expect(
      await page.evaluate(() => (window as unknown as { __softNav?: number }).__softNav),
    ).toBe(1);
  });

  test('on the study screen Ctrl+K stays with the study commands', async () => {
    const deck = await createDeck(page, 'Palette Study');
    await addNote(page, deck, 'perro', 'dog');
    await page.goto(`/study?deck=${deck}`);
    await expect(page.locator('.study-card')).toContainText('perro');
    await expect(trigger()).toBeVisible();
    await page.keyboard.press('Control+k');
    await expect(page.getByRole('dialog', { name: 'Commands' })).toBeVisible();
    await expect(palette()).toHaveCount(0);
    // The palette does not open over another modal either.
    await page.keyboard.press('Meta+k');
    await expect(palette()).toHaveCount(0);
    await page.keyboard.press('Escape');
    await expect(page.getByRole('dialog', { name: 'Commands' })).toHaveCount(0);
    // The button, and Cmd+K, still reach it from the study screen.
    await trigger().click();
    await expect(palette()).toBeVisible();
    // Keys typed into the palette do not drive the card behind it.
    await box().fill('3');
    await page.keyboard.press('Escape');
    await expect(page.locator('.study-card')).toContainText('perro');
    await page.keyboard.press('Meta+k');
    await expect(palette()).toBeVisible();
    await page.keyboard.press('Escape');
    await expect(palette()).toHaveCount(0);
  });

  test('Study: choosing another deck switches in place, without a page load', async () => {
    const alpha = await createDeck(page, 'Soft Alpha');
    const bravo = await createDeck(page, 'Soft Bravo');
    await addNote(page, alpha, 'alfa-front', 'alfa-back');
    await addNote(page, bravo, 'bravo-front', 'bravo-back');
    await page.goto(`/study?deck=${alpha}`);
    await expect(page.locator('.study-card')).toContainText('alfa-front');
    // State from the first deck that must not survive the switch.
    await page.keyboard.press('Space');
    await expect(page.locator('.study-back')).toContainText('alfa-back');
    await page.evaluate(() => {
      (window as unknown as { __softNav: number }).__softNav = 1;
    });

    // Ctrl+K belongs to the study commands here; the topbar button (or Cmd+K)
    // opens the palette.
    await trigger().click();
    await box().fill('soft bravo');
    await option(/^Study deck: Soft Bravo/).click();

    await expect(page).toHaveURL(new RegExp(`/study\\?deck=${bravo}$`));
    await expect(page.locator('.study-card')).toContainText('bravo-front');
    await expect(page.locator('.study-card')).not.toContainText('alfa-front');
    // The new card starts on its question side.
    await expect(page.locator('.study-back')).toHaveCount(0);
    await expect(page.getByRole('button', { name: 'Reveal' })).toBeVisible();
    expect(
      await page.evaluate(() => (window as unknown as { __softNav?: number }).__softNav),
    ).toBe(1);

    // And back again, through the keyboard.
    await page.keyboard.press('Meta+k');
    await expect(palette()).toBeVisible();
    await box().fill('soft alpha');
    await expect(option(/^Study deck: Soft Alpha/)).toHaveAttribute('aria-selected', 'true');
    await page.keyboard.press('Enter');
    await expect(page).toHaveURL(new RegExp(`/study\\?deck=${alpha}$`));
    await expect(page.locator('.study-card')).toContainText('alfa-front');
    await expect(page.locator('.study-card')).not.toContainText('bravo-front');
    expect(
      await page.evaluate(() => (window as unknown as { __softNav?: number }).__softNav),
    ).toBe(1);
  });

  test('Study: a slow reply for the deck you left does not replace the new deck', async () => {
    const slow = await createDeck(page, 'Race Slow');
    const quick = await createDeck(page, 'Race Quick');
    await addNote(page, slow, 'slow-front', 'slow-back');
    await addNote(page, quick, 'quick-front', 'quick-back');

    let release!: () => void;
    const gate = new Promise<void>((resolve) => {
      release = resolve;
    });
    const slowQueue = new RegExp(`/api/study/next\\?deckId=${slow}`);
    await page.route(slowQueue, async (route) => {
      await gate;
      await route.continue();
    });

    await page.goto(`/study?deck=${slow}`);
    await expect(page.getByText('Loading your cards…')).toBeVisible();
    await page.evaluate(() => {
      (window as unknown as { __softNav: number }).__softNav = 1;
    });

    await trigger().click();
    await box().fill('race quick');
    await option(/^Study deck: Race Quick/).click();
    await expect(page).toHaveURL(new RegExp(`/study\\?deck=${quick}$`));
    await expect(page.locator('.study-card')).toContainText('quick-front');

    // Let the old deck's queue answer now, after the new one is on screen.
    const late = page.waitForResponse((response) => slowQueue.test(response.url()));
    release();
    await late;
    await page.evaluate(() => new Promise((resolve) => setTimeout(resolve, 250)));
    await expect(page.locator('.study-card')).toContainText('quick-front');
    await expect(page.locator('.study-card')).not.toContainText('slow-front');
    await expect(page).toHaveURL(new RegExp(`/study\\?deck=${quick}$`));
    expect(
      await page.evaluate(() => (window as unknown as { __softNav?: number }).__softNav),
    ).toBe(1);
    await page.unroute(slowQueue);
  });

  test('respects prefers-reduced-motion', async () => {
    await page.emulateMedia({ reducedMotion: 'reduce' });
    await home();
    await openWithKeyboard();
    const animation = await palette().evaluate((el) => getComputedStyle(el).animationName);
    expect(animation).toBe('none');
    await page.keyboard.press('Escape');
    await page.emulateMedia({ reducedMotion: null });
  });

  test('works at 390px wide', async () => {
    await page.setViewportSize({ width: 390, height: 844 });
    await home();
    const button = trigger();
    await expect(button).toBeVisible();
    const buttonBox = (await button.boundingBox())!;
    expect(buttonBox.x).toBeGreaterThanOrEqual(0);
    expect(buttonBox.x + buttonBox.width).toBeLessThanOrEqual(390);
    await button.click();
    await expect(palette()).toBeVisible();
    const dialogBox = (await palette().boundingBox())!;
    expect(dialogBox.x).toBeGreaterThanOrEqual(0);
    expect(dialogBox.x + dialogBox.width).toBeLessThanOrEqual(390);
    expect(dialogBox.y + dialogBox.height).toBeLessThanOrEqual(844);
    const scrollWidth = await page.evaluate(() => document.documentElement.scrollWidth);
    expect(scrollWidth).toBeLessThanOrEqual(390);
    await box().fill('stu');
    await expect(option(/^Go to Study/)).toBeVisible();
    await option(/^Go to Study/).click();
    await expect(page).toHaveURL(/\/study$/);
    await page.setViewportSize({ width: 1440, height: 900 });
  });

  test('Log out ends the session and the palette is gone on the login screen', async () => {
    await home();
    await openWithKeyboard();
    await box().fill('log out');
    await page.keyboard.press('Enter');
    await expect(page).toHaveURL(/\/login$/);
    await expect(page.getByRole('button', { name: 'Search / commands' })).toHaveCount(0);
    await page.keyboard.press('Control+k');
    await expect(palette()).toHaveCount(0);
    const status = await page.request.get('/api/auth/status');
    expect((await status.json()).authenticated).toBe(false);
  });
});
