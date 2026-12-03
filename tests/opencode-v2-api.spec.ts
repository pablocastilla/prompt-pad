import { test, expect } from '@playwright/test';
import * as fs from 'fs';
import * as os from 'os';
import * as path from 'path';
import { startFakeOpenCode, type FakeV2Form, type FakeV2Permission } from './fakeOpenCodeServer';
import { removeTestDir } from './helpers';
import { execSql, initOpenCodeSchema } from './sqliteHelper';
import { launchTauriApp } from './tauriApp';

const SESSION_ID = 'ses_fake';

const form: FakeV2Form = {
  id: 'frm_1',
  sessionID: SESSION_ID,
  title: 'Storage choice',
  fields: [
    {
      key: 'db', type: 'string', title: 'Which database?', description: 'Pick one',
      options: [
        { value: 'pg', label: 'Postgres', description: 'Relational' },
        { value: 'mongo', label: 'Mongo', description: 'Document' },
      ],
      custom: true,
    },
    {
      key: 'extras', type: 'multiselect', title: 'Extras',
      options: [{ value: 'a', label: 'Alpha' }, { value: 'b', label: 'Beta' }],
    },
  ],
};

const permission: FakeV2Permission = {
  id: 'per_1',
  sessionID: SESSION_ID,
  action: 'bash',
  resources: ['rm -rf build'],
  save: ['bash'],
};

function makeTestDir(prefix: string): string {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), prefix));
  fs.writeFileSync(path.join(dir, 'settings.json'), JSON.stringify({
    language: 'en',
    theme: 'dark',
    useOneDrive: false,
  }));
  return dir;
}

function seedV2Session(dir: string, options: { completed?: boolean } = {}) {
  const dbPath = path.join(dir, 'opencode.db');
  initOpenCodeSchema(dbPath);
  execSql(dbPath, `
    CREATE TABLE IF NOT EXISTS session_v2 (
      id TEXT PRIMARY KEY, slug TEXT, title TEXT, directory TEXT, parent_id TEXT,
      agent TEXT, model TEXT, time_created INTEGER, time_updated INTEGER, time_idle INTEGER, time_archived INTEGER
    );
    CREATE TABLE IF NOT EXISTS session_message (
      id TEXT PRIMARY KEY, session_id TEXT, type TEXT, data TEXT, time_created INTEGER, seq INTEGER
    );
  `);
  const now = Date.now();
  execSql(
    dbPath,
    'INSERT INTO session_v2 VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)',
    [
      SESSION_ID, 'v2-session', 'V2 session', 'C:\\projects\\v2', null, 'build',
      JSON.stringify({ providerID: 'opencode', id: 'deepseek-v4.1-flash-free' }),
      now - 5_000, now, options.completed ? now : null, null,
    ],
  );
  execSql(
    dbPath,
    'INSERT INTO session_message VALUES (?, ?, ?, ?, ?, ?)',
    [SESSION_ID + '-user', SESSION_ID, 'user', JSON.stringify({ text: 'Write tests' }), now - 4_000, 1],
  );
  execSql(
    dbPath,
    'INSERT INTO session_message VALUES (?, ?, ?, ?, ?, ?)',
    [
      SESSION_ID + '-assistant', SESSION_ID, 'assistant',
      JSON.stringify({
        content: [{ type: 'text', text: 'Working on it.' }],
        model: { providerID: 'opencode', id: 'deepseek-v4.1-flash-free' },
        ...(options.completed ? { finish: 'stop', time: { created: now - 2_000, completed: now } } : {}),
      }),
      now - 1_000, 2,
    ],
  );
  if (options.completed) {
    execSql(
      dbPath,
      'INSERT INTO session_message VALUES (?, ?, ?, ?, ?, ?)',
      [SESSION_ID + '-idle', SESSION_ID, 'idle', JSON.stringify({ time: { created: now }, outcome: 'succeeded' }), now, 3],
    );
  }
}

