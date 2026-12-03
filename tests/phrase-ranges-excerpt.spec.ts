import { test, expect } from '@playwright/test';
import * as path from 'path';
import * as fs from 'fs';
import * as os from 'os';
import { removeTestDir } from './helpers';
import { launchTauriApp } from './tauriApp';

const PHRASE_TEXT = 'Eres un experto en QA automatizado y Electron.\nReglas del proyecto: usa siempre Playwright para las pruebas.';
const TASK_TEXT = 'Arregla el bug del contador de sesiones del panel lateral';

function getTestDir(): string {
  const dir = path.join(os.tmpdir(), `pp-test-${crypto.randomUUID()}`);
  fs.mkdirSync(dir, { recursive: true });
  return dir;
}

// Always force English + no OneDrive sync so tests are deterministic and never
// touch the user's OneDrive.
function saveTestSettings(testDir: string, overrides: Record<string, unknown> = {}) {
  const settings = {
    theme: 'light',
    language: 'en',
    useOneDrive: false,
    phraseShortcutModifier: 'ctrl',
    launchShortcutModifier: 'ctrl+shift',
    openVsCodeShortcutModifier: 'ctrl+alt+shift',
    ...overrides,
  };
  fs.writeFileSync(path.join(testDir, 'settings.json'), JSON.stringify(settings, null, 2));
}

function readLaunchIds(testDir: string): string[] {
  return fs
    .readdirSync(testDir)
    .filter(f => f.startsWith('launch-call-') && f.endsWith('.json'))
    .map(f => f.replace(/^launch-call-/, '').replace(/\.json$/, ''));
}

function readLaunchCalls(testDir: string): Array<Record<string, unknown>> {
  return readLaunchIds(testDir).map(id =>
    JSON.parse(fs.readFileSync(path.join(testDir, `launch-call-${id}.json`), 'utf-8')),
  );
}

function readLaunchScripts(testDir: string): string[] {
  return fs
    .readdirSync(testDir)
    .filter(f => f.startsWith('launch-script-') && f.endsWith('.ps1'))
    .map(f => fs.readFileSync(path.join(testDir, f), 'utf-8'));
}

// The seed message travels in the payload file the script posts to the shared
// OpenCode server (pp-send-<id>.json inside the launch temp dir).
function readSendPayload(id: string): { parts: { text: string }[]; model?: { providerID: string; modelID: string } } {
  const filePath = path.join(os.tmpdir(), `pp-launch-${id}`, `pp-send-${id}.json`);
  return JSON.parse(fs.readFileSync(filePath, 'utf-8'));
}

// The API-created session name travels in pp-create-<id>.json.
function readCreatePayload(id: string): { title: string } {
  const filePath = path.join(os.tmpdir(), `pp-launch-${id}`, `pp-create-${id}.json`);
  return JSON.parse(fs.readFileSync(filePath, 'utf-8'));
}

// Prepare a test dir with one saved phrase (Ctrl+1), one launch config and a
// stubbed OpenCode model catalog, then launch the app.
async function launchAppWithPhrase(testDir: string) {
  saveTestSettings(testDir);
  fs.writeFileSync(path.join(testDir, 'phrases.json'), JSON.stringify([
    { id: 'p1', name: 'Cabecera QA', content: PHRASE_TEXT, shortcut: '1' },
  ]));
  fs.writeFileSync(path.join(testDir, 'launches.json'), JSON.stringify([
    { id: 'l1', name: 'Test', folder: '/tmp/phrase-ranges' },
  ]));
  fs.writeFileSync(path.join(testDir, 'mock-opencode-models.json'), JSON.stringify([
    { id: 'opencode/glm-5.3-flash', label: 'GLM 5.3 Flash' },
  ]));

  const app = await launchTauriApp(testDir);
  const { page } = app;
  await page.waitForTimeout(300);

  // Start from an empty editor and insert the saved phrase at the caret (Ctrl+1)
  const editor = page.locator('.editor-textarea');
  await editor.click();
  await page.keyboard.press('Control+1');
  await page.waitForTimeout(300);
  await expect(editor.locator('.phrase-text')).toContainText('Eres un experto en QA automatizado');

  // Type the actual task right after the phrase
  await page.keyboard.type('\n\n' + TASK_TEXT);
  await page.waitForTimeout(200);

  // Launch with OpenCode (provider 1, first stubbed model)
  await page.keyboard.press('Control+Shift+1');
  await expect(page.locator('.provider-picker-list')).toBeVisible();
  await page.keyboard.press('1');
  await expect(page.locator('.model-picker-list')).toBeVisible({ timeout: 5000 });
  await page.locator('.model-picker-item').first().click();
  await expect(page.locator('.model-picker-overlay')).not.toBeVisible();
  await page.waitForTimeout(500);

  return { app, page };
}

