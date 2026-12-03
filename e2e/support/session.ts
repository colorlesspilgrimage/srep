import { expect, type Browser, type BrowserContext, type Page } from '@playwright/test';
import { resetAuthViaCli } from './cli';
import { removeRootDecks } from './study-screen';
import { addAuthenticator, enableWebAuthn } from './virtual-authenticator';

const DEFAULT_IP = '198.51.100.42';

/**
 * A fresh signed-in browser context: resets auth through the CLI, enrolls a
 * passkey on the /setup screen with a virtual authenticator, and clears the
 * decks left by earlier specs.
 */
export async function signInViaUi(
  browser: Browser,
  address = DEFAULT_IP,
): Promise<{
  context: BrowserContext;
  page: Page;
}> {
  const setupToken = resetAuthViaCli();
  const context = await browser.newContext({
    extraHTTPHeaders: { 'x-forwarded-for': address },
    viewport: { width: 1440, height: 900 },
    // Specs using this context stub requests with page.route; a service worker
    // would answer them before Playwright sees them.
    serviceWorkers: 'block',
  });
  const page = await context.newPage();
  const cdp = await enableWebAuthn(page);
  await addAuthenticator(cdp, 'platform');
  await page.goto('/setup');
  await page.getByLabel('Setup token').fill(setupToken);
  await page.getByLabel('Nickname').fill('Notes');
  await page.getByRole('button', { name: 'Create' }).click();
  await expect(page.getByText('Save these codes now. They are shown once.')).toBeVisible();
  await removeRootDecks(page);
  return { context, page };
}
