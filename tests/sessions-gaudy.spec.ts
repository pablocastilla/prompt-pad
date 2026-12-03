import { test as base, expect } from '@playwright/test';
import * as path from 'path';
import * as fs from 'fs';
import * as os from 'os';
import { removeTestDir } from './helpers';
import { execSql, initOpenCodeSchema, type SQLInputValue } from './sqliteHelper';
import { launchTauriApp, type TauriAppInstance } from './tauriApp';

interface Sandbox { app: TauriAppInstance; page: TauriAppInstance['page']; dir: string }

/** Gaudy sandbox: OneDrive sync disabled so tests never touch real cloud data. */
const test = base.extend<{ sandbox: Sandbox }>({
  sandbox: async ({}, use) => {
    const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'pp-gaudy-sessions-'));
    fs.writeFileSync(path.join(dir, 'settings.json'), JSON.stringify({ language: 'en', theme: 'gaudy', useOneDrive: false }));
    const app = await launchTauriApp(dir);
    try {
      await expect(app.page.locator('.editor-textarea')).toBeVisible();
      await expect(app.page.locator('html')).toHaveAttribute('data-theme', 'gaudy');
      await use({ app, page: app.page, dir });
    } finally {
      await app.close().catch(() => {});
      removeTestDir(dir);
    }
  },
});

/** Dark sandbox to prove other themes stay sober. */
const testDark = test.extend<{ darkSandbox: Sandbox }>({
  darkSandbox: async ({}, use) => {
    const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'pp-dark-sessions-'));
    fs.writeFileSync(path.join(dir, 'settings.json'), JSON.stringify({ language: 'en', theme: 'dark', useOneDrive: false }));
    const app = await launchTauriApp(dir);
    try {
      await expect(app.page.locator('.editor-textarea')).toBeVisible();
      await expect(app.page.locator('html')).toHaveAttribute('data-theme', 'dark');
      await use({ app, page: app.page, dir });
    } finally {
      await app.close().catch(() => {});
      removeTestDir(dir);
    }
  },
});

function sql(dir: string, statement: string, parameters: SQLInputValue[] = []) {
  execSql(path.join(dir, 'opencode.db'), statement, parameters);
}

function schema(dir: string) {
  initOpenCodeSchema(path.join(dir, 'opencode.db'));
}

function seed(dir: string, id: string, options: { completed?: boolean; error?: boolean } = {}) {
  const time = Date.now();
  sql(dir, 'INSERT INTO session VALUES (?, ?, ?, ?, ?, ?, ?)',
    [id, `Project ${id}`, `C:\\projects\\${id}`, null, time - 1000, time, null]);
  sql(dir, 'INSERT INTO message VALUES (?, ?, ?, ?, ?)', [id + '-user', id, time - 1000, time - 1000,
    JSON.stringify({ role: 'user', time: { created: time - 1000 }, model: { providerID: 'opencode', modelID: 'test-model' } })]);
  sql(dir, 'INSERT INTO message VALUES (?, ?, ?, ?, ?)', [id + '-assistant', id, time, time, JSON.stringify({
    role: 'assistant', time: { created: time, ...(options.completed ? { completed: time } : {}) },
    modelID: 'test-model', providerID: 'opencode', finish: 'stop',
    ...(options.error ? { error: { name: 'MessageAbortedError', data: { message: 'Cancelled by user' } } } : {}),
  })]);
  sql(dir, 'INSERT INTO part VALUES (?, ?, ?, ?, ?, ?)', [id + '-text', id + '-assistant', id, time, time,
    JSON.stringify({ type: 'text', text: 'Working on ' + id })]);
}

function finish(dir: string, id: string, options: { error?: boolean } = {}) {
  const completed = Date.now();
  sql(dir, 'UPDATE message SET data = ?, time_updated = ? WHERE id = ?', [JSON.stringify({
    role: 'assistant', time: { created: completed - 1000, completed }, modelID: 'test-model', providerID: 'opencode', finish: 'stop',
    ...(options.error ? { error: { name: 'MessageAbortedError', data: { message: 'Cancelled by user' } } } : {}),
  }), completed, id + '-assistant']);
}

