import { test as base, expect, chromium } from '@playwright/test';
import * as path from 'path';
import * as fs from 'fs';
import * as os from 'os';
import { startFakeOpenCode } from './fakeOpenCodeServer';
import { removeTestDir } from './helpers';
import { execSql, initOpenCodeSchema, type SQLInputValue } from './sqliteHelper';
import { launchTauriApp, type TauriAppInstance } from './tauriApp';

/** Sessions sandbox: OneDrive disabled so tests never touch real cloud data. */
const test = base.extend<{ sandbox: { app: TauriAppInstance; page: TauriAppInstance['page']; dir: string } }>({
  sandbox: async ({}, use) => {
    const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'pp-sessions-interactions-'));
    fs.writeFileSync(path.join(dir, 'settings.json'), JSON.stringify({ language: 'en', theme: 'dark', useOneDrive: false }));
    const app = await launchTauriApp(dir);
    try {
      await expect(app.page.locator('.editor-textarea')).toBeVisible();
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

function seedTextPart(dir: string, id: string, text: string) {
  const time = Date.now();
  sql(dir, 'INSERT INTO session VALUES (?, ?, ?, ?, ?, ?, ?)',
    [id, `Project ${id}`, `C:\\projects\\${id}`, null, time - 2000, time, null]);
  sql(dir, 'INSERT INTO message VALUES (?, ?, ?, ?, ?)',
    [id + '-user', id, time - 2000, time - 2000, JSON.stringify({ role: 'user', time: { created: time - 2000 } })]);
  sql(dir, 'INSERT INTO message VALUES (?, ?, ?, ?, ?)', [id + '-assistant', id, time - 1000, time - 1000, JSON.stringify({
    role: 'assistant', time: { created: time - 1000 }, modelID: 'test-model', providerID: 'opencode',
  })]);
  sql(dir, 'INSERT INTO part VALUES (?, ?, ?, ?, ?, ?)',
    [id + '-text', id + '-assistant', id, time - 1000, time - 1000, JSON.stringify({ type: 'text', text })]);
}

async function open(page: TauriAppInstance['page']) {
  await page.locator('[data-tour-id="sessions"]').click();
  await expect(page.locator('.sessions-panel')).toBeVisible();
  await expect(page.getByRole('button', { name: 'Refresh', exact: true })).toBeEnabled();
}

const column = (page: TauriAppInstance['page'], id: string) => page.locator(`[data-session-id="${id}"]`);

test('the board shows and answers OpenCode questions and permission requests', async ({ sandbox }) => {
  const { page, dir } = sandbox;
  schema(dir);
  seedTextPart(dir, 'q1', 'Waiting for your decision.');

  // The live interactions live in the OpenCode server; stub the frontend bridge
  // surface so the board renders a pending question and permission request.
  await page.evaluate(() => {
    const store = (window as unknown as { __ppReplies: { questions: unknown[]; permissions: unknown[] } }).__ppReplies =
      { questions: [], permissions: [] };
    window.electronAPI.getOpenCodeInteractions = async () => ({
      permissions: [{ id: 'per_test1', sessionID: 'q1', permission: 'bash', patterns: ['rm -rf build'], always: [], metadata: {} }],
      questions: [{
        id: 'que_test1', sessionID: 'q1',
        questions: [{
          question: 'Which database should I use?', header: 'Storage',
          options: [{ label: 'Postgres', description: 'Relational' }, { label: 'Mongo', description: 'Document' }],
          custom: true,
        }],
      }],
    });
    window.electronAPI.replyOpenCodeQuestion = async (requestId: string, answers: string[][]) => {
      store.questions.push({ requestId, answers });
    };
    window.electronAPI.replyOpenCodePermission = async (requestId: string, reply: 'once' | 'always' | 'reject') => {
      store.permissions.push({ requestId, reply });
    };
  });

  await open(page);
  const col = column(page, 'q1');

  // Question renders with its options and a custom answer box.
  const question = col.locator('.session-interaction-question');
  await expect(question).toBeVisible();
  await expect(question.locator('.session-interaction-text')).toHaveText('Which database should I use?');
  await expect(question.locator('.session-question-option')).toHaveCount(2);
  await expect(question.locator('.session-question-custom')).toBeVisible();

  await question.locator('.session-question-option', { hasText: 'Postgres' }).click();
  await question.getByRole('button', { name: 'Answer' }).click();
  await expect.poll(() => page.evaluate(() =>
    (window as unknown as { __ppReplies: { questions: { requestId: string; answers: string[][] }[] } }).__ppReplies.questions.length
  )).toBe(1);
  const questionReply = await page.evaluate(() =>
    (window as unknown as { __ppReplies: { questions: { requestId: string; answers: string[][] }[] } }).__ppReplies.questions[0]
  );
  expect(questionReply.requestId).toBe('que_test1');
  expect(questionReply.answers).toEqual([['Postgres']]);

  // Permission renders its command and replies with the chosen option.
  const permission = column(page, 'q1').locator('.session-interaction-permission');
  await expect(permission).toBeVisible();
  await expect(permission.locator('.session-interaction-command')).toContainText('bash');
  await expect(permission.locator('.session-interaction-command')).toContainText('rm -rf build');
  await permission.getByRole('button', { name: 'Allow always' }).click();
  await expect.poll(() => page.evaluate(() =>
    (window as unknown as { __ppReplies: { permissions: { requestId: string; reply: string }[] } }).__ppReplies.permissions.length
  )).toBe(1);
  const permissionReply = await page.evaluate(() =>
    (window as unknown as { __ppReplies: { permissions: { requestId: string; reply: string }[] } }).__ppReplies.permissions[0]
  );
  expect(permissionReply).toEqual({ requestId: 'per_test1', reply: 'always' });
});

test('a vertical wheel outside a column scrolls the board horizontally', async ({ sandbox }) => {
  const { page, dir } = sandbox;
  schema(dir);
  seedTextPart(dir, 'scroll-one', 'First');
  seedTextPart(dir, 'scroll-two', 'Second');
  await open(page);

  const board = page.locator('.sessions-board');
  await expect(board).toBeVisible();
  const before = await board.evaluate(el => el.scrollLeft);
  expect(before).toBe(0);

  // A wheel event over the board background (not inside a column's scrollable
  // activity) is translated into horizontal movement.
  await board.dispatchEvent('wheel', { deltaY: 240, deltaX: 0 });
  await expect.poll(async () => board.evaluate(el => el.scrollLeft)).toBeGreaterThan(0);

  // A wheel inside a column's activity keeps its default vertical behaviour and
  // must not move the board.
  await board.evaluate(el => { el.scrollLeft = 0; });
  await column(page, 'scroll-one').locator('.session-activity').dispatchEvent('wheel', { deltaY: 120, deltaX: 0 });
  const after = await board.evaluate(el => el.scrollLeft);
  expect(after).toBe(0);
});

test('the mobile page follows the selected theme and cannot ask without an active session', async ({ sandbox }) => {
  const { page, dir } = sandbox;
  schema(dir);
  seedTextPart(dir, 'mob-theme', 'Hello');

  await page.evaluate(() => window.electronAPI.saveSettings({
    theme: 'cyberpunk',
    language: 'en',
    useOneDrive: false,
    phraseShortcutModifier: 'ctrl',
    launchShortcutModifier: 'ctrl+shift',
    openVsCodeShortcutModifier: 'ctrl+alt+shift',
  }));
  const { port, key } = await page.evaluate(() => window.electronAPI.startRemoteSessions());

  const html = await (await fetch(`http://127.0.0.1:${port}/?key=${encodeURIComponent(key)}`)).text();
  const sessions = await (await fetch(`http://127.0.0.1:${port}/api/sessions?key=${encodeURIComponent(key)}`)).json();
  const sendRes = await fetch(`http://127.0.0.1:${port}/api/send?key=${encodeURIComponent(key)}`, {
    method: 'POST', headers: { 'Content-Type': 'application/json' }, body: JSON.stringify({ text: 'hello' }),
  });
  const sendBody = await sendRes.json();

  // The served page carries the selected theme and its accent colour.
  expect(sessions.theme).toBe('cyberpunk');
  expect(html).toContain('data-theme="cyberpunk"');
  expect(html).toContain('--accent: #47e9ff');

  // Every theme renders without falling back.
  for (const theme of ['gaudy', 'light'] as const) {
    await page.evaluate((t) => window.electronAPI.saveSettings({
      theme: t,
      language: 'en',
      useOneDrive: false,
      phraseShortcutModifier: 'ctrl',
      launchShortcutModifier: 'ctrl+shift',
      openVsCodeShortcutModifier: 'ctrl+alt+shift',
    }), theme);
    const themeHtml = await (await fetch(`http://127.0.0.1:${port}/?key=${encodeURIComponent(key)}`)).text();
    expect(themeHtml).toContain(`data-theme="${theme}"`);
  }

  // No global "new session" composer: asking is only possible inside a session.
  expect(html).not.toContain('id="promptForm"');
  expect(html).not.toContain('new session');
  expect(sendRes.status).toBe(400);
  expect(sendBody.error).toMatch(/active session/i);
});

test('the mobile page renders and answers questions and permissions', async () => {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'pp-mobile-real-'));
  fs.writeFileSync(path.join(dir, 'settings.json'), JSON.stringify({ language: 'en', theme: 'dark', useOneDrive: false }));
  const fake = await startFakeOpenCode({
    flavor: 'v2',
    sessionID: 'm1',
    permissions: [{ id: 'per_m1', sessionID: 'm1', action: 'bash', resources: ['rm -rf build'], save: [] }],
    forms: [{
      id: 'que_m1',
      sessionID: 'm1',
      title: 'Storage',
      fields: [{
        key: 'db',
        type: 'string',
        title: 'Storage',
        description: 'Pick a database',
        options: [
          { value: 'pg', label: 'Postgres', description: 'Relational' },
          { value: 'mongo', label: 'Mongo', description: 'Document' },
        ],
        custom: true,
      }],
    }],
  });
  let app: TauriAppInstance | null = null;
  let browser: Awaited<ReturnType<typeof chromium.launch>> | null = null;
  try {
    schema(dir);
    sql(dir, `
      CREATE TABLE IF NOT EXISTS session_v2 (id TEXT PRIMARY KEY, slug TEXT, title TEXT, directory TEXT, parent_id TEXT,
        agent TEXT, model TEXT, time_created INTEGER, time_updated INTEGER, time_idle INTEGER, time_archived INTEGER);
      CREATE TABLE IF NOT EXISTS session_message (id TEXT PRIMARY KEY, session_id TEXT, type TEXT, data TEXT, time_created INTEGER, seq INTEGER);
    `);
    const now = Date.now();
    sql(dir, 'INSERT INTO session_v2 VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)', [
      'm1', 'm1', 'Mobile one', 'C:\\m1', null, 'build',
      JSON.stringify({ providerID: 'opencode', id: 'test-model' }),
      now - 2000, now, null, null,
    ]);
    sql(dir, 'INSERT INTO session_message VALUES (?, ?, ?, ?, ?, ?)', [
      'm1-user', 'm1', 'user', JSON.stringify({ text: 'Mobile one' }), now - 2000, 1,
    ]);
    sql(dir, 'INSERT INTO session_message VALUES (?, ?, ?, ?, ?, ?)', [
      'm1-assistant', 'm1', 'assistant', JSON.stringify({
        content: [{ type: 'text', text: 'Working on it.' }],
        model: { providerID: 'opencode', id: 'test-model' },
      }), now - 1000, 2,
    ]);

    app = await launchTauriApp(dir, {
      env: { PROMPT_PAD_OPENCODE_TEST_API: fake.url, PROMPT_PAD_DISABLE_SERVICE_START: '1' },
    });
    const { port, key } = await app.page.evaluate(() => window.electronAPI.startRemoteSessions());

    browser = await chromium.launch();
    const mobile = await browser.newPage({ viewport: { width: 420, height: 820 } });
    await mobile.goto(`http://127.0.0.1:${port}/?key=${encodeURIComponent(key)}`);

    const question = mobile.locator('.interaction.question');
    await expect(question).toBeVisible({ timeout: 10000 });
    await expect(question.locator('.q-text')).toHaveText('Pick a database');
    await question.locator('.q-opt input').first().check();
    await question.getByRole('button', { name: 'Answer' }).click();

    const permission = mobile.locator('.interaction.permission');
    await expect(permission).toBeVisible({ timeout: 10000 });
    await expect(permission.locator('.event-code')).toContainText('rm -rf build');
    await permission.getByRole('button', { name: 'Allow once' }).click();

    await expect.poll(() => fake.last('POST', '/api/session/m1/form/que_m1/reply')?.body).toEqual({ answer: { db: 'pg' } });
    await expect.poll(() => fake.last('POST', '/api/session/m1/permission/per_m1/reply')?.body).toEqual({ decision: 'once' });
  } finally {
    if (browser) await browser.close();
    if (app) await app.close();
    await fake.close();
    removeTestDir(dir);
  }
});