function seedV1Session(dir: string) {
  const dbPath = path.join(dir, 'opencode.db');
  initOpenCodeSchema(dbPath);
  const now = Date.now();
  execSql(
    dbPath,
    'INSERT INTO session VALUES (?, ?, ?, ?, ?, ?, ?)',
    [SESSION_ID, 'V1 session', 'C:\\projects\\v1', null, now - 5_000, now, null],
  );
  execSql(
    dbPath,
    'INSERT INTO message VALUES (?, ?, ?, ?, ?)',
    [SESSION_ID + '-user', SESSION_ID, now - 4_000, now - 4_000, JSON.stringify({ role: 'user', time: { created: now - 4_000 } })],
  );
  execSql(
    dbPath,
    'INSERT INTO message VALUES (?, ?, ?, ?, ?)',
    [SESSION_ID + '-assistant', SESSION_ID, now - 1_000, now - 1_000, JSON.stringify({
      role: 'assistant', time: { created: now - 1_000 }, modelID: 'glm-5.3-flash', providerID: 'opencode',
    })],
  );
}

test.describe('OpenCode 2 HTTP integration', () => {
  test('sends board messages through /api/session/:id/prompt', async () => {
    const dir = makeTestDir('pp-oc-v2-send-');
    const fake = await startFakeOpenCode({ flavor: 'v2', sessionID: SESSION_ID });
    let app: Awaited<ReturnType<typeof launchTauriApp>> | null = null;
    try {
      seedV2Session(dir);
      app = await launchTauriApp(dir, {
        env: { PROMPT_PAD_OPENCODE_TEST_API: fake.url, PROMPT_PAD_DISABLE_SERVICE_START: '1' },
      });

      const result = await app.page.evaluate((id) => window.electronAPI.sendOpenCodeMessage(id, 'ship it'), SESSION_ID);
      expect(result.id).toBe(SESSION_ID);

      const prompt = fake.last('POST', `/api/session/${SESSION_ID}/prompt`);
      expect(prompt).toBeDefined();
      expect(prompt?.body).toEqual({ text: 'ship it', delivery: 'steer' });
      // The old v1 endpoint must not be called against a v2 server.
      expect(fake.requests.some(request => request.path.includes('prompt_async'))).toBe(false);

      await app.close();
      app = null;
    } finally {
      if (app) await app.close();
      await fake.close();
      removeTestDir(dir);
    }
  });

  test('maps OpenCode 2 permissions and forms into the board question model', async () => {
    const dir = makeTestDir('pp-oc-v2-int-');
    const fake = await startFakeOpenCode({
      flavor: 'v2', sessionID: SESSION_ID, forms: [form], permissions: [permission],
    });
    let app: Awaited<ReturnType<typeof launchTauriApp>> | null = null;
    try {
      seedV2Session(dir);
      app = await launchTauriApp(dir, {
        env: { PROMPT_PAD_OPENCODE_TEST_API: fake.url, PROMPT_PAD_DISABLE_SERVICE_START: '1' },
      });

      const interactions = await app.page.evaluate(() => window.electronAPI.getOpenCodeInteractions());
      expect(interactions.permissions).toEqual([{
        id: 'per_1', sessionID: SESSION_ID, permission: 'bash',
        patterns: ['rm -rf build'], always: ['bash'],
      }]);
      expect(interactions.questions).toHaveLength(1);
      const question = interactions.questions[0];
      expect(question.id).toBe('frm_1');
      expect(question.questions[0]).toMatchObject({
        header: 'Which database?', question: 'Pick one', custom: true, multiple: false,
      });
      expect(question.questions[0].options.map(option => option.label)).toEqual(['Postgres', 'Mongo']);
      expect(question.questions[1]).toMatchObject({ header: 'Extras', multiple: true, custom: false });

      // Replies travel to the session-scoped v2 endpoints with option VALUES.
      await app.page.evaluate(() => window.electronAPI.replyOpenCodePermission('per_1', 'always'));
      const permissionReply = fake.last('POST', `/api/session/${SESSION_ID}/permission/per_1/reply`);
      expect(permissionReply?.body).toEqual({ decision: 'always' });

      await app.page.evaluate(() => window.electronAPI.replyOpenCodeQuestion('frm_1', [['My own database'], ['Alpha', 'Beta']]));
      const formReply = fake.last('POST', `/api/session/${SESSION_ID}/form/frm_1/reply`);
      expect(formReply?.body).toEqual({ answer: { db: 'My own database', extras: ['a', 'b'] } });

      await app.close();
      app = null;
    } finally {
      if (app) await app.close();
      await fake.close();
      removeTestDir(dir);
    }
  });

  test('does not poll completed sessions for pending interactions', async () => {
    const dir = makeTestDir('pp-oc-v2-done-');
    const fake = await startFakeOpenCode({ flavor: 'v2', sessionID: SESSION_ID, forms: [form], permissions: [permission] });
    let app: Awaited<ReturnType<typeof launchTauriApp>> | null = null;
    try {
      seedV2Session(dir, { completed: true });
      app = await launchTauriApp(dir, {
        env: { PROMPT_PAD_OPENCODE_TEST_API: fake.url, PROMPT_PAD_DISABLE_SERVICE_START: '1' },
      });

      const interactions = await app.page.evaluate(() => window.electronAPI.getOpenCodeInteractions());
      expect(interactions).toEqual({ permissions: [], questions: [] });
      expect(fake.requests.some(request => request.path.includes(`/api/session/${SESSION_ID}/form`))).toBe(false);
      expect(fake.requests.some(request => request.path.includes(`/api/session/${SESSION_ID}/permission`))).toBe(false);

      await app.close();
      app = null;
    } finally {
      if (app) await app.close();
      await fake.close();
      removeTestDir(dir);
    }
  });

  test('serves v2 interactions to the mobile page and sends from the phone', async () => {
    const dir = makeTestDir('pp-oc-v2-mobile-');
    const fake = await startFakeOpenCode({
      flavor: 'v2', sessionID: SESSION_ID, forms: [form], permissions: [permission],
    });
    let app: Awaited<ReturnType<typeof launchTauriApp>> | null = null;
    try {
      seedV2Session(dir);
      app = await launchTauriApp(dir, {
        env: { PROMPT_PAD_OPENCODE_TEST_API: fake.url, PROMPT_PAD_DISABLE_SERVICE_START: '1' },
      });

      const { port, key } = await app.page.evaluate(() => window.electronAPI.startRemoteSessions());
      const payload = await fetch(`http://127.0.0.1:${port}/api/sessions?key=${encodeURIComponent(key)}`)
        .then(response => response.json());
      expect(payload.sendEnabled).toBe(true);
      expect(payload.sessions[0].permissions[0]).toMatchObject({ id: 'per_1', permission: 'bash' });
      expect(payload.sessions[0].questions[0]).toMatchObject({ id: 'frm_1' });
      expect(payload.sessions[0].questions[0].questions[0].header).toBe('Which database?');

      const send = await fetch(`http://127.0.0.1:${port}/api/send?key=${encodeURIComponent(key)}`, {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({ sessionId: SESSION_ID, text: 'from the phone' }),
      });
      expect(send.status).toBe(200);
      await expect.poll(() => fake.last('POST', `/api/session/${SESSION_ID}/prompt`)?.body?.text)
        .toBe('from the phone');

      await app.close();
      app = null;
    } finally {
      if (app) await app.close();
      await fake.close();
      removeTestDir(dir);
    }
  });

  test('keeps OpenCode 1 servers working through the flat API', async () => {
    const dir = makeTestDir('pp-oc-v1-compat-');
    const fake = await startFakeOpenCode({
      flavor: 'v1',
      sessionID: SESSION_ID,
      permissions: [permission],
      legacyQuestions: [{
        id: 'que_1', sessionID: SESSION_ID,
        questions: [{ header: 'Pick', question: 'Which one?', options: [{ label: 'One', description: '' }], custom: true }],
      }],
    });
    let app: Awaited<ReturnType<typeof launchTauriApp>> | null = null;
    try {
      seedV1Session(dir);
      app = await launchTauriApp(dir, {
        env: { PROMPT_PAD_OPENCODE_TEST_API: fake.url, PROMPT_PAD_DISABLE_SERVICE_START: '1' },
      });

      await app.page.evaluate((id) => window.electronAPI.sendOpenCodeMessage(id, 'v1 message'), SESSION_ID);
      expect(fake.last('POST', `/session/${SESSION_ID}/prompt_async`)?.body).toEqual({
        parts: [{ type: 'text', text: 'v1 message' }],
      });

      const interactions = await app.page.evaluate(() => window.electronAPI.getOpenCodeInteractions());
      expect(interactions.permissions).toHaveLength(1);
      expect(interactions.questions[0].id).toBe('que_1');

      await app.page.evaluate(() => window.electronAPI.replyOpenCodePermission('per_1', 'once'));
      expect(fake.last('POST', '/permission/per_1/reply')?.body).toEqual({ reply: 'once' });
      await app.page.evaluate(() => window.electronAPI.replyOpenCodeQuestion('que_1', [['One']]));
      expect(fake.last('POST', '/question/que_1/reply')?.body).toEqual({ answers: [['One']] });

      await app.close();
      app = null;
    } finally {
      if (app) await app.close();
      await fake.close();
      removeTestDir(dir);
    }
  });
});

