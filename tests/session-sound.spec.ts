import { test as base, expect } from '@playwright/test';
import * as path from 'path';
import * as fs from 'fs';
import * as os from 'os';
import { removeTestDir } from './helpers';
import { execSql, initOpenCodeSchema, type SQLInputValue } from './sqliteHelper';
import { launchTauriApp, type TauriAppInstance } from './tauriApp';

interface Sandbox { app: TauriAppInstance; page: TauriAppInstance['page']; dir: string }

const test = base.extend<{ sandbox: Sandbox }>({
  sandbox: async ({}, use) => {
    const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'pp-sound-'));
    fs.writeFileSync(path.join(dir, 'settings.json'), JSON.stringify({ language: 'en', theme: 'dark', useOneDrive: true, sessionSoundEnabled: true }));
    const app = await launchTauriApp(dir);
    try {
      await expect(app.page.locator('.editor-textarea')).toBeVisible();
      await app.page.waitForTimeout(1000); // Let the initial settings load settle before tests mutate them.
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

function seed(dir: string, id: string, options: { completed?: boolean; error?: boolean; finish?: string } = {}) {
  const time = Date.now();
  sql(dir, 'INSERT INTO session VALUES (?, ?, ?, ?, ?, ?, ?)',
    [id, `Project ${id}`, `C:\\projects\\${id}`, null, time - 1000, time, null]);
  sql(dir, 'INSERT INTO message VALUES (?, ?, ?, ?, ?)', [id + '-user', id, time - 1000, time - 1000,
    JSON.stringify({ role: 'user', time: { created: time - 1000 }, model: { providerID: 'opencode', modelID: 'test-model' } })]);
  sql(dir, 'INSERT INTO message VALUES (?, ?, ?, ?, ?)', [id + '-assistant', id, time, time, JSON.stringify({
    role: 'assistant', time: { created: time, ...(options.completed ? { completed: time } : {}) },
    modelID: 'test-model', providerID: 'opencode', finish: options.finish,
    ...(options.error ? { error: { name: 'MessageAbortedError', data: { message: 'Cancelled by user' } } } : {}),
  })]);
}

function finish(dir: string, id: string, options: { error?: boolean } = {}) {
  const completed = Date.now();
  sql(dir, 'UPDATE message SET data = ?, time_updated = ? WHERE id = ?', [JSON.stringify({
    role: 'assistant', time: { created: completed - 1000, completed }, modelID: 'test-model', providerID: 'opencode', finish: 'stop',
    ...(options.error ? { error: { name: 'MessageAbortedError', data: { message: 'Cancelled by user' } } } : {}),
  }), completed, id + '-assistant']);
}

/** Replace AudioContext with a recorder so tests can count chime notes without real sound. */
async function installSoundSpy(page: TauriAppInstance['page']) {
  await page.evaluate(() => {
    (window as unknown as { __soundStarts: number }).__soundStarts = 0;
    (window as unknown as { __soundFreqs: number[] }).__soundFreqs = [];
    class FakeParam {
      value = 0;
      setValueAtTime() { return this; }
      linearRampToValueAtTime() { return this; }
      exponentialRampToValueAtTime() { return this; }
    }
    class FakeNode { connect() { return this; } }
    class FakeGain extends FakeNode { gain = new FakeParam(); }
    class FakeOscillator extends FakeNode {
      type = 'sine';
      frequency = new FakeParam();
      start() {
        (window as unknown as { __soundStarts: number }).__soundStarts += 1;
        (window as unknown as { __soundFreqs: number[] }).__soundFreqs.push(this.frequency.value);
      }
      stop() {}
    }
    class FakeAudioContext {
      state = 'running';
      currentTime = 0;
      destination = new FakeNode();
      createGain() { return new FakeGain(); }
      createOscillator() { return new FakeOscillator(); }
      resume() { return Promise.resolve(); }
    }
    Object.defineProperty(window, 'AudioContext', { value: FakeAudioContext, configurable: true, writable: true });
  });
}

const soundStarts = (page: TauriAppInstance['page']) => page.evaluate(() => (window as unknown as { __soundStarts: number }).__soundStarts);
const soundFreqs = (page: TauriAppInstance['page']) => page.evaluate(() => (window as unknown as { __soundFreqs: number[] }).__soundFreqs);

/** Make the agent ask a question by adding an open `question` tool call to the latest assistant message. */
function askQuestion(dir: string, id: string, suffix = '') {
  sql(dir, 'INSERT INTO part VALUES (?, ?, ?, ?, ?, ?)', [`${id}-question${suffix}`, `${id}-assistant`, id, Date.now(), Date.now(),
    JSON.stringify({ type: 'tool', tool: 'question', state: {
      status: 'running', title: 'Which option?', input: { questions: [{ header: 'Scope', question: 'Which option should I use?' }] },
    } })]);
}

function answerQuestion(dir: string, id: string, suffix = '') {
  sql(dir, 'UPDATE part SET data = ? WHERE id = ?', [JSON.stringify({
    type: 'tool', tool: 'question', state: { status: 'completed', title: 'Which option?', input: { questions: [{ header: 'Scope' }] }, output: 'Keep it' },
  }), `${id}-question${suffix}`]);
}

test('plays a soft chime when an observed session finishes', async ({ sandbox }) => {
  const { page, dir } = sandbox;
  await installSoundSpy(page);
  schema(dir);
  seed(dir, 'live');
  await page.waitForTimeout(4000); // Let the background poll observe the working turn.
  finish(dir, 'live');
  await expect.poll(() => soundFreqs(page), { timeout: 12000 }).toContain(659.25);
});

test('plays a chime when a session errors or is interrupted', async ({ sandbox }) => {
  const { page, dir } = sandbox;
  await installSoundSpy(page);
  schema(dir);
  seed(dir, 'boom');
  await page.waitForTimeout(4000);
  finish(dir, 'boom', { error: true });
  await expect.poll(() => soundFreqs(page), { timeout: 12000 }).toContain(659.25);
});

test('plays a distinct chime when the agent asks a question', async ({ sandbox }) => {
  const { page, dir } = sandbox;
  await installSoundSpy(page);
  schema(dir);
  seed(dir, 'ask');
  await page.waitForTimeout(4000); // Let the poll observe the working turn first.
  askQuestion(dir, 'ask');
  await expect.poll(() => soundFreqs(page), { timeout: 12000 }).toContain(523.25);
  answerQuestion(dir, 'ask');
  await page.waitForTimeout(5000);
  expect((await soundFreqs(page)).filter(f => f === 523.25)).toHaveLength(1);
});

test('plays the chime when a tool waits for approval', async ({ sandbox }) => {
  const { page, dir } = sandbox;
  await installSoundSpy(page);
  schema(dir);
  seed(dir, 'perm');
  await page.waitForTimeout(4000); // Let the poll observe the working turn first.
  sql(dir, 'INSERT INTO part VALUES (?, ?, ?, ?, ?, ?)', ['perm-tool', 'perm-assistant', 'perm', Date.now(), Date.now(),
    JSON.stringify({ type: 'tool', tool: 'bash', state: { status: 'pending', input: { command: 'rm -rf build' } } })]);
  await expect.poll(() => soundFreqs(page), { timeout: 15000 }).toContain(523.25);
});

test('stays silent for sessions already finished before startup', async ({ sandbox }) => {
  const { page, dir } = sandbox;
  await installSoundSpy(page);
  schema(dir);
  seed(dir, 'old', { completed: true, finish: 'stop' });
  await page.waitForTimeout(7000);
  expect(await soundStarts(page)).toBe(0);
});

test('the sessions board hosts the sound toggle and it controls the chime', async ({ sandbox }) => {
  const { page, dir } = sandbox;
  await installSoundSpy(page);
  schema(dir);
  seed(dir, 'board');
  await page.locator('[data-tour-id="sessions"]').click();
  await expect(page.locator('.sessions-panel')).toBeVisible();
  const toggle = page.locator('.sessions-sound input[type="checkbox"]');
  await expect(toggle).toBeChecked();
  await expect(page.locator('.sessions-sound')).toContainText('Sound');
  await toggle.uncheck();
  await expect.poll(() => page.evaluate(async () => (await window.electronAPI.loadSettings()).sessionSoundEnabled)).toBe(false);
  await page.waitForTimeout(4000); // Observe the working turn while muted.
  finish(dir, 'board');
  await page.waitForTimeout(5000);
  expect(await soundStarts(page)).toBe(0);
  await toggle.check();
  await expect.poll(() => page.evaluate(async () => (await window.electronAPI.loadSettings()).sessionSoundEnabled)).toBe(true);
});

test('sound can be disabled from Settings and the choice persists', async ({ sandbox }) => {
  const { page, dir } = sandbox;
  await installSoundSpy(page);
  schema(dir);
  seed(dir, 'quiet');
  await page.locator('[data-tour-id="settings"]').click();
  const toggle = page.locator('.settings-section').filter({ hasText: /Play a sound/i }).locator('input[type="checkbox"]');
  await expect(toggle).toBeChecked();
  await toggle.uncheck();
  await page.waitForTimeout(4000); // Observe the working turn while muted.
  finish(dir, 'quiet');
  await page.waitForTimeout(5000);
  expect(await soundStarts(page)).toBe(0);
  expect(await page.evaluate(() => window.electronAPI.loadSettings())).toMatchObject({ sessionSoundEnabled: false });
  await toggle.check();
  await expect.poll(() => page.evaluate(async () => (await window.electronAPI.loadSettings()).sessionSoundEnabled)).toBe(true);
});
