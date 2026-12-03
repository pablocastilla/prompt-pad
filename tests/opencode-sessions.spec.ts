import { test as base, expect } from '@playwright/test';
import * as path from 'path';
import * as fs from 'fs';
import * as os from 'os';
import { createHash } from 'crypto';
import { removeTestDir } from './helpers';
import { execSql, initOpenCodeSchema, openSqliteDb, type SQLInputValue } from './sqliteHelper';
import { launchTauriApp, type TauriAppInstance } from './tauriApp';

const MINUTE = 60_000;

const test = base.extend<{ sandbox: { app: TauriAppInstance; page: TauriAppInstance['page']; dir: string } }>({
  sandbox: async ({}, use) => {
    const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'pp-sessions-'));
    fs.writeFileSync(path.join(dir, 'settings.json'), JSON.stringify({ language: 'en', theme: 'dark', useOneDrive: true }));
    fs.writeFileSync(path.join(dir, 'phrases.json'), JSON.stringify([{ id: 'phrase', name: 'Phrase', content: 'Do not insert into dashboard', shortcut: '1' }]));
    fs.writeFileSync(path.join(dir, 'launches.json'), JSON.stringify([{ id: 'launch', name: 'Test launcher', folder: dir, shortcut: '1' }]));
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

function seed(dir: string, id: string, options: {
  title?: string; age?: number; finish?: string; completed?: boolean; error?: boolean;
  role?: string; parent?: string; archived?: boolean;
} = {}) {
  const time = Date.now() - (options.age || 0);
  sql(dir, 'INSERT INTO session VALUES (?, ?, ?, ?, ?, ?, ?)',
    [id, options.title || `Project ${id}`, `C:\\projects\\${id}`, options.parent || null, time - 1000, time, options.archived ? time : null]);
  sql(dir, 'INSERT INTO message VALUES (?, ?, ?, ?, ?)', [id + '-user', id, time - 1000, time - 1000,
    JSON.stringify({ role: 'user', time: { created: time - 1000 }, model: { providerID: 'opencode', modelID: 'test-model' } })]);
  sql(dir, 'INSERT INTO part VALUES (?, ?, ?, ?, ?, ?)', [id + '-prompt', id + '-user', id, time - 1000, time - 1000,
    JSON.stringify({ type: 'text', text: 'Please check ' + id })]);
  if (options.role === 'user') return;
  sql(dir, 'INSERT INTO message VALUES (?, ?, ?, ?, ?)', [id + '-assistant', id, time, time, JSON.stringify({
    role: 'assistant', time: { created: time, ...(options.completed ? { completed: time } : {}) },
    modelID: 'test-model', providerID: 'opencode', finish: options.finish,
    ...(options.error ? { error: { name: 'MessageAbortedError', data: { message: 'Cancelled by user' } } } : {}),
  })]);
  sql(dir, 'INSERT INTO part VALUES (?, ?, ?, ?, ?, ?)', [id + '-text', id + '-assistant', id, time, time,
    JSON.stringify({ type: 'text', text: 'Working on ' + id })]);
}

async function open(page: TauriAppInstance['page']) {
  await page.locator('[data-tour-id="sessions"]').click();
  await expect(page.locator('.sessions-panel')).toBeVisible();
  await expect(page.getByRole('button', { name: 'Refresh', exact: true })).toBeEnabled();
}

const column = (page: TauriAppInstance['page'], id: string) => page.locator(`[data-session-id="${id}"]`);

test('real SQLite sessions appear as independent columns with tools and accurate turn states', async ({ sandbox }) => {
  const { page, dir } = sandbox;
  schema(dir);
  seed(dir, 'active');
  seed(dir, 'tools', { completed: true, finish: 'tool-calls', parent: 'active' });
  seed(dir, 'done', { completed: true, finish: 'stop' });
  seed(dir, 'expired', { completed: true, finish: 'stop', age: 31 * MINUTE });
  seed(dir, 'waiting', { role: 'user' });
  seed(dir, 'uncertain', { age: 60 * MINUTE });
  seed(dir, 'aborted', { error: true });
  seed(dir, 'archived', { archived: true });
  sql(dir, 'INSERT INTO part VALUES (?, ?, ?, ?, ?, ?)', ['tools-tool', 'tools-assistant', 'tools', Date.now(), Date.now(),
    JSON.stringify({ type: 'tool', tool: 'bash', state: { status: 'running', title: 'Running tests' } })]);
  await open(page);
  await expect(page.locator('.session-column')).toHaveCount(6);
  for (const [id, status] of Object.entries({ active: 'working', tools: 'working', done: 'completed', waiting: 'waiting', uncertain: 'unknown', aborted: 'error' })) {
    await expect(column(page, id)).toHaveAttribute('data-status', status);
  }
  await expect(column(page, 'tools')).toContainText('Running tests');
  await expect(column(page, 'tools')).toContainText('Sub-session');
  await expect(column(page, 'active')).toContainText('opencode/test-model');
  await expect(column(page, 'active')).toContainText('Please check active');
  await expect(column(page, 'aborted')).toContainText('Cancelled by user');
  await expect(column(page, 'done')).toContainText('Closes in 30 min');
  const boxes = await page.locator('.session-column').evaluateAll(nodes => nodes.map(n => ({ x: n.getBoundingClientRect().x, y: n.getBoundingClientRect().y })));
  expect(boxes.every(b => b.y === boxes[0].y)).toBe(true);
  expect(boxes[1].x).toBeGreaterThan(boxes[0].x);
  await expect(page.locator('[data-tour-id="sessions"]')).toHaveClass(/active/);
});

test('tool calls show the command that ran and its captured output', async ({ sandbox }) => {
  const { page, dir } = sandbox;
  schema(dir);
  seed(dir, 'run');
  sql(dir, 'INSERT INTO part VALUES (?, ?, ?, ?, ?, ?)', ['run-py', 'run-assistant', 'run', Date.now(), Date.now(),
    JSON.stringify({ type: 'tool', tool: 'bash', state: { status: 'completed', input: { command: 'python analyze.py --fast' }, output: 'Total: 42' } })]);
  sql(dir, 'INSERT INTO part VALUES (?, ?, ?, ?, ?, ?)', ['run-err', 'run-assistant', 'run', Date.now(), Date.now(),
    JSON.stringify({ type: 'tool', tool: 'bash', state: { status: 'error', input: { command: 'python boom.py' }, error: 'Traceback: NameError' } })]);
  await open(page);
  const col = column(page, 'run');
  await expect(col).toContainText('python analyze.py --fast');
  await expect(col).toContainText('Total: 42');
  await expect(col).toContainText('python boom.py');
  await expect(col.locator('.session-event-command')).toHaveCount(2);
  await expect(col.locator('.session-event-output:not(.session-event-output-error)')).toHaveText('Total: 42');
  await expect(col.locator('.session-event-output-error')).toContainText('Traceback: NameError');
  // Input and output survive the mobile API payload as plain fields.
  const { port, key } = await page.evaluate(() => window.electronAPI.startRemoteSessions());
  const api = await fetch(`http://127.0.0.1:${port}/api/sessions?key=${encodeURIComponent(key)}`).then(r => r.json());
  const tools = api.sessions[0].activity.filter((a: { type: string }) => a.type === 'tool');
  expect(tools.find((a: { input: string }) => a.input === 'python analyze.py --fast').output).toBe('Total: 42');
});

test('columns keep a stable position while sessions change status and activity', async ({ sandbox }) => {
  const { page, dir } = sandbox;
  schema(dir);
  seed(dir, 'older', { age: 3 * MINUTE });
  seed(dir, 'newer', { age: 1 * MINUTE });
  await open(page);
  const order = () => page.locator('.session-column').evaluateAll(nodes => nodes.map(n => n.getAttribute('data-session-id')));
  await expect.poll(order).toEqual(['newer', 'older']); // Newest column on the left, then frozen.
  // The older session becomes the busiest one; it must not jump to the front.
  sql(dir, 'UPDATE part SET data = ?, time_updated = ? WHERE id = ?',
    [JSON.stringify({ type: 'text', text: 'Old session just streamed' }), Date.now() + 1000, 'older-text']);
  await expect(column(page, 'older')).toContainText('Old session just streamed', { timeout: 8000 });
  await expect.poll(order).toEqual(['newer', 'older']);
  // Finishing the newest session must not shove its column to the end either.
  sql(dir, 'UPDATE message SET data = ?, time_updated = ? WHERE id = ?', [JSON.stringify({
    role: 'assistant', finish: 'stop', time: { created: Date.now() - 1000, completed: Date.now() },
    modelID: 'test-model', providerID: 'opencode',
  }), Date.now(), 'newer-assistant']);
  await expect(column(page, 'newer')).toHaveAttribute('data-status', 'completed', { timeout: 8000 });
  await expect.poll(order).toEqual(['newer', 'older']);
});

test('sessions created after the board is open join at the right end', async ({ sandbox }) => {
  const { page, dir } = sandbox;
  schema(dir);
  seed(dir, 'first', { age: 2 * MINUTE });
  seed(dir, 'second', { age: 1 * MINUTE });
  await open(page);
  const order = () => page.locator('.session-column').evaluateAll(nodes => nodes.map(n => n.getAttribute('data-session-id')));
  await expect.poll(order).toEqual(['second', 'first']);
  // A brand-new session must not shove the existing columns leftwards.
  seed(dir, 'third');
  await expect(column(page, 'third')).toContainText('Please check third', { timeout: 8000 });
  await expect.poll(order).toEqual(['second', 'first', 'third']);
});

test('polling streams new activity, detects finalization and removes exactly at the 30-minute boundary', async ({ sandbox }) => {
  const { page, dir } = sandbox;
  schema(dir);
  seed(dir, 'live');
  await open(page);
  await expect(column(page, 'live')).toHaveAttribute('data-status', 'working');
  sql(dir, 'UPDATE part SET data = ?, time_updated = ? WHERE id = ?',
    [JSON.stringify({ type: 'text', text: 'Fresh streamed output' }), Date.now(), 'live-text']);
  await expect(column(page, 'live')).toContainText('Fresh streamed output', { timeout: 8000 });
  const completed = Date.now();
  sql(dir, 'UPDATE message SET data = ?, time_updated = ? WHERE id = ?', [JSON.stringify({
    role: 'assistant', finish: 'stop', time: { created: completed - 1000, completed }, modelID: 'test-model', providerID: 'opencode',
  }), completed, 'live-assistant']);
  await expect(column(page, 'live')).toHaveAttribute('data-status', 'completed', { timeout: 8000 });

  await page.evaluate((ms) => window.__PROMPT_PAD_TEST__?.setTestClockMs(ms), completed + 30 * MINUTE - 1);
  const beforeBoundary = await page.evaluate(() => window.electronAPI.getOpenCodeSessions());
  expect(beforeBoundary.sessions).toHaveLength(1);

  await page.evaluate((ms) => window.__PROMPT_PAD_TEST__?.setTestClockMs(ms), completed + 30 * MINUTE);
  const atBoundary = await page.evaluate(() => window.electronAPI.getOpenCodeSessions());
  expect(atBoundary.sessions).toHaveLength(0);

  await expect(column(page, 'live')).toHaveCount(0, { timeout: 8000 });
  await expect(page.locator('.sessions-empty')).toContainText('No visible active');
});

test('manual closure survives streaming, reopening the tab and app restart; new prompts restore the session', async ({ sandbox }) => {
  const { app, page, dir } = sandbox;
  schema(dir);
  seed(dir, 'hidden');
  const hash = () => createHash('sha256').update(fs.readFileSync(path.join(dir, 'opencode.db'))).digest('hex');
  const before = hash();
  await open(page);
  await column(page, 'hidden').getByRole('button', { name: 'Close column: Project hidden' }).click();
  await expect(column(page, 'hidden')).toHaveCount(0);
  expect(hash()).toBe(before); // The monitor and close action never mutate OpenCode's database.
  expect(JSON.parse(fs.readFileSync(path.join(dir, 'opencode-sessions-hidden.json'), 'utf8'))).toEqual({ hidden: 'hidden-user' });
  sql(dir, 'UPDATE part SET time_updated = ? WHERE id = ?', [Date.now(), 'hidden-text']);
  await page.locator('.tab.active .tab-close').click();
  await open(page);
  await expect(column(page, 'hidden')).toHaveCount(0);
  await app.close();
  const restarted = await launchTauriApp(dir);
  try {
    const nextPage = restarted.page;
    await expect(nextPage.locator('.editor-textarea')).toBeVisible();
    await open(nextPage);
    await expect(column(nextPage, 'hidden')).toHaveCount(0);
    await expect(nextPage.getByRole('button', { name: 'Restore hidden (1)' })).toBeVisible();
    sql(dir, 'INSERT INTO message VALUES (?, ?, ?, ?, ?)', ['new-user', 'hidden', Date.now() + 100, Date.now(), JSON.stringify({ role: 'user' })]);
    await expect(column(nextPage, 'hidden')).toHaveAttribute('data-status', 'waiting', { timeout: 8000 });
  } finally { await restarted.close(); }
});

test('restore hidden and search by title, model and directory', async ({ sandbox }) => {
  const { page, dir } = sandbox;
  schema(dir);
  seed(dir, 'alpha', { title: 'Fix café rendering' });
  seed(dir, 'beta');
  await open(page);
  await column(page, 'alpha').locator('.session-close').click();
  await expect(column(page, 'alpha')).toHaveCount(0);
  await page.getByRole('button', { name: 'Restore hidden (1)' }).click();
  await expect(column(page, 'alpha')).toBeVisible();
  const search = page.getByRole('searchbox');
  await search.fill('CAFÉ');
  await expect(page.locator('.session-column')).toHaveCount(1);
  await expect(column(page, 'alpha')).toBeVisible();
  await search.fill('projects\\beta');
  await expect(page.locator('.session-column')).toHaveCount(1);
  await expect(column(page, 'beta')).toBeVisible();
  await search.fill('test-model');
  await expect(page.locator('.session-column')).toHaveCount(2);
  await search.fill('nonexistent');
  await expect(page.locator('.sessions-empty')).toContainText('No matching sessions');
  await search.fill('');
  await expect(page.locator('.session-column')).toHaveCount(2);
});

test('missing database is isolated and automatically discovered when created', async ({ sandbox }) => {
  const { page, dir } = sandbox;
  await open(page);
  await expect(page.locator('.sessions-empty')).toContainText('database not found');
  expect(await page.evaluate(() => window.electronAPI.getOpenCodeSessions())).toMatchObject({ dbPath: null, sessions: [] });
  schema(dir);
  seed(dir, 'new');
  await expect(column(page, 'new')).toBeVisible({ timeout: 8000 });
  await expect(page.locator('.sessions-source')).toContainText(dir);
  expect(fs.existsSync(path.join(dir, 'webview2-profile'))).toBe(true);
  const settings = await page.evaluate(() => window.electronAPI.loadSettings());
  expect(settings.useOneDrive).toBe(true); // Even enabled sync cannot escape the test sandbox.
});

test('schema errors surface and recover automatically; older schemas and malformed rows stay usable', async ({ sandbox }) => {
  const { page, dir } = sandbox;
  sql(dir, 'CREATE TABLE session (id TEXT)');
  await open(page);
  await expect(page.getByRole('alert')).toContainText('Unsupported OpenCode session schema');
  sql(dir, 'DROP TABLE session');
  schema(dir);
  seed(dir, 'valid');
  seed(dir, 'malformed');
  sql(dir, 'UPDATE message SET data = ? WHERE id = ?', ['not-json', 'malformed-assistant']);
  sql(dir, 'ALTER TABLE session DROP COLUMN parent_id; ALTER TABLE session DROP COLUMN time_archived;');
  await expect(column(page, 'valid')).toBeVisible({ timeout: 8000 });
  await expect(column(page, 'malformed')).toHaveAttribute('data-status', 'unknown');
  await expect(page.getByRole('alert')).toHaveCount(0);
});

test('WAL reads see committed data during a writer transaction and recover after commit', async ({ sandbox }) => {
  const { page, dir } = sandbox;
  schema(dir);
  seed(dir, 'wal');
  await open(page);
  const writerDb = openSqliteDb(path.join(dir, 'opencode.db'));
  writerDb.exec("BEGIN IMMEDIATE; UPDATE session SET title = 'Committed after poll' WHERE id = 'wal'");
  try {
    await page.getByRole('button', { name: 'Refresh', exact: true }).click();
    await expect(page.getByRole('button', { name: 'Refresh', exact: true })).toBeEnabled();
    await expect(column(page, 'wal')).toContainText('Project wal');
    writerDb.exec('COMMIT');
    await expect(column(page, 'wal')).toContainText('Committed after poll', { timeout: 8000 });
    await expect(page.getByRole('alert')).toHaveCount(0);
  } finally {
    writerDb.close();
  }
});

test('dashboard tabs are singleton, excluded from autosave and protected against prompt actions', async ({ sandbox }) => {
  const { page } = sandbox;
  await page.locator('.editor-textarea').fill('Keep my draft');
  await open(page);
  await page.locator('[data-tour-id="sessions"]').click();
  await expect(page.locator('.tab')).toHaveCount(2);
  await expect(page.locator('.header-btn[title="Copy prompt"]')).toBeDisabled();
  await expect(page.locator('.header-btn[title="Save"]')).toBeDisabled();
  await page.keyboard.press('Control+s');
  await page.keyboard.press('Control+1');
  await page.keyboard.press('Control+Shift+1');
  await expect(page.locator('.model-picker-overlay')).toHaveCount(0);
  await expect.poll(async () => (await page.evaluate(() => window.electronAPI.loadSession()))?.tabs.map(t => t.content)).toEqual(['Keep my draft']);
  await page.locator('.tab.active .tab-close').click();
  await expect(page.locator('.editor-textarea')).toHaveText('Keep my draft');
  await open(page);
  await page.locator('.tab').first().locator('.tab-close').click();
  await expect(page.locator('.tab')).toHaveCount(1);
  await page.locator('.tab.active .tab-close').click();
  await expect(page.locator('.editor-textarea')).toBeVisible();
  await expect(page.locator('.tab')).toHaveCount(1);
});

test('Spanish copy and all themes render at narrow width with horizontally scrollable columns', async ({ sandbox }, testInfo) => {
  const { page, dir } = sandbox;
  schema(dir);
  for (const id of ['one', 'two', 'three']) seed(dir, id);
  await page.locator('[data-tour-id="settings"]').click();
  await page.locator('.settings-panel select').first().selectOption('es');
  await page.locator('[data-tour-id="sessions"]').click();
  await expect(page.locator('.sessions-toolbar h2')).toContainText('Sesiones');
  await expect(column(page, 'one')).toContainText('Trabajando');
  await page.setViewportSize({ width: 700, height: 600 });
  for (const theme of ['light', 'dark', 'cyberpunk', 'gaudy']) {
    await page.locator('[data-tour-id="settings"]').click();
    await page.locator('.theme-card', { has: page.locator(`.theme-preview-${theme}`) }).click();
    await page.locator('[data-tour-id="settings"]').click();
    await expect(page.locator('html')).toHaveAttribute('data-theme', theme);
    const dimensions = await page.locator('.sessions-board').evaluate(el => ({ width: el.clientWidth, scroll: el.scrollWidth, height: el.clientHeight }));
    expect(dimensions.scroll).toBeGreaterThan(dimensions.width);
    expect(dimensions.height).toBeGreaterThan(150);
    await column(page, 'three').locator('.session-close').scrollIntoViewIfNeeded();
    await expect(column(page, 'three').locator('.session-close')).toBeInViewport();
  }
  await page.screenshot({ path: testInfo.outputPath('sessions-spanish-gaudy.png') });
});

test('explicit database paths work; test mode never falls back to personal or XDG data', async ({ sandbox }) => {
  const { dir } = sandbox;
  const xdg = path.join(dir, 'xdg');
  const xdgDb = path.join(xdg, 'opencode', 'opencode.db');
  const custom = path.join(dir, 'custom.db');
  initOpenCodeSchema(xdgDb);
  initOpenCodeSchema(custom);

  const isolatedDir = path.join(dir, 'isolated');
  fs.mkdirSync(isolatedDir, { recursive: true });
  const appIsolated = await launchTauriApp(isolatedDir, { env: { XDG_DATA_HOME: xdg } });
  try {
    const snap = await appIsolated.page.evaluate(() => window.electronAPI.getOpenCodeSessions());
    expect(snap.dbPath).toBeNull();
  } finally {
    await appIsolated.close();
  }

  const explicitDir = path.join(dir, 'explicit');
  fs.mkdirSync(explicitDir, { recursive: true });
  const appExplicit = await launchTauriApp(explicitDir, { env: { PROMPT_PAD_OPENCODE_DB: custom } });
  try {
    const snap = await appExplicit.page.evaluate(() => window.electronAPI.getOpenCodeSessions());
    expect(snap.dbPath).toBe(custom);
  } finally {
    await appExplicit.close();
  }
});

test('fresh tool activity keeps old messages active; scrolling up is respected while output streams', async ({ sandbox }) => {
  const { page, dir } = sandbox;
  schema(dir);
  seed(dir, 'long', { age: 60 * MINUTE });
  sql(dir, 'INSERT INTO part VALUES (?, ?, ?, ?, ?, ?)', ['long-tool', 'long-assistant', 'long', Date.now(), Date.now(),
    JSON.stringify({ type: 'tool', tool: 'bash', state: { status: 'running', title: 'Long-running task' } })]);
  sql(dir, 'UPDATE part SET data = ? WHERE id = ?', [JSON.stringify({ type: 'text', text: 'Progress line\n'.repeat(100) }), 'long-text']);
  await open(page);
  await expect(column(page, 'long')).toHaveAttribute('data-status', 'working');
  const activity = column(page, 'long').locator('.session-activity');
  await expect.poll(() => activity.evaluate(el => el.scrollHeight - el.scrollTop - el.clientHeight)).toBeLessThan(40);
  await activity.evaluate(el => { el.scrollTop = 0; el.dispatchEvent(new Event('scroll')); });
  sql(dir, 'UPDATE part SET data = ?, time_updated = ? WHERE id = ?', [JSON.stringify({ type: 'text', text: 'New streamed progress\n'.repeat(130) }), Date.now(), 'long-text']);
  await expect(activity).toContainText('New streamed progress', { timeout: 8000 });
  expect(await activity.evaluate(el => el.scrollTop)).toBe(0);
  await activity.evaluate(el => { el.scrollTop = el.scrollHeight; el.dispatchEvent(new Event('scroll')); });
  sql(dir, 'UPDATE part SET data = ?, time_updated = ? WHERE id = ?', [JSON.stringify({ type: 'text', text: 'Following again\n'.repeat(150) }), Date.now(), 'long-text']);
  await expect(activity).toContainText('Following again', { timeout: 8000 });
  await expect.poll(() => activity.evaluate(el => el.scrollHeight - el.scrollTop - el.clientHeight)).toBeLessThan(40);
});

test('opencode v2 dismissal stays hidden even when more than 12 assistant messages follow the user prompt', async ({ sandbox }) => {
  const { page, dir } = sandbox;
  schema(dir);
  sql(dir, `
    CREATE TABLE IF NOT EXISTS session_v2 (id TEXT PRIMARY KEY, slug TEXT, title TEXT, directory TEXT, parent_id TEXT, time_created INTEGER, time_updated INTEGER, time_idle INTEGER, time_archived INTEGER);
    CREATE TABLE IF NOT EXISTS session_message (id TEXT PRIMARY KEY, session_id TEXT, seq INTEGER, type TEXT, time_created INTEGER, time_updated INTEGER, data TEXT);
  `);
  const now = Date.now();
  sql(dir, 'INSERT INTO session_v2 VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)',
    ['ses-v2-long', 'v2-long', 'Long V2 Session', 'C:\\work', null, now - 5000, now, null, null]);
  sql(dir, 'INSERT INTO session_message VALUES (?, ?, ?, ?, ?, ?, ?)',
    ['msg-user-root', 'ses-v2-long', 1, 'user', now - 4000, now - 4000, JSON.stringify({ text: 'User prompt' })]);
  for (let i = 2; i <= 18; i++) {
    sql(dir, 'INSERT INTO session_message VALUES (?, ?, ?, ?, ?, ?, ?)',
      [`msg-asst-${i}`, 'ses-v2-long', i, 'assistant', now - 3000 + i * 100, now - 3000 + i * 100, JSON.stringify({ content: [{ type: 'text', text: `Step ${i}` }] })]);
  }

  const before = await page.evaluate(() => window.electronAPI.getOpenCodeSessions());
  expect(before.sessions).toHaveLength(1);
  expect(before.sessions[0]?.turnId).toBe('msg-user-root');

  await page.evaluate(() => window.electronAPI.dismissOpenCodeSession('ses-v2-long', 'msg-user-root'));
  const after = await page.evaluate(() => window.electronAPI.getOpenCodeSessions());
  expect(after.sessions).toHaveLength(0);
  expect(after.hiddenCount).toBe(1);
});

test('stale non-terminal sessions older than 24 hours are excluded from the board', async ({ sandbox }) => {
  const { page, dir } = sandbox;
  schema(dir);
  const now = Date.now();
  const ancientTime = now - 25 * 60 * 60 * 1000;
  sql(dir, 'INSERT INTO session VALUES (?, ?, ?, ?, ?, ?, ?)',
    ['ses-ancient', 'Ancient session', 'C:\\old', null, ancientTime, ancientTime, null]);
  sql(dir, 'INSERT INTO message VALUES (?, ?, ?, ?, ?)',
    ['msg-ancient', 'ses-ancient', ancientTime, ancientTime, JSON.stringify({ role: 'user' })]);

  const snapshot = await page.evaluate(() => window.electronAPI.getOpenCodeSessions());
  expect(snapshot.sessions.some(s => s.id === 'ses-ancient')).toBe(false);
});
