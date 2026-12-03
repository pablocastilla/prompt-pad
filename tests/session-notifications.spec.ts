import { test as base, expect } from '@playwright/test';
import * as path from 'path';
import * as fs from 'fs';
import * as os from 'os';
import { removeTestDir } from './helpers';
import { execSql, initOpenCodeSchema, seedAntigravityStore, type SQLInputValue } from './sqliteHelper';
import { launchTauriApp, type TauriAppInstance } from './tauriApp';

interface Sandbox { app: TauriAppInstance; page: TauriAppInstance['page']; dir: string }

const test = base.extend<{ sandbox: Sandbox }>({
  sandbox: async ({}, use) => {
    const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'pp-notify-'));
    // Leave sessionNotificationEnabled omitted to verify default-enabled backwards compatibility,
    // and set useOneDrive: true to verify test mode never touches OneDrive.
    fs.writeFileSync(path.join(dir, 'settings.json'), JSON.stringify({
      language: 'en',
      theme: 'dark',
      useOneDrive: true,
    }));
    const app = await launchTauriApp(dir);
    try {
      await expect(app.page.locator('.editor-textarea')).toBeVisible();
      await app.page.waitForTimeout(1000);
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

function schemaV2(dir: string) {
  schema(dir);
  sql(dir, `
    ALTER TABLE session ADD COLUMN agent TEXT;
    CREATE TABLE session_v2 (id TEXT PRIMARY KEY, slug TEXT, title TEXT, directory TEXT, parent_id TEXT,
      agent TEXT, model TEXT, time_created INTEGER, time_updated INTEGER, time_idle INTEGER, time_archived INTEGER);
    CREATE TABLE session_message (id TEXT PRIMARY KEY, session_id TEXT, type TEXT, seq INTEGER,
      time_created INTEGER, time_updated INTEGER, data TEXT);
  `);
}

function seedOpenCodeV1(
  dir: string,
  id: string,
  options: { title?: string; parentId?: string | null; completed?: boolean; error?: boolean } = {},
) {
  const time = Date.now();
  sql(dir, 'INSERT INTO session (id, title, directory, parent_id, time_created, time_updated, time_archived) VALUES (?, ?, ?, ?, ?, ?, ?)', [
    id,
    options.title ?? `Project ${id}`,
    `C:\\projects\\${id}`,
    options.parentId ?? null,
    time - 1000,
    time,
    null,
  ]);
  sql(dir, 'INSERT INTO message VALUES (?, ?, ?, ?, ?)', [
    `${id}-user`,
    id,
    time - 1000,
    time - 1000,
    JSON.stringify({ role: 'user', time: { created: time - 1000 }, model: { providerID: 'opencode', modelID: 'test-model' } }),
  ]);
  sql(dir, 'INSERT INTO message VALUES (?, ?, ?, ?, ?)', [
    `${id}-assistant`,
    id,
    time,
    time,
    JSON.stringify({
      role: 'assistant',
      time: { created: time, ...(options.completed ? { completed: time } : {}) },
      modelID: 'test-model',
      providerID: 'opencode',
      finish: options.completed ? 'stop' : undefined,
      ...(options.error ? { error: { name: 'MessageAbortedError', data: { message: 'Cancelled by user' } } } : {}),
    }),
  ]);
}

function finishOpenCodeV1(dir: string, id: string, options: { error?: boolean } = {}) {
  const completed = Date.now();
  sql(dir, 'UPDATE message SET data = ?, time_updated = ? WHERE id = ?', [
    JSON.stringify({
      role: 'assistant',
      time: { created: completed - 1000, completed },
      modelID: 'test-model',
      providerID: 'opencode',
      finish: 'stop',
      ...(options.error ? { error: { name: 'MessageAbortedError', data: { message: 'Cancelled by user' } } } : {}),
    }),
    completed,
    `${id}-assistant`,
  ]);
}

function seedOpenCodeV2(
  dir: string,
  id: string,
  options: { title?: string; parentId?: string | null; agent?: string | null } = {},
) {
  const now = Date.now();
  sql(dir, 'INSERT INTO session_v2 VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)', [
    id,
    id,
    options.title ?? `V2 ${id}`,
    `C:\\projects\\${id}`,
    options.parentId ?? null,
    options.agent ?? null,
    JSON.stringify({ id: 'test-model', providerID: 'opencode' }),
    now - 10_000,
    now,
    null,
    null,
  ]);
  sql(dir, 'INSERT INTO session_message VALUES (?, ?, ?, ?, ?, ?, ?)', [
    `${id}-msg-1`,
    id,
    'user',
    1,
    now - 9_000,
    now - 9_000,
    JSON.stringify({ text: 'Run task', time: { created: now - 9_000 } }),
  ]);
  sql(dir, 'INSERT INTO session_message VALUES (?, ?, ?, ?, ?, ?, ?)', [
    `${id}-msg-2`,
    id,
    'assistant',
    2,
    now - 5_000,
    now - 5_000,
    JSON.stringify({ content: [{ type: 'text', text: 'Working on it…' }] }),
  ]);
}

function finishOpenCodeV2(dir: string, id: string, outcome: 'succeeded' | 'interrupted' = 'succeeded') {
  const now = Date.now();
  sql(dir, 'INSERT INTO session_message VALUES (?, ?, ?, ?, ?, ?, ?)', [
    `${id}-msg-3`,
    id,
    'idle',
    3,
    now,
    now,
    JSON.stringify({ time: { created: now }, outcome }),
  ]);
  sql(dir, 'UPDATE session_v2 SET time_updated = ?, time_idle = ? WHERE id = ?', [now, now, id]);
}

const getDesktopNotifications = (page: TauriAppInstance['page']) =>
  page.evaluate(() => window.__PROMPT_PAD_TEST__?.getDesktopNotifications?.() ?? []);

test('main OpenCode chat finishing shows an on-screen notification and opens the session on click', async ({ sandbox }) => {
  const { page, dir } = sandbox;
  schema(dir);
  seedOpenCodeV1(dir, 'main-1', { title: 'Refactor auth module' });
  await page.waitForTimeout(4000); // Let background poller observe working state while on Editor tab.

  finishOpenCodeV1(dir, 'main-1');

  const toast = page.locator('.session-toast[data-notification-session-id="main-1"]');
  await expect(toast).toBeVisible({ timeout: 12000 });
  await expect(toast).toHaveAttribute('data-notification-status', 'completed');
  await expect(toast).toContainText('OpenCode');
  await expect(toast).toContainText('Chat finished');
  await expect(toast).toContainText('Refactor auth module');

  await expect.poll(() => getDesktopNotifications(page), { timeout: 6000 }).toEqual([
    expect.objectContaining({
      sessionId: 'main-1',
      source: 'opencode',
      status: 'completed',
      body: 'Refactor auth module',
    }),
  ]);

  // Clicking the notification opens the Sessions board and highlights the column.
  await toast.click();
  await expect(page.locator('.sessions-panel')).toBeVisible();
  await expect(page.locator('.session-column[data-session-id="main-1"]')).toHaveClass(/session-column-focus/);
  await expect(toast).toHaveCount(0);
});

test('main OpenCode chat error shows an error notification and dismiss button closes it', async ({ sandbox }) => {
  const { page, dir } = sandbox;
  schema(dir);
  seedOpenCodeV1(dir, 'main-err', { title: 'Deploy staging' });
  await page.waitForTimeout(4000);

  finishOpenCodeV1(dir, 'main-err', { error: true });

  const toast = page.locator('.session-toast[data-notification-session-id="main-err"]');
  await expect(toast).toBeVisible({ timeout: 12000 });
  await expect(toast).toHaveClass(/session-toast-error/);
  await expect(toast).toContainText('Chat ended with error');
  await expect(toast).toContainText('Deploy staging');

  await toast.locator('.session-toast-close').click();
  await expect(toast).toHaveCount(0);
  // Editor should still be visible (close button does not switch tabs).
  await expect(page.locator('.editor-textarea')).toBeVisible();
});

test('subagent chats finishing do NOT trigger on-screen notifications in OpenCode v1 or v2', async ({ sandbox }) => {
  const { page, dir } = sandbox;
  schemaV2(dir);
  seedOpenCodeV1(dir, 'v1-parent', { title: 'V1 Parent Chat' });
  seedOpenCodeV1(dir, 'v1-sub', { title: 'V1 Subagent Task', parentId: 'v1-parent' });
  seedOpenCodeV2(dir, 'v2-parent', { title: 'V2 Parent Chat', agent: 'build' });
  seedOpenCodeV2(dir, 'v2-sub', { title: 'V2 Subagent Task', parentId: 'v2-parent', agent: 'pr-critic' });

  await page.waitForTimeout(4000); // Observe all 4 working.

  // Finish ONLY the subagents first.
  finishOpenCodeV1(dir, 'v1-sub');
  finishOpenCodeV2(dir, 'v2-sub', 'succeeded');
  await page.waitForTimeout(5000);

  expect(await page.locator('.session-toast').count()).toBe(0);
  expect(await getDesktopNotifications(page)).toHaveLength(0);

  // Now finish a main chat -> notification MUST appear, and only for the main chat.
  finishOpenCodeV2(dir, 'v2-parent', 'succeeded');
  const toast = page.locator('.session-toast[data-notification-session-id="v2-parent"]');
  await expect(toast).toBeVisible({ timeout: 12000 });
  await expect(toast).toContainText('V2 Parent Chat');
  expect(await page.locator('.session-toast').count()).toBe(1);
  expect(await getDesktopNotifications(page)).toHaveLength(1);
});

test('Antigravity main chat notifies on finish while Antigravity subagent stays silent', async ({ sandbox }) => {
  const { page, dir } = sandbox;
  seedAntigravityStore(dir, [
    { id: 'agy-main', title: 'Audit endpoints', ageMinutes: 0, marked: true, status: 'CASCADE_RUN_STATUS_RUNNING' },
    { id: 'agy-child', title: 'Subagent research', ageMinutes: 0, parent: 'agy-main', agent: 'research', status: 'CASCADE_RUN_STATUS_RUNNING' },
  ]);
  await page.waitForTimeout(4000);

  // Backdate both past the 90s activity grace and flip status to IDLE so both finish.
  const past = new Date(Date.now() - 3 * 60_000);
  const stamp = past.toISOString().replace('T', ' ').replace(/(\.\d{3})Z/, '$1000+00:00');
  execSql(
    path.join(dir, 'conversation_summaries.db'),
    "UPDATE conversation_summaries SET status = 'CASCADE_RUN_STATUS_IDLE', not_fully_idle = 0, last_modified_time = ?",
    [stamp],
  );
  for (const id of ['agy-main', 'agy-child']) {
    fs.utimesSync(path.join(dir, 'conversations', `${id}.db`), past, past);
  }

  const toast = page.locator('.session-toast[data-notification-session-id="agy-main"]');
  await expect(toast).toBeVisible({ timeout: 12000 });
  await expect(toast).toContainText('Antigravity');
  await expect(toast).toContainText('Audit endpoints');
  await expect(page.locator('.session-toast[data-notification-session-id="agy-child"]')).toHaveCount(0);

  const desktop = await getDesktopNotifications(page);
  expect(desktop).toHaveLength(1);
  expect(desktop[0].sessionId).toBe('agy-main');
});

test('Claude Code and Codex main chats notify on finish while Codex subagent stays silent', async ({ sandbox }) => {
  const { page, dir } = sandbox;
  const iso = (offsetMs: number) => new Date(Date.now() + offsetMs).toISOString();

  // Seed Claude Code working session (ends in tool_use)
  const claudeDir = path.join(dir, 'claude-projects', '-proj');
  fs.mkdirSync(claudeDir, { recursive: true });
  const claudeFile = path.join(claudeDir, 'claude-main.jsonl');
  const claudeWorking = [
    { type: 'user', uuid: 'u1', timestamp: iso(-10_000), sessionId: 'claude-main', cwd: 'C:\\proj', message: { role: 'user', content: 'Fix login flow' } },
    { type: 'assistant', uuid: 'a1', timestamp: iso(-5_000), sessionId: 'claude-main', cwd: 'C:\\proj', message: { role: 'assistant', model: 'claude-sonnet-5-5', stop_reason: 'tool_use', content: [{ type: 'tool_use', id: 't1', name: 'Bash', input: { command: 'npm test' } }] } },
  ];
  fs.writeFileSync(claudeFile, claudeWorking.map(l => JSON.stringify(l)).join('\n') + '\n', 'utf8');

  // Seed Codex main session (working) and Codex subagent session (working)
  const codexDay = path.join(dir, 'codex-sessions', '2026', '12', '03');
  fs.mkdirSync(codexDay, { recursive: true });
  const codexMainFile = path.join(codexDay, 'rollout-codex-main.jsonl');
  const codexSubFile = path.join(codexDay, 'rollout-codex-sub.jsonl');

  const codexMainWorking = [
    { timestamp: iso(-12_000), type: 'session_meta', payload: { id: 'codex-main', timestamp: iso(-12_000), cwd: 'C:\\work' } },
    { timestamp: iso(-10_000), type: 'response_item', payload: { type: 'message', role: 'user', content: [{ type: 'input_text', text: 'Migrate API routes' }] } },
    { timestamp: iso(-4_000), type: 'response_item', payload: { type: 'function_call', name: 'shell', call_id: 'c1', arguments: '{"command":["npm","test"]}' } },
  ];
  const codexSubWorking = [
    { timestamp: iso(-12_000), type: 'session_meta', payload: { id: 'codex-sub', timestamp: iso(-12_000), cwd: 'C:\\work', source: { subagent: { thread_spawn: { parent_thread_id: 'codex-main' } } } } },
    { timestamp: iso(-10_000), type: 'response_item', payload: { type: 'message', role: 'user', content: [{ type: 'input_text', text: 'Subagent check' }] } },
    { timestamp: iso(-4_000), type: 'response_item', payload: { type: 'function_call', name: 'shell', call_id: 'c2', arguments: '{"command":["git","diff"]}' } },
  ];
  fs.writeFileSync(codexMainFile, codexMainWorking.map(l => JSON.stringify(l)).join('\n') + '\n', 'utf8');
  fs.writeFileSync(codexSubFile, codexSubWorking.map(l => JSON.stringify(l)).join('\n') + '\n', 'utf8');

  await page.waitForTimeout(4000); // Observe working states.

  // Finish Claude Code, Codex main, and Codex subagent (changing last_event_id / turnId!).
  fs.appendFileSync(claudeFile, [
    { type: 'user', uuid: 'u2', timestamp: iso(-2_000), sessionId: 'claude-main', cwd: 'C:\\proj', message: { role: 'user', content: [{ type: 'tool_result', tool_use_id: 't1', content: 'ok', is_error: false }] } },
    { type: 'assistant', uuid: 'a2', timestamp: iso(-1_000), sessionId: 'claude-main', cwd: 'C:\\proj', message: { role: 'assistant', model: 'claude-sonnet-5-5', stop_reason: 'end_turn', content: [{ type: 'text', text: 'Done!' }] } },
  ].map(l => JSON.stringify(l)).join('\n') + '\n', 'utf8');

  fs.appendFileSync(codexMainFile, [
    { timestamp: iso(-2_000), type: 'response_item', payload: { type: 'function_call_output', call_id: 'c1', output: 'ok' } },
    { timestamp: iso(-1_500), type: 'response_item', payload: { type: 'message', role: 'assistant', content: [{ type: 'output_text', text: 'Migrated.' }] } },
    { timestamp: iso(-1_000), type: 'event_msg', payload: { type: 'task_complete' } },
  ].map(l => JSON.stringify(l)).join('\n') + '\n', 'utf8');

  fs.appendFileSync(codexSubFile, [
    { timestamp: iso(-2_000), type: 'response_item', payload: { type: 'function_call_output', call_id: 'c2', output: 'ok' } },
    { timestamp: iso(-1_500), type: 'response_item', payload: { type: 'message', role: 'assistant', content: [{ type: 'output_text', text: 'Checked.' }] } },
    { timestamp: iso(-1_000), type: 'event_msg', payload: { type: 'task_complete' } },
  ].map(l => JSON.stringify(l)).join('\n') + '\n', 'utf8');

  await expect(page.locator('.session-toast[data-notification-session-id="claude-main"]')).toBeVisible({ timeout: 12000 });
  await expect(page.locator('.session-toast[data-notification-session-id="codex-main"]')).toBeVisible({ timeout: 12000 });
  await expect(page.locator('.session-toast[data-notification-session-id="codex-sub"]')).toHaveCount(0);

  const desktop = await getDesktopNotifications(page);
  const notifiedIds = desktop.map(n => n.sessionId);
  expect(notifiedIds).toContain('claude-main');
  expect(notifiedIds).toContain('codex-main');
  expect(notifiedIds).not.toContain('codex-sub');
});

test('already-finished sessions stay silent and settings/sessions toggles control notifications', async ({ sandbox }) => {
  const { page, dir } = sandbox;
  schema(dir);
  seedOpenCodeV1(dir, 'already-done', { title: 'Already finished', completed: true });
  await page.waitForTimeout(5000);
  expect(await page.locator('.session-toast').count()).toBe(0);
  expect(await getDesktopNotifications(page)).toHaveLength(0);

  // Toggle off from Settings and verify persistence + suppression.
  await page.locator('[data-tour-id="settings"]').click();
  const settingsToggle = page
    .locator('.settings-section')
    .filter({ hasText: /Show an on-screen notification/i })
    .locator('input[type="checkbox"]');
  await expect(settingsToggle).toBeChecked();
  await settingsToggle.uncheck();
  await expect.poll(() => page.evaluate(async () => (await window.electronAPI.loadSettings()).sessionNotificationEnabled)).toBe(false);

  seedOpenCodeV1(dir, 'muted-main', { title: 'Muted main chat' });
  await page.waitForTimeout(4000);
  finishOpenCodeV1(dir, 'muted-main');
  await page.waitForTimeout(5000);
  expect(await page.locator('.session-toast').count()).toBe(0);
  expect(await getDesktopNotifications(page)).toHaveLength(0);

  // Re-enable from the Sessions panel toggle and verify Spanish copy on completion.
  await page.locator('[data-tour-id="sessions"]').click();
  const boardToggle = page.locator('.sessions-notify input[type="checkbox"]');
  await expect(boardToggle).not.toBeChecked();
  await boardToggle.check();
  await expect.poll(() => page.evaluate(async () => (await window.electronAPI.loadSettings()).sessionNotificationEnabled)).toBe(true);

  await page.locator('[data-tour-id="settings"]').click();
  await page.locator('.settings-panel select').first().selectOption('es');

  seedOpenCodeV1(dir, 'es-main', { title: 'Prueba en español' });
  await page.waitForTimeout(4000);
  finishOpenCodeV1(dir, 'es-main');

  const esToast = page.locator('.session-toast[data-notification-session-id="es-main"]');
  await expect(esToast).toBeVisible({ timeout: 12000 });
  await expect(esToast).toContainText('Chat finalizado');
  await expect(esToast).toContainText('Prueba en español');
});

test('gaudy theme keeps subagents silent for both screen and gaudy toasts while notifying main chats', async () => {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'pp-notify-gaudy-'));
  fs.writeFileSync(path.join(dir, 'settings.json'), JSON.stringify({
    language: 'en',
    theme: 'gaudy',
    useOneDrive: false,
  }));
  const app = await launchTauriApp(dir);
  try {
    const { page } = app;
    await expect(page.locator('.editor-textarea')).toBeVisible();
    await expect(page.locator('html')).toHaveAttribute('data-theme', 'gaudy');

    schema(dir);
    seedOpenCodeV1(dir, 'gaudy-main', { title: 'Main Gaudy Chat' });
    seedOpenCodeV1(dir, 'gaudy-sub', { title: 'Sub Gaudy Chat', parentId: 'gaudy-main' });

    await page.locator('[data-tour-id="sessions"]').click();
    await expect(page.locator('.sessions-panel')).toBeVisible();
    await page.waitForTimeout(4000);

    // Subagent finishes -> neither .session-toast nor .gaudy-toast fires.
    finishOpenCodeV1(dir, 'gaudy-sub');
    await page.waitForTimeout(5000);
    expect(await page.locator('.session-toast').count()).toBe(0);
    expect(await page.locator('.gaudy-toast').count()).toBe(0);

    // Main session finishes -> both .session-toast and .gaudy-toast appear cleanly.
    finishOpenCodeV1(dir, 'gaudy-main');
    await expect(page.locator('.session-toast[data-notification-session-id="gaudy-main"]')).toBeVisible({ timeout: 12000 });
    await expect(page.locator('.gaudy-toast').filter({ hasText: 'CONFETTI' })).toHaveCount(1);
  } finally {
    await app.close().catch(() => {});
    removeTestDir(dir);
  }
});
