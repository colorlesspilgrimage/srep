import { createHash } from 'node:crypto';
import { readdirSync, readFileSync, statSync, writeFileSync } from 'node:fs';
import { request as httpRequest } from 'node:http';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { expect, test, type BrowserContext, type Page, type Request } from '@playwright/test';
import { resetAuthViaCli } from './support/cli';
import {
  buildApkg,
  buildNative,
  type PackageInfo,
  type PackageSpec,
} from './support/large-package';
import { addAuthenticator, enableWebAuthn } from './support/virtual-authenticator';

/**
 * Large imports, end to end, through Settings -> Data.
 *
 * SLOW AND OPT-IN. Not part of the default CI run (CI's testMatch lists the
 * specs it runs and this is not one of them; locally the guard below skips it
 * unless asked). It builds three ~190 MB packages (an Anki package in the newer
 * zstd layout and one in the legacy layout, and an srep archive) in a temp dir (deterministic, never committed), imports each one through the
 * real screens, and checks that the import succeeds, not just that it is
 * refused cleanly: progress shown, preview exact, apply exact, media on disk and
 * served, notes found in Browse, one upload per import, spool file cleaned up,
 * and the server's memory staying flat.
 *
 * Run it (Linux; reads /proc for the server's memory):
 *
 *   SREP_E2E_LARGE=1 SREP_E2E_RUST=1 npx playwright test e2e/large-import.test.ts
 *
 * Knobs (all optional):
 *   SREP_E2E_LARGE_MB         package size in decimal MB (default 190; the server
 *                             default limit is 200 MiB = 209.7 MB)
 *   SREP_E2E_LARGE_NOTES      notes per package (default 20000)
 *   SREP_E2E_LARGE_MEDIA      media files per package (default 5000)
 *   SREP_E2E_LARGE_MAX_RSS_MB fail if the server's peak RSS grows by more than
 *                             this during one import (default 250)
 *   SREP_E2E_SERVER_PID       the server's pid, when it cannot be found by its
 *                             PORT environment variable
 *   SREP_IMPORT_TMP_DIR       where the server spools uploads (default
 *                             <tmpdir>/srep-import); must match the server's
 */

test.skip(
  !process.env.SREP_E2E_LARGE,
  'slow: builds and imports two ~190 MB packages; opt in with SREP_E2E_LARGE=1',
);

const CLIENT_IP = '198.51.100.91';
const MB = 1_000_000;
const targetMb = Number(process.env.SREP_E2E_LARGE_MB ?? 190);
const maxRssGrowthMb = Number(process.env.SREP_E2E_LARGE_MAX_RSS_MB ?? 250);
const NOTES = Number(process.env.SREP_E2E_LARGE_NOTES ?? 20_000);
const MEDIA = Number(process.env.SREP_E2E_LARGE_MEDIA ?? 5_000);
const IMPORT_LIMIT = 200 * 1024 * 1024;

function spec(seed: string): PackageSpec {
  return { notes: NOTES, media: MEDIA, targetBytes: targetMb * MB, seed };
}

let context: BrowserContext;
let page: Page;
let origin = '';
const report: string[] = [];

// ---------------------------------------------------------------- server RSS

function serverPid(port: string): number {
  const forced = Number(process.env.SREP_E2E_SERVER_PID ?? 0);
  if (forced > 0) {
    return forced;
  }
  try {
    for (const entry of readdirSync('/proc')) {
      if (!/^\d+$/.test(entry)) {
        continue;
      }
      try {
        if (readFileSync(`/proc/${entry}/comm`, 'utf8').trim() !== 'srep-server') {
          continue;
        }
        if (readFileSync(`/proc/${entry}/environ`, 'utf8').split('\0').includes(`PORT=${port}`)) {
          return Number(entry);
        }
      } catch {
        // Another user's process, or one that just exited.
      }
    }
  } catch {
    // No /proc (not Linux).
  }
  return 0;
}

function statusKb(pid: number, key: 'VmRSS' | 'VmHWM'): number {
  const text = readFileSync(`/proc/${pid}/status`, 'utf8');
  const hit = new RegExp(`^${key}:\\s+(\\d+) kB`, 'm').exec(text);
  return hit ? Number(hit[1]) : 0;
}

type Meter = { stop: () => { baselineMb: number; peakMb: number; growthMb: number } | null };

