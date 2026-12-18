import { test as base, expect } from '@playwright/test';
import * as path from 'path';
import * as fs from 'fs';
import * as os from 'os';
import { removeTestDir } from './helpers';
import { execSql, initOpenCodeSchema, type SQLInputValue } from './sqliteHelper';
import { launchTauriApp, type TauriAppInstance } from './tauriApp';

/**
 * OpenCode 2.3 moved assistant parts out of `session_message.data.content`
 * into the normalized `session_part` table (leaving `content: []` on the
 * message row). The board and mobile API must read both without ever mutating
 * the database or touching OneDrive.
 */
const test = base.extend<{ sandbox: { app: TauriAppInstance; page: TauriAppInstance['page']; dir: string } }>({
  sandbox: async ({}, use) => {
    const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'pp-oc-parts-'));
    fs.writeFileSync(path.join(dir, 'settings.json'), JSON.stringify({ language: 'en', theme: 'dark', useOneDrive: true }));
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

function schemaV2(dir: string) {
  initOpenCodeSchema(path.join(dir, 'opencode.db'));
  sql(dir, `
    ALTER TABLE session ADD COLUMN agent TEXT;
    CREATE TABLE session_v2 (id TEXT PRIMARY KEY, slug TEXT, title TEXT, directory TEXT, parent_id TEXT,
      agent TEXT, model TEXT, time_created INTEGER, time_updated INTEGER, time_idle INTEGER, time_archived INTEGER);
    CREATE TABLE session_message (id TEXT PRIMARY KEY, session_id TEXT, type TEXT, seq INTEGER,
      time_created INTEGER, time_updated INTEGER, data TEXT);
    CREATE TABLE session_part (message_id TEXT NOT NULL, session_id TEXT, ordinal INTEGER NOT NULL,
      type TEXT NOT NULL, call_id TEXT, time_created INTEGER, time_updated INTEGER, data TEXT NOT NULL,
      PRIMARY KEY (message_id, ordinal));
  `);
}

function seedSession(dir: string, id: string, options: {
  title?: string; parent?: string | null; agent?: string | null;
  created?: number; updated?: number; idle?: number | null;
} = {}) {
  const created = options.created ?? Date.now() - 20_000;
  const updated = options.updated ?? Date.now();
  sql(dir, 'INSERT INTO session_v2 VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)', [
    id, id, options.title ?? `Session ${id}`, `C:\\work\\${id}`, options.parent ?? null,
    options.agent ?? null, JSON.stringify({ id: 'externalized-model', providerID: 'opencode-go' }),
    created, updated, options.idle ?? null, null,
  ]);
}

function seedMessage(dir: string, sessionId: string, seq: number, type: string, data: Record<string, unknown>, time = Date.now()) {
  sql(dir, 'INSERT INTO session_message VALUES (?, ?, ?, ?, ?, ?, ?)', [
    `${sessionId}-msg-${seq}`, sessionId, type, seq, time, time, JSON.stringify(data),
  ]);
}

function seedPart(dir: string, messageId: string, sessionId: string, ordinal: number, type: string, data: Record<string, unknown>, time = Date.now(), callId: string | null = null) {
  sql(dir, 'INSERT INTO session_part VALUES (?, ?, ?, ?, ?, ?, ?, ?)', [
    messageId, sessionId, ordinal, type, callId, time, time, JSON.stringify(data),
  ]);
}

async function open(page: TauriAppInstance['page']) {
  await page.locator('[data-tour-id="sessions"]').click();
  await expect(page.locator('.sessions-panel')).toBeVisible();
  await expect(page.getByRole('button', { name: 'Refresh', exact: true })).toBeEnabled();
}

const column = (page: TauriAppInstance['page'], id: string) => page.locator(`[data-session-id="${id}"]`);

test('externalized session_part text and tools render on the board and mobile API without touching OneDrive', async ({ sandbox }) => {
  const { page, dir } = sandbox;
  schemaV2(dir);
  const now = Date.now();
  seedSession(dir, 'ses-ext', { title: 'Externalized parts session', agent: 'build', created: now - 20_000, updated: now - 2_000 });
  seedMessage(dir, 'ses-ext', 1, 'user', { text: 'Run the checks', time: { created: now - 19_000 } }, now - 19_000);
  seedMessage(dir, 'ses-ext', 2, 'assistant', {
    agent: 'build', model: { id: 'externalized-model', providerID: 'opencode-go' }, content: [],
  }, now - 10_000);
  seedPart(dir, 'ses-ext-msg-2', 'ses-ext', 0, 'reasoning', { type: 'reasoning', text: 'HIDDEN REASONING' }, now - 9_000);
  seedPart(dir, 'ses-ext-msg-2', 'ses-ext', 1, 'text', { type: 'text', text: '**All checks passed**' }, now - 8_000);
  seedPart(dir, 'ses-ext-msg-2', 'ses-ext', 2, 'tool', {
    type: 'tool', name: 'shell',
    state: {
      status: 'completed', title: 'Run test suite',
      input: { command: 'cargo test --all' },
      content: [{ type: 'text', text: '12 passed' }],
    },
  }, now - 7_000, 'call_1');
  seedPart(dir, 'ses-ext-msg-2', 'ses-ext', 3, 'text', { type: 'text', text: 'Second text part' }, now - 6_000);

  await open(page);
  const col = column(page, 'ses-ext');
  await expect(col).toHaveAttribute('data-status', 'working');
  await expect(col).toContainText('Externalized parts session');
  await expect(col).toContainText('opencode-go/externalized-model');
  await expect(col).toContainText('Run the checks');
  await expect(col.locator('.session-event-text strong')).toContainText('All checks passed');
  await expect(col).toContainText('Second text part');
  await expect(col).toContainText('Run test suite');
  await expect(col.locator('.session-event-command')).toHaveText('cargo test --all');
  await expect(col.locator('.session-event-output')).toHaveText('12 passed');
  await expect(col).not.toContainText('HIDDEN REASONING');

  // The phone sees the same externalized activity as plain fields.
  const { port, key } = await page.evaluate(() => window.electronAPI.startRemoteSessions());
  const api = await fetch(`http://127.0.0.1:${port}/api/sessions?key=${encodeURIComponent(key)}`).then(r => r.json());
  const session = api.sessions.find((s: { id: string }) => s.id === 'ses-ext');
  expect(session.status).toBe('working');
  const text = session.activity.find((a: { type: string; text?: string }) => a.type === 'text' && a.text?.includes('All checks passed'));
  expect(text.html).toContain('<strong>All checks passed</strong>');
  expect(session.activity.some((a: { text?: string }) => a.text?.includes('HIDDEN REASONING'))).toBe(false);
  const tool = session.activity.find((a: { type: string }) => a.type === 'tool');
  expect(tool.input).toBe('cargo test --all');
  expect(tool.output).toBe('12 passed');
  expect(tool.status).toBe('completed');

  // Test mode keeps OneDrive enabled in settings but never creates a sync tree.
  const settings = await page.evaluate(() => window.electronAPI.loadSettings());
  expect(settings.useOneDrive).toBe(true);
  expect(fs.existsSync(path.join(dir, 'Apps'))).toBe(false);
});

test('live session_part updates stream onto the board and idle markers finish the column', async ({ sandbox }) => {
  const { page, dir } = sandbox;
  schemaV2(dir);
  const now = Date.now();
  seedSession(dir, 'ses-live', { title: 'Live parts session', created: now - 20_000, updated: now });
  seedMessage(dir, 'ses-live', 1, 'user', { text: 'Start streaming', time: { created: now - 19_000 } }, now - 19_000);
  seedMessage(dir, 'ses-live', 2, 'assistant', { content: [] }, now - 10_000);
  seedPart(dir, 'ses-live-msg-2', 'ses-live', 0, 'text', { type: 'text', text: 'First streamed step' }, now - 9_000);

  await open(page);
  const col = column(page, 'ses-live');
  await expect(col).toHaveAttribute('data-status', 'working');
  await expect(col).toContainText('First streamed step');

  const later = Date.now();
  sql(dir, 'UPDATE session_part SET data = ?, time_updated = ? WHERE message_id = ? AND ordinal = 0',
    [JSON.stringify({ type: 'text', text: 'Streamed part update' }), later, 'ses-live-msg-2']);
  seedPart(dir, 'ses-live-msg-2', 'ses-live', 1, 'tool', {
    type: 'tool', name: 'shell', state: { status: 'running', input: { command: 'npm test' }, title: 'Running tests' },
  }, later + 1);
  sql(dir, 'UPDATE session_v2 SET time_updated = ? WHERE id = ?', [later + 1, 'ses-live']);
  await expect(col).toContainText('Streamed part update', { timeout: 8000 });
  await expect(col).toContainText('npm test', { timeout: 8000 });
  await expect(col.locator('.session-event-command')).toHaveText('npm test');

  const finished = Date.now();
  seedMessage(dir, 'ses-live', 3, 'idle', { time: { created: finished }, outcome: 'succeeded' }, finished);
  sql(dir, 'UPDATE session_v2 SET time_updated = ?, time_idle = ? WHERE id = ?', [finished, finished, 'ses-live']);
  await expect(col).toHaveAttribute('data-status', 'completed', { timeout: 8000 });
  await expect(col).toContainText('Closes in 30 min');
});

test('externalized subagent parts keep child links, dedupe write-backs and show child tools', async ({ sandbox }) => {
  const { page, dir } = sandbox;
  schemaV2(dir);
  const now = Date.now();
  seedSession(dir, 'ses-parent', { title: 'Parent with externalized subagent', agent: 'build', created: now - 20_000, updated: now });
  seedSession(dir, 'ses-child', { title: 'Critique PR 99', parent: 'ses-parent', agent: 'pr-critic', created: now - 15_000, updated: now - 2_000 });
  seedMessage(dir, 'ses-parent', 1, 'user', { text: 'Launch reviewer', time: { created: now - 19_000 } }, now - 19_000);
  seedMessage(dir, 'ses-parent', 2, 'assistant', { agent: 'build', content: [] }, now - 10_000);
  seedPart(dir, 'ses-parent-msg-2', 'ses-parent', 0, 'tool', {
    type: 'tool', name: 'subagent',
    state: {
      status: 'completed', title: 'Critique PR 99',
      input: { agent: 'pr-critic', description: 'Critique PR 99', prompt: 'SECRET INSTRUCTIONS' },
      metadata: { sessionID: 'ses-child' },
      content: [{ type: 'text', text: '<subagent sessionID="ses-child">Verdict: BLOCK</subagent>' }],
    },
  }, now - 9_000, 'call_sub');
  seedMessage(dir, 'ses-parent', 3, 'synthetic', {
    metadata: { source: 'subagent', childID: 'ses-child', agent: 'pr-critic' },
    text: '<subagent sessionID="ses-child">Verdict: BLOCK</subagent>',
    time: { created: now - 8_000 },
  }, now - 8_000);

  seedMessage(dir, 'ses-child', 1, 'user', { text: 'Review the PR', time: { created: now - 14_000 } }, now - 14_000);
  seedMessage(dir, 'ses-child', 2, 'assistant', { agent: 'pr-critic', content: [] }, now - 5_000);
  seedPart(dir, 'ses-child-msg-2', 'ses-child', 0, 'reasoning', { type: 'reasoning', text: 'CHILD HIDDEN REASONING' }, now - 4_000);
  seedPart(dir, 'ses-child-msg-2', 'ses-child', 1, 'tool', {
    type: 'tool', name: 'shell',
    state: {
      status: 'completed', input: { command: 'gh pr diff 99' },
      content: [{ type: 'text', text: 'diff --git a/app.py b/app.py' }],
    },
  }, now - 3_000, 'call_diff');
  seedPart(dir, 'ses-child-msg-2', 'ses-child', 2, 'text', { type: 'text', text: 'Child analysis text' }, now - 2_000);

  await open(page);
  const parent = column(page, 'ses-parent');
  await expect(parent).toContainText('Launch reviewer');
  await expect(parent).toContainText('pr-critic \u00b7 Critique PR 99');
  await expect(parent).toContainText('Verdict: BLOCK');
  await expect(parent).not.toContainText('SECRET INSTRUCTIONS');
  await expect(parent.locator('.session-event-output')).toHaveCount(1);
  await expect(parent.locator('.session-subagent-link')).toHaveAttribute('data-child-session', 'ses-child');

  const child = column(page, 'ses-child');
  await expect(child).toContainText('Review the PR');
  await expect(child).toContainText('Sub-session');
  await expect(child).toContainText('pr-critic');
  await expect(child).toContainText('Child analysis text');
  await expect(child.locator('.session-event-command')).toHaveText('gh pr diff 99');
  await expect(child.locator('.session-event-output')).toContainText('diff --git a/app.py b/app.py');
  await expect(child).not.toContainText('CHILD HIDDEN REASONING');

  await parent.locator('.session-subagent-link').click();
  await expect(child).toHaveClass(/session-column-focus/);
});