test.describe('OpenCode launch script and default model contract', () => {
  test('executeLaunch captures standalone OpenCode script and maps opencode2 canonically', async () => {
    const dir = makeTestDir('pp-oc-v2-script-');
    let app: Awaited<ReturnType<typeof launchTauriApp>> | null = null;
    const launchDirs: string[] = [];
    try {
      app = await launchTauriApp(dir);
      const defaults = await app.page.evaluate(() => window.electronAPI.getDefaultModels());
      expect(defaults.opencode).toBe('opencode/deepseek-v4.1-flash-free');

      const launched = await app.page.evaluate(() =>
        window.electronAPI.executeLaunch({
          tool: 'opencode2',
          model: 'opencode/glm-5.3-flash',
          folder: 'C:\\test\\work',
          yolo: true,
          prompt: 'Ship v2 feature',
          mode: 'interactive',
        }),
      );
      expect(launched).toBe(true);

      await app.close();
      app = null;

      const callFiles = fs.readdirSync(dir).filter(f => f.startsWith('launch-call-') && f.endsWith('.json'));
      expect(callFiles).toHaveLength(1);
      const id = callFiles[0].replace(/^launch-call-/, '').replace(/\.json$/, '');
      launchDirs.push(path.join(os.tmpdir(), `pp-launch-${id}`));

      const callJson = JSON.parse(fs.readFileSync(path.join(dir, callFiles[0]), 'utf8'));
      expect(callJson.tool).toBe('opencode');
      expect(callJson.normalizedModel).toBe('opencode/glm-5.3-flash');

      const script = fs.readFileSync(path.join(dir, `launch-script-${id}.ps1`), 'utf8');
      expect(script).toContain("Set-Location -LiteralPath 'C:\\test\\work'");
      expect(script).toContain('$env:OPENCODE_CONFIG =');
      expect(script).toContain('--standalone');
      expect(script).toContain('--auto');
      expect(script).toContain('& $opencodePath @ocArgs');
      expect(script).toContain(`Remove-Item -LiteralPath`);

      const createJson = JSON.parse(fs.readFileSync(path.join(os.tmpdir(), `pp-launch-${id}`, `pp-create-${id}.json`), 'utf8'));
      expect(createJson.title).toContain('Ship v2 feature');
      const sendJson = JSON.parse(fs.readFileSync(path.join(os.tmpdir(), `pp-launch-${id}`, `pp-send-${id}.json`), 'utf8'));
      expect(sendJson.parts[0].text.startsWith('Ship v2 feature')).toBe(true);
      expect(sendJson.parts[0].text).toContain('| summary: Ship v2 feature');
      expect(sendJson.model).toEqual({ providerID: 'opencode', modelID: 'glm-5.3-flash' });
    } finally {
      if (app) await app.close();
      for (const ld of launchDirs) removeTestDir(ld);
      removeTestDir(dir);
    }
  });
});