/** Sample the server's resident set while an import runs. */
function meterServer(): Meter {
  const pid = serverPid(new URL(origin).port);
  if (pid === 0) {
    return { stop: () => null };
  }
  try {
    // Reset the kernel's peak-RSS mark so VmHWM covers only this import.
    writeFileSync(`/proc/${pid}/clear_refs`, '5');
  } catch {
    // Not root: the sampled maximum below still works.
  }
  const baseline = statusKb(pid, 'VmRSS');
  let peak = baseline;
  const timer = setInterval(() => {
    try {
      peak = Math.max(peak, statusKb(pid, 'VmRSS'));
    } catch {
      // The process went away; the test will fail on its own.
    }
  }, 50);
  return {
    stop: () => {
      clearInterval(timer);
      const hwm = statusKb(pid, 'VmHWM');
      peak = Math.max(peak, hwm);
      return {
        baselineMb: baseline / 1024,
        peakMb: peak / 1024,
        growthMb: (peak - baseline) / 1024,
      };
    },
  };
}

// ------------------------------------------------------------------ helpers

const spoolDir = process.env.SREP_IMPORT_TMP_DIR ?? join(tmpdir(), 'srep-import');
let spoolBefore = new Set<string>();

function allSpoolFiles(): string[] {
  try {
    return readdirSync(spoolDir)
      .filter((name) => name.startsWith('upload-'))
      .map((name) => join(spoolDir, name));
  } catch {
    return [];
  }
}

/** Spool files created since this spec started (older runs may have left some). */
function spoolFiles(): string[] {
  return allSpoolFiles().filter((file) => !spoolBefore.has(file));
}

async function openSettings(): Promise<void> {
  await page.goto('/settings');
  await expect(page.getByRole('heading', { name: 'Preferences' })).toBeVisible();
}

function counts(region: ReturnType<Page['getByRole']>, label: string) {
  return region
    .locator('dt', { hasText: new RegExp(`^${label}$`) })
    .locator('xpath=..')
    .locator('dd');
}

function human(bytes: number): string {
  return `${(bytes / 1024 / 1024).toFixed(1)} MB`;
}

async function browseCount(q: string): Promise<number> {
  const response = await page.request.get(`/api/browse?q=${encodeURIComponent(q)}`);
  expect(response.status()).toBe(200);
  return ((await response.json()) as { rows: unknown[] }).rows.length;
}

async function expectMedia(pkg: PackageInfo): Promise<void> {
  expect(pkg.samples.length).toBeGreaterThanOrEqual(3);
  for (const sample of pkg.samples) {
    const response = await page.request.get(`/api/media/${sample.sha256}`);
    expect(response.status(), sample.name).toBe(200);
    expect(response.headers()['content-type']).toContain(sample.mime);
    const body = await response.body();
    expect(body.length).toBe(sample.size);
    expect(createHash('sha256').update(body).digest('hex')).toBe(sample.sha256);
  }
}

/**
 * Pick the file, press Preview, and record what the progress bar did.
 * Returns the distinct intermediate percentages seen while uploading.
 */
/**
 * Upload progress in percent, or -1 when no progress bar is on the page. Reads
 * the DOM in one step: a locator would wait for a bar that has just been
 * replaced by the next phase.
 */
function uploadPercent(): Promise<number> {
  return page.evaluate(() => {
    const bar = document.querySelector<HTMLProgressElement>(
      'progress[aria-label="Upload progress"]',
    );
    return bar && bar.max > 0 ? Math.round((bar.value / bar.max) * 100) : -1;
  });
}

async function previewWithProgress(path: string, size: number): Promise<number[]> {
  await page.getByLabel('Import file').setInputFiles(path);
  await expect(page.locator('.data-picked')).toContainText(human(size));
  await expect(page.getByText('This is a large file.')).toBeVisible();
  const seen: number[] = [];
  // Loopback moves 200 MB in a few seconds, faster than a progress bar can be
  // sampled; cap the upload at 40 MB/s so every phase of it is observable.
  const cdp = await context.newCDPSession(page);
  await cdp.send('Network.enable');
  await cdp.send('Network.emulateNetworkConditions', {
    offline: false,
    latency: 0,
    downloadThroughput: -1,
    uploadThroughput: 40 * 1024 * 1024,
  });
  try {
    const started = page.getByRole('button', { name: 'Preview import' }).click();
    const preview = page.getByRole('region', { name: 'Import preview' });
    const deadline = Date.now() + 600_000;
    await started;
    while (Date.now() < deadline) {
      if ((await preview.count()) > 0) {
        break;
      }
      const value = await uploadPercent();
      if (value > 0 && value < 100 && seen[seen.length - 1] !== value) {
        seen.push(value);
      }
      await page.waitForTimeout(40);
    }
    await expect(preview).toBeVisible();
  } finally {
    await cdp.send('Network.emulateNetworkConditions', {
      offline: false,
      latency: 0,
      downloadThroughput: -1,
      uploadThroughput: -1,
    });
    await cdp.detach();
  }
  return seen;
}