async function open(page: TauriAppInstance['page']) {
  await page.locator('[data-tour-id="sessions"]').click();
  await expect(page.locator('.sessions-panel')).toBeVisible();
  await expect(page.getByRole('button', { name: 'Refresh', exact: true })).toBeEnabled();
}

const column = (page: TauriAppInstance['page'], id: string) => page.locator(`[data-session-id="${id}"]`);

test('gaudy board runs its kitsch animations that other themes never get', async ({ sandbox }) => {
  const { page, dir } = sandbox;
  schema(dir);
  seed(dir, 'disco');
  seed(dir, 'gold', { completed: true });
  seed(dir, 'drama', { error: true });
  await open(page);

  // Working column breathes with neon; its header runs the disco marquee.
  const workingAnimation = await column(page, 'disco').evaluate(el => getComputedStyle(el).animationName);
  expect(workingAnimation).toBe('gaudy-session-breathe');
  const workingHeaderAnimation = await column(page, 'disco').locator('.session-column-header').evaluate(el => getComputedStyle(el).animationName);
  expect(workingHeaderAnimation).toBe('gaudy-sessions-rollback');

  // Finished column gets the golden shine sweep; error column the dramatic shake.
  const finishedAnimation = await column(page, 'gold').locator('.session-column-header').evaluate(el => getComputedStyle(el, '::after').animationName);
  expect(finishedAnimation).toBe('gaudy-session-shine');
  const errorAnimation = await column(page, 'drama').evaluate(el => getComputedStyle(el).animationName);
  expect(errorAnimation).toBe('gaudy-session-drama');

  // The panel title rolls the rainbow gradient.
  const titleAnimation = await page.locator('.sessions-toolbar h2').evaluate(el => getComputedStyle(el).animationName);
  expect(titleAnimation).toBe('gaudy-sessions-rollback');
});

testDark('light, dark and cyberpunk boards stay sober: no gaudy animations leak in', async ({ darkSandbox }) => {
  const { page, dir } = darkSandbox;
  schema(dir);
  seed(dir, 'sober');
  await open(page);
  const workingAnimation = await column(page, 'sober').evaluate(el => getComputedStyle(el).animationName);
  expect(workingAnimation).toBe('none');
  const headerAnimation = await column(page, 'sober').locator('.session-column-header').evaluate(el => getComputedStyle(el, '::before').animationName);
  expect(headerAnimation).toBe('none');
  const titleAnimation = await page.locator('.sessions-toolbar h2').evaluate(el => getComputedStyle(el).animationName);
  expect(titleAnimation).toBe('none');
});

test('gaudy board erupts in kitschy toasts when a watched turn finishes or errors', async ({ sandbox }) => {
  const { page, dir } = sandbox;
  schema(dir);
  seed(dir, 'star');
  seed(dir, 'flop');
  await open(page);
  await page.waitForTimeout(4000); // Let a poll observe the initial statuses first.

  finish(dir, 'star');
  finish(dir, 'flop', { error: true });
  await expect(page.locator('.gaudy-toast')).toHaveCount(2, { timeout: 12000 });
  await expect(page.locator('.gaudy-toast').filter({ hasText: 'CONFETTI' })).toHaveCount(1);
  await expect(page.locator('.gaudy-toast').filter({ hasText: 'GLITTER' })).toHaveCount(1);

  // Toasts auto-dismiss after 3s and repeated polls must not re-announce the same turn.
  await page.waitForTimeout(4000);
  expect(await page.locator('.gaudy-toast').count()).toBe(0);
  await page.waitForTimeout(4000);
  expect(await page.locator('.gaudy-toast').count()).toBe(0);
});

testDark('dark board keeps silent: no gaudy toasts on the same transitions', async ({ darkSandbox }) => {
  const { page, dir } = darkSandbox;
  schema(dir);
  seed(dir, 'quiet');
  await open(page);
  await page.waitForTimeout(4000);
  finish(dir, 'quiet');
  await page.waitForTimeout(6000);
  expect(await page.locator('.gaudy-toast').count()).toBe(0);
});