test.describe('Session summary excludes saved phrases', () => {
  test('launch passes phraseRanges and the seed summary skips the inserted phrase', async () => {
    const testDir = getTestDir();
    let app: Awaited<ReturnType<typeof launchTauriApp>> | null = null;
    const launchIds: string[] = [];
    try {
      const launched = await launchAppWithPhrase(testDir);
      app = launched.app;
      await app.close();
      app = null;

      const ids = readLaunchIds(testDir);
      launchIds.push(...ids);
      expect(ids).toHaveLength(1);

      // The launch call carries the phrase spans tracked by the editor
      const calls = readLaunchCalls(testDir);
      expect(calls).toHaveLength(1);
      const ranges = calls[0].phraseRanges as Array<{ start: number; end: number }>;
      expect(Array.isArray(ranges)).toBe(true);
      expect(ranges).toHaveLength(1);
      expect(ranges[0]).toEqual({ start: 0, end: PHRASE_TEXT.length });

      // The launch happens in test mode: the exact PS1 script is captured, and
      // the seed message travels in the pp-send payload file. The summary must
      // describe the task, never the phrase content.
      const scripts = readLaunchScripts(testDir);
      expect(scripts).toHaveLength(1);
      const payload = readSendPayload(ids[0]);
      const text = payload.parts[0].text;
      // The full prompt (phrase included) opens the message in its own voice...
      expect(text.startsWith(PHRASE_TEXT)).toBe(true);
      expect(text).toContain(TASK_TEXT);
      expect(text).not.toMatch(/^Read the file at/);
      // ...while the trailing summary describes the task, never the phrase.
      const summary = text.match(/\| summary: (.*?) -->/)?.[1] ?? '';
      expect(summary).toContain(TASK_TEXT);
      expect(summary).not.toContain('Eres un experto en QA automatizado');
      expect(summary).not.toContain('Reglas del proyecto');
      // The API-created session name (pp-create payload) also skips phrase content
      const create = readCreatePayload(ids[0]);
      expect(create.title).toContain(TASK_TEXT);
      expect(create.title).not.toContain('Eres un experto en QA automatizado');
    } finally {
      if (app) await app.close();
      for (const id of launchIds) removeTestDir(path.join(os.tmpdir(), `pp-launch-${id}`));
      removeTestDir(testDir);
    }
  });

  test('prompt written for the AI still keeps the full content (phrase included)', async () => {
    const testDir = getTestDir();
    let app: Awaited<ReturnType<typeof launchTauriApp>> | null = null;
    const launchIds: string[] = [];
    try {
      const launched = await launchAppWithPhrase(testDir);
      app = launched.app;
      await app.close();
      app = null;

      launchIds.push(...readLaunchIds(testDir));

      // The AI still receives the whole prompt (phrases are part of it);
      // only the session-name summary excludes them.
      const calls = readLaunchCalls(testDir);
      expect(calls).toHaveLength(1);
      const prompt = String(calls[0].prompt);
      expect(prompt).toContain('Eres un experto en QA automatizado');
      expect(prompt).toContain(TASK_TEXT);
    } finally {
      if (app) await app.close();
      for (const id of launchIds) removeTestDir(path.join(os.tmpdir(), `pp-launch-${id}`));
      removeTestDir(testDir);
    }
  });
});