test.describe.serial('large imports through Settings -> Data', () => {
  test.beforeAll(async ({ browser }, info) => {
    // Sign-in is slow on a busy machine (the server and the browser share it).
    test.setTimeout(120_000);
    origin = new URL(String(info.project.use.baseURL)).origin;
    spoolBefore = new Set(allSpoolFiles());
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
    await page.getByLabel('Nickname').fill('Large');
    await page.getByRole('button', { name: 'Create' }).click();
    await expect(page.getByText('Save these codes now. They are shown once.')).toBeVisible();
    await page.getByRole('button', { name: 'I saved the codes, continue' }).click();
    await expect(page.getByRole('heading', { name: 'Your library' })).toBeVisible();
  });

  test.afterAll(async () => {
    await context.close();
    // eslint-disable-next-line no-console
    console.log(`\nLARGE IMPORT REPORT\n${report.join('\n')}\n`);
  });

  test('a body over the limit is refused from its headers, before it is read', async () => {
    const cookies = await context.cookies();
    const status = await page.request.get('/api/auth/status');
    const csrfToken = ((await status.json()) as { csrfToken: string }).csrfToken;
    const url = new URL('/api/import/dry-run', origin);
    const answer = await new Promise<{ status: number; body: string }>((resolve, reject) => {
      const req = httpRequest(
        url,
        {
          method: 'POST',
          headers: {
            'content-length': String(IMPORT_LIMIT + 1),
            'content-type': 'application/octet-stream',
            cookie: cookies.map((c) => `${c.name}=${c.value}`).join('; '),
            origin,
            'x-srep-csrf': csrfToken,
            'x-forwarded-for': CLIENT_IP,
          },
        },
        (res) => {
          let body = '';
          res.on('data', (chunk) => (body += String(chunk)));
          res.on('end', () => resolve({ status: res.statusCode ?? 0, body }));
        },
      );
      req.on('error', reject);
      req.flushHeaders();
      // No body is ever sent: the answer must not wait for one.
      setTimeout(() => req.destroy(new Error('server waited for the body')), 10_000);
    });
    expect(answer.status).toBe(413);
    expect(answer.body).toContain('payload_too_large');
    expect(spoolFiles()).toHaveLength(0);
  });

  test('cancelling an upload midway leaves nothing behind', async () => {
    test.setTimeout(300_000);
    const pkg = buildApkg({ ...spec('cancel'), media: 800, targetBytes: 120 * MB });
    // Slow the upload to ~15 MB/s so there is a window to cancel in.
    const cdp = await context.newCDPSession(page);
    await cdp.send('Network.enable');
    const throttle = (uploadThroughput: number) =>
      cdp.send('Network.emulateNetworkConditions', {
        offline: false,
        latency: 0,
        downloadThroughput: -1,
        uploadThroughput,
      });
    try {
      await openSettings();
      await throttle(15 * 1024 * 1024);
      await page.getByLabel('Import file').setInputFiles(pkg.path);
      await page.getByRole('button', { name: 'Preview import' }).click();
      await expect.poll(uploadPercent, { timeout: 120_000, intervals: [50] }).toBeGreaterThan(15);
      // Some of the file has reached the server and is on disk.
      await expect.poll(() => spoolFiles().length, { timeout: 10_000 }).toBe(1);
      await page.getByRole('button', { name: 'Cancel upload' }).click();
      await expect(page.getByText('Cancelled. Nothing was added.')).toBeVisible();
      await expect.poll(() => spoolFiles().length, { timeout: 30_000 }).toBe(0);
      expect(await browseCount('large-q-')).toBe(0);
      await expect(page.getByRole('button', { name: 'Preview import' })).toBeEnabled();
    } finally {
      await throttle(-1);
      await cdp.detach();
      pkg.dispose();
    }
  });

  for (const layout of ['modern', 'legacy'] as const) {
    test(`a ~190 MB Anki package (${layout} layout): progress, one upload, exact preview, exact apply`, async () => {
      test.setTimeout(1_800_000);
      const label = `apkg-${layout}`;
      const t0 = Date.now();
      const pkg = buildApkg({ ...spec(label), prefix: layout }, layout);
      const built = Date.now() - t0;
      report.push(
        `${label} fixture: ${(pkg.bytes / MB).toFixed(1)} MB (${human(pkg.bytes)}), ${pkg.counts.notes} notes, ` +
          `${pkg.counts.cards} cards, ${pkg.counts.decks} decks, ${pkg.counts.reviews} reviews, ` +
          `${pkg.counts.media} media; built in ${(built / 1000).toFixed(1)} s`,
      );
      expect(pkg.bytes).toBeLessThan(IMPORT_LIMIT);
      const posts: { url: string; bytes: number }[] = [];
      const onRequest = (r: Request): void => {
        if (r.method() === 'POST' && r.url().includes('/api/import/')) {
          posts.push({ url: new URL(r.url()).pathname, bytes: r.postDataBuffer()?.length ?? -1 });
        }
      };
      page.on('request', onRequest);
      try {
        await openSettings();
        const meter = meterServer();
        const previewStart = Date.now();
        const seen = await previewWithProgress(pkg.path, pkg.bytes);
        const previewMs = Date.now() - previewStart;
        const previewMem = meter.stop();

        // Progress: more than one intermediate value, never going backwards.
        expect(seen.length, `progress values seen: ${seen.join(',')}`).toBeGreaterThanOrEqual(3);
        expect([...seen].sort((a, b) => a - b)).toEqual(seen);

        const preview = page.getByRole('region', { name: 'Import preview' });
        await expect(preview).toContainText('This Anki package would add:');
        await expect(counts(preview, 'Notes')).toHaveText(String(pkg.counts.notes));
        await expect(counts(preview, 'Cards')).toHaveText(String(pkg.counts.cards));
        await expect(counts(preview, 'Decks')).toHaveText(String(pkg.counts.decks));
        await expect(counts(preview, 'Reviews')).toHaveText(String(pkg.counts.reviews));
        await expect(counts(preview, 'Media files')).toHaveText(String(pkg.counts.media));
        await expect(preview).toContainText(
          'Media files that are too large or of an unsupported type',
        );
        // The preview wrote nothing...
        expect(await browseCount(pkg.search(1234))).toBe(0);
        // ...and the server holds the one upload on disk, not in memory.
        const spooled = spoolFiles();
        expect(spooled).toHaveLength(1);
        expect(statSync(spooled[0] ?? '').size).toBe(pkg.bytes);

        const applyStart = Date.now();
        const applyMeter = meterServer();
        await page.getByRole('button', { name: 'Import now' }).click();
        await expect(page.getByText('Importing. Large files can take a while')).toBeVisible();
        const done = page.getByRole('status', { name: 'Import result' });
        await expect(done).toContainText('Imported large-package.apkg.', { timeout: 900_000 });
        const applyMs = Date.now() - applyStart;
        const applyMem = applyMeter.stop();
        await expect(counts(done, 'Notes added')).toHaveText(String(pkg.counts.notes));
        await expect(counts(done, 'Cards added')).toHaveText(String(pkg.counts.cards));
        await expect(counts(done, 'Decks added')).toHaveText(String(pkg.counts.decks));
        await expect(counts(done, 'Reviews added')).toHaveText(String(pkg.counts.reviews));
        await expect(counts(done, 'Media added')).toHaveText(String(pkg.counts.media));
        // The form is usable again and the spooled upload is gone.
        await expect(page.getByRole('button', { name: 'Import another file' })).toBeEnabled();
        await expect.poll(() => spoolFiles().length, { timeout: 30_000 }).toBe(0);

        // One upload of the file, then a small apply request.
        expect(posts.filter((p) => p.url === '/api/import/dry-run')).toHaveLength(1);
        expect(posts.filter((p) => p.url === '/api/import/apply')).toHaveLength(1);
        expect(posts.find((p) => p.url === '/api/import/apply')?.bytes ?? 0).toBeLessThan(1024);

        // The data is really there: search, media on disk and served, decks.
        expect(await browseCount(pkg.search(0))).toBeGreaterThanOrEqual(1);
        expect(await browseCount(pkg.search(NOTES - 1))).toBeGreaterThanOrEqual(1);
        expect(await browseCount(pkg.search(MEDIA + 17))).toBeGreaterThanOrEqual(1);
        await expectMedia(pkg);
        const decks = (await (await page.request.get('/api/decks')).json()) as {
          decks: { path?: string; name: string }[];
        };
        expect(decks.decks.length).toBeGreaterThanOrEqual(pkg.counts.decks);

        report.push(
          `${label} import: upload+preview ${(previewMs / 1000).toFixed(1)} s, apply ${(applyMs / 1000).toFixed(1)} s`,
        );
        for (const [step, m] of [
          ['preview', previewMem],
          ['apply', applyMem],
        ] as const) {
          if (m) {
            report.push(
              `${label} ${step}: server RSS ${m.baselineMb.toFixed(0)} MB -> peak ${m.peakMb.toFixed(0)} MB ` +
                `(+${m.growthMb.toFixed(0)} MB)`,
            );
            expect(m.growthMb, `${label} ${step} RSS growth`).toBeLessThan(maxRssGrowthMb);
          } else {
            report.push(
              `${label} ${step}: server RSS not measured (no /proc, or server pid not found)`,
            );
          }
        }

        // The same package again adds nothing, at the same scale.
        await page.getByRole('button', { name: 'Import another file' }).click();
        await previewWithProgress(pkg.path, pkg.bytes);
        await expect(preview).toContainText('already exist');
        await expect(counts(preview, 'Notes')).toHaveText('0');
        await expect(counts(preview, 'Cards')).toHaveText('0');
        expect(spoolFiles()).toHaveLength(1);
        // Discarding the preview deletes the server's copy at once.
        await page.getByRole('button', { name: 'Discard preview' }).click();
        await expect.poll(() => spoolFiles().length, { timeout: 30_000 }).toBe(0);
      } finally {
        page.off('request', onRequest);
        pkg.dispose();
      }
    });
  }

  test('a ~190 MB srep archive imports with all of its media', async () => {
    test.setTimeout(1_800_000);
    const pkg = buildNative({ ...spec('native'), prefix: 'native' });
    report.push(
      `native fixture: ${human(pkg.bytes)}, ${pkg.counts.notes} notes, ${pkg.counts.cards} cards, ` +
        `${pkg.counts.decks} decks, ${pkg.counts.reviews} reviews, ${pkg.counts.media} media`,
    );
    expect(pkg.bytes).toBeLessThan(IMPORT_LIMIT);
    try {
      await openSettings();
      const meter = meterServer();
      const previewStart = Date.now();
      await previewWithProgress(pkg.path, pkg.bytes);
      const previewMs = Date.now() - previewStart;
      const previewMem = meter.stop();
      const preview = page.getByRole('region', { name: 'Import preview' });
      await expect(preview).toContainText('This srep archive would add:');
      await expect(counts(preview, 'Notes')).toHaveText(String(pkg.counts.notes));
      await expect(counts(preview, 'Cards')).toHaveText(String(pkg.counts.cards));
      await expect(counts(preview, 'Media files')).toHaveText(String(pkg.counts.media));

      const applyStart = Date.now();
      const applyMeter = meterServer();
      await page.getByRole('button', { name: 'Import now' }).click();
      const done = page.getByRole('status', { name: 'Import result' });
      await expect(done).toContainText('Imported large-native.zip.', { timeout: 900_000 });
      const applyMs = Date.now() - applyStart;
      const applyMem = applyMeter.stop();
      await expect(counts(done, 'Notes added')).toHaveText(String(pkg.counts.notes));
      await expect(counts(done, 'Cards added')).toHaveText(String(pkg.counts.cards));
      await expect(counts(done, 'Reviews added')).toHaveText(String(pkg.counts.reviews));
      await expect(counts(done, 'Media added')).toHaveText(String(pkg.counts.media));
      await expect.poll(() => spoolFiles().length, { timeout: 30_000 }).toBe(0);

      expect(await browseCount(pkg.search(NOTES - 2))).toBeGreaterThanOrEqual(1);
      await expectMedia(pkg);

      report.push(
        `native import: upload+preview ${(previewMs / 1000).toFixed(1)} s, apply ${(applyMs / 1000).toFixed(1)} s`,
      );
      for (const [label, m] of [
        ['preview', previewMem],
        ['apply', applyMem],
      ] as const) {
        if (m) {
          report.push(
            `native ${label}: server RSS ${m.baselineMb.toFixed(0)} MB -> peak ${m.peakMb.toFixed(0)} MB ` +
              `(+${m.growthMb.toFixed(0)} MB)`,
          );
          expect(m.growthMb, `${label} RSS growth`).toBeLessThan(maxRssGrowthMb);
        }
      }
    } finally {
      pkg.dispose();
    }
  });
});
