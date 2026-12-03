import { test, expect } from '@playwright/test';
import * as path from 'path';
import * as fs from 'fs';
import * as os from 'os';
import { removeTestDir } from './helpers';
import { launchTauriApp } from './tauriApp';

function getTestDir(): string {
  const dir = path.join(os.tmpdir(), `pp-test-${crypto.randomUUID()}`);
  fs.mkdirSync(dir, { recursive: true });
  return dir;
}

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

function readLaunchCalls(testDir: string): Array<{ tool: string; model: string; normalizedModel: string; prompt: string; yolo: boolean }> {
  const files = fs.readdirSync(testDir).filter(f => f.startsWith('launch-call-') && f.endsWith('.json'));
  return files.map(f => JSON.parse(fs.readFileSync(path.join(testDir, f), 'utf-8')));
}

function readLaunchScripts(testDir: string): string[] {
  const files = fs.readdirSync(testDir).filter(f => f.startsWith('launch-script-') && f.endsWith('.ps1'));
  return files.map(f => fs.readFileSync(path.join(testDir, f), 'utf-8'));
}

test.describe('OpenCode launch (OpenCode 2 architecture)', () => {
  test('standalone fallback script opens the interactive TUI with the model via OPENCODE_CONFIG temp file', async () => {
    const testDir = getTestDir();
    let app: Awaited<ReturnType<typeof launchTauriApp>> | null = null;
    try {
      saveTestSettings(testDir);
      fs.writeFileSync(path.join(testDir, 'launches.json'), JSON.stringify([
        { id: 'l1', name: 'OC1 Script Test', folder: '/tmp/oc1' },
      ]));
      fs.writeFileSync(path.join(testDir, 'phrases.json'), '[]');
      fs.writeFileSync(path.join(testDir, 'mock-opencode-models.json'), JSON.stringify([
        { id: 'opencode/glm-5.3-flash', label: 'GLM 5.3 Flash' },
      ]));

      app = await launchTauriApp(testDir);
      const { page } = app;
      await page.waitForTimeout(300);

      await page.locator('.activity-btn').first().click();
      await page.locator('.editor-textarea').fill('v1 script test');

      await page.keyboard.press('Control+Shift+1');
      await expect(page.locator('.provider-picker-list')).toBeVisible();
      await page.keyboard.press('1');
      await expect(page.locator('.model-picker-list')).toBeVisible({ timeout: 5000 });
      await page.locator('.model-picker-item').first().click();
      await expect(page.locator('.model-picker-overlay')).not.toBeVisible();
      await page.waitForTimeout(500);

      await app.close();
      app = null;

      const scripts = readLaunchScripts(testDir);
      expect(scripts).toHaveLength(1);
      const script = scripts[0];

      // The test-mode capture keeps the standalone fallback script. The real
      // launch first creates a shared v2 session (covered by the OpenCode 2 API
      // suite) and only uses this script when no service is reachable.
      expect(script).toMatch(/\$env:OPENCODE_CONFIG = '[^']+pp-model\.json'/);
      expect(script).toMatch(/\$ocArgs = @\('--standalone', '--prompt', 'v1 script test/);
      expect(script).toMatch(/<!-- prompt-pad: pp-prompt-[^ ]+ \| summary: v1 script test -->/);
      expect(script).not.toContain('Read the file at');
      expect(script).toContain('& $opencodePath @ocArgs');
      expect(script).not.toContain("'attach'");
      expect(script).not.toContain("'serve'");
      expect(script).not.toContain("'run'");
      expect(script).not.toContain("@('--model'");
      expect(script).not.toMatch(/'[^']*"/);
    } finally {
      if (app) await app.close();
      removeTestDir(testDir);
    }
  });

  test('opencode launch seed starts with the prompt in the user\'s own voice', async () => {
    const testDir = getTestDir();
    let app: Awaited<ReturnType<typeof launchTauriApp>> | null = null;
    try {
      saveTestSettings(testDir);
      fs.writeFileSync(path.join(testDir, 'launches.json'), JSON.stringify([
        { id: 'l1', name: 'Excerpt Test', folder: '/tmp' },
      ]));
      fs.writeFileSync(path.join(testDir, 'phrases.json'), '[]');
      fs.writeFileSync(path.join(testDir, 'mock-opencode-models.json'), JSON.stringify([
        { id: 'opencode/glm-5.3-flash', label: 'GLM 5.3 Flash' },
      ]));

      const longPrompt = [
        'Fix the login timeout bug in auth service',
        '',
        'Steps to reproduce:',
        '1. Open the app',
        '2. Wait 30 minutes',
        '3. The session drops unexpectedly',
        'Please investigate the token refresh logic and add a regression test.',
      ].join('\n');

      app = await launchTauriApp(testDir);
      const { page } = app;
      await page.waitForTimeout(300);

      await page.locator('.activity-btn').first().click();
      // Playwright's fill() strips newlines on contenteditable, so set the text
      // through textContent (the same source the real editor reads) and dispatch
      // an input event so the app updates the tab content.
      await page.evaluate((text) => {
        const editor = document.querySelector('.editor-textarea') as HTMLElement;
        editor.textContent = text;
        editor.dispatchEvent(new Event('input', { bubbles: true }));
      }, longPrompt);

      await page.keyboard.press('Control+Shift+1');
      await expect(page.locator('.provider-picker-list')).toBeVisible();
      await page.keyboard.press('1');
      await expect(page.locator('.model-picker-list')).toBeVisible({ timeout: 5000 });
      await page.locator('.model-picker-item').first().click();
      await expect(page.locator('.model-picker-overlay')).not.toBeVisible();
      await page.waitForTimeout(500);

      await app.close();
      app = null;

      // The seed message lives in the payload file the script posts to the
      // shared server (pp-send-<id>.json inside the launch temp dir).
      const calls = fs.readdirSync(testDir).filter(f => f.startsWith('launch-call-') && f.endsWith('.json'));
      expect(calls).toHaveLength(1);
      const id = calls[0].replace(/^launch-call-/, '').replace(/\.json$/, '');
      const payload = JSON.parse(fs.readFileSync(path.join(os.tmpdir(), `pp-launch-${id}`, `pp-send-${id}.json`), 'utf-8'));
      const text = payload.parts[0].text;

      // The launched message opens with the prompt itself, in the user's voice,
      // instead of an English "Read the file..." wrapper.
      expect(text.startsWith(longPrompt)).toBe(true);
      expect(text).not.toMatch(/^Read the file at/);
      // The trailing metadata comment keeps the flattened excerpt for titles.
      expect(text).toContain('| summary: Fix the login timeout bug in auth service');
      // Newlines must be collapsed to spaces inside the excerpt
      expect(text).toContain('auth service Steps to reproduce: 1. Open the app 2. Wait 30 minutes');
      expect(text).not.toMatch(/\| summary: [^\n]*Steps to reproduce:\n/);
    } finally {
      if (app) await app.close();
      removeTestDir(testDir);
    }
  });

  test('opencode launch seed keeps ordinary prompts inline and caps only the summary', async () => {
    const testDir = getTestDir();
    let app: Awaited<ReturnType<typeof launchTauriApp>> | null = null;
    try {
      saveTestSettings(testDir);
      fs.writeFileSync(path.join(testDir, 'launches.json'), JSON.stringify([
        { id: 'l1', name: 'Truncate Test', folder: '/tmp' },
      ]));
      fs.writeFileSync(path.join(testDir, 'phrases.json'), '[]');
      fs.writeFileSync(path.join(testDir, 'mock-opencode-models.json'), JSON.stringify([
        { id: 'opencode/glm-5.3-flash', label: 'GLM 5.3 Flash' },
      ]));

      const longPrompt = 'x'.repeat(500) + ' END-MARKER';

      app = await launchTauriApp(testDir);
      const { page } = app;
      await page.waitForTimeout(300);

      await page.locator('.activity-btn').first().click();
      await page.locator('.editor-textarea').fill(longPrompt);

      await page.keyboard.press('Control+Shift+1');
      await expect(page.locator('.provider-picker-list')).toBeVisible();
      await page.keyboard.press('1');
      await expect(page.locator('.model-picker-list')).toBeVisible({ timeout: 5000 });
      await page.locator('.model-picker-item').first().click();
      await expect(page.locator('.model-picker-overlay')).not.toBeVisible();
      await page.waitForTimeout(500);

      await app.close();
      app = null;

      // A 511-character prompt now travels inline in full, in its own voice.
      const calls = fs.readdirSync(testDir).filter(f => f.startsWith('launch-call-') && f.endsWith('.json'));
      expect(calls).toHaveLength(1);
      const id = calls[0].replace(/^launch-call-/, '').replace(/\.json$/, '');
      const payload = JSON.parse(fs.readFileSync(path.join(os.tmpdir(), `pp-launch-${id}`, `pp-send-${id}.json`), 'utf-8'));
      const text = payload.parts[0].text;
      expect(text.startsWith(longPrompt)).toBe(true);
      expect(text).not.toContain('Read the file at');
      // Only the trailing metadata summary is capped (200 chars, ellipsis) so
      // session titles stay short.
      expect(text).toMatch(/\| summary: x{199}… -->/);
      // The model travels with the prompt too
      expect(payload.model).toEqual({ providerID: 'opencode', modelID: 'glm-5.3-flash' });
    } finally {
      if (app) await app.close();
      removeTestDir(testDir);
    }
  });

  test('oversized prompts are inlined up to the budget and the rest stays in the prompt file', async () => {
    const testDir = getTestDir();
    let app: Awaited<ReturnType<typeof launchTauriApp>> | null = null;
    try {
      saveTestSettings(testDir);
      fs.writeFileSync(path.join(testDir, 'launches.json'), JSON.stringify([
        { id: 'l1', name: 'Oversized Prompt Test', folder: '/tmp' },
      ]));
      fs.writeFileSync(path.join(testDir, 'phrases.json'), '[]');
      fs.writeFileSync(path.join(testDir, 'mock-opencode-models.json'), JSON.stringify([
        { id: 'opencode/glm-5.3-flash', label: 'GLM 5.3 Flash' },
      ]));

      const longPrompt = 'z'.repeat(12500) + ' PP-LONG-TAIL';

      app = await launchTauriApp(testDir);
      const { page } = app;
      await page.waitForTimeout(300);

      await page.locator('.activity-btn').first().click();
      await page.locator('.editor-textarea').fill(longPrompt);

      await page.keyboard.press('Control+Shift+1');
      await expect(page.locator('.provider-picker-list')).toBeVisible();
      await page.keyboard.press('1');
      await expect(page.locator('.model-picker-list')).toBeVisible({ timeout: 5000 });
      await page.locator('.model-picker-item').first().click();
      await expect(page.locator('.model-picker-overlay')).not.toBeVisible();
      await page.waitForTimeout(500);

      await app.close();
      app = null;

      const calls = fs.readdirSync(testDir).filter(f => f.startsWith('launch-call-') && f.endsWith('.json'));
      expect(calls).toHaveLength(1);
      const id = calls[0].replace(/^launch-call-/, '').replace(/\.json$/, '');
      const launchDir = path.join(os.tmpdir(), `pp-launch-${id}`);
      const payload = JSON.parse(fs.readFileSync(path.join(launchDir, `pp-send-${id}.json`), 'utf-8'));
      const text = payload.parts[0].text;

      // The message still opens with the user's prompt text (12,000 chars), then
      // points at the file for the rest instead of wrapping it in English first.
      expect(text.startsWith('z'.repeat(12000))).toBe(true);
      expect(text).toContain('…');
      expect(text).toContain('(The rest of my prompt is in');
      expect(text).not.toContain('PP-LONG-TAIL');
      expect(text).not.toMatch(/^Read the file at/);
      // The temp file keeps the full prompt intact.
      expect(fs.readFileSync(path.join(launchDir, `pp-prompt-${id}.txt`), 'utf-8')).toBe(longPrompt);
    } finally {
      if (app) await app.close();
      removeTestDir(testDir);
    }
  });

  test('opencode option 1 creates pp-model.json in launch directory with selected model', async () => {
    const testDir = getTestDir();
    let app: Awaited<ReturnType<typeof launchTauriApp>> | null = null;
    let launchDir: string | null = null;
    try {
      saveTestSettings(testDir);
      fs.writeFileSync(path.join(testDir, 'launches.json'), JSON.stringify([
        { id: 'l1', name: 'OC1 Model File Test', folder: '/tmp/oc1-model' },
      ]));
      fs.writeFileSync(path.join(testDir, 'phrases.json'), '[]');
      fs.writeFileSync(path.join(testDir, 'mock-opencode-models.json'), JSON.stringify([
        { id: 'opencode-go/glm-5.3-flash', label: 'GLM 5.3 Flash Go' },
      ]));

      app = await launchTauriApp(testDir);
      const { page } = app;
      await page.waitForTimeout(300);

      await page.locator('.activity-btn').first().click();
      await page.locator('.editor-textarea').fill('model config file test');

      await page.keyboard.press('Control+Shift+1');
      await expect(page.locator('.provider-picker-list')).toBeVisible();
      await page.keyboard.press('1');
      await expect(page.locator('.model-picker-list')).toBeVisible({ timeout: 5000 });
      await page.locator('.model-picker-item').first().click();
      await expect(page.locator('.model-picker-overlay')).not.toBeVisible();
      await page.waitForTimeout(500);

      await app.close();
      app = null;

      // Read this test's own launch directory, never another test's model file.
      const calls = fs.readdirSync(testDir).filter(f => f.startsWith('launch-call-') && f.endsWith('.json'));
      expect(calls).toHaveLength(1);
      const id = calls[0].replace(/^launch-call-/, '').replace(/\.json$/, '');
      launchDir = path.join(os.tmpdir(), `pp-launch-${id}`);
      const modelContent = JSON.parse(fs.readFileSync(path.join(launchDir, 'pp-model.json'), 'utf-8'));
      expect(modelContent.model).toBe('opencode-go/glm-5.3-flash');
    } finally {
      if (app) await app.close();
      if (launchDir) removeTestDir(launchDir);
      removeTestDir(testDir);
    }
  });

  test('legacy opencode2 pins and history entries load without offering the option', async () => {
    const testDir = getTestDir();
    let app: Awaited<ReturnType<typeof launchTauriApp>> | null = null;
    try {
      // A settings file written by an older version may still carry opencode2 pins,
      // and an old history file may contain opencode2 entries. Neither should
      // break loading, and the provider picker must not offer opencode2 anymore.
      saveTestSettings(testDir, {
        pinnedModels: {
          opencode: ['opencode/minimax-m2.5-free'],
          opencode2: ['opencode-go/glm-5.3-flash'],
        },
      });
      fs.writeFileSync(path.join(testDir, 'launches.json'), JSON.stringify([
        { id: 'l1', name: 'Legacy Pins Test', folder: '/tmp' },
      ]));
      fs.writeFileSync(path.join(testDir, 'phrases.json'), '[]');
      fs.writeFileSync(path.join(testDir, 'launch-history.json'), JSON.stringify([
        { id: 'h1', launchId: 'l0', launchName: 'Old', tool: 'opencode2', model: 'opencode-go/glm-5.3-flash', prompt: 'legacy', timestamp: 1, folder: '/tmp' },
      ]));
      fs.writeFileSync(path.join(testDir, 'mock-opencode-models.json'), JSON.stringify([
        { id: 'opencode/minimax-m2.5-free', label: 'MiniMax M2.5 Free' },
        { id: 'opencode-go/glm-5.3-flash', label: 'GLM 5.3 Flash Go' },
      ]));

      app = await launchTauriApp(testDir);
      const { page } = app;
      await page.waitForTimeout(300);

      await page.locator('.activity-btn').first().click();
      await page.locator('.editor-textarea').fill('legacy pins test');
      await page.locator('.launch-list-item').first().dblclick();
      await expect(page.locator('.provider-picker-list')).toBeVisible();

      // The removed option is gone
      await expect(page.locator('.provider-picker-item[data-provider="opencode2"]')).toHaveCount(0);

      // OpenCode still shows its own pinned model
      await page.locator('.provider-picker-item[data-provider="opencode"]').click();
      await expect(page.locator('.model-picker-list')).toBeVisible({ timeout: 5000 });
      await expect(page.locator('.model-picker-item.pinned')).toHaveCount(1);

      await app.close();
      app = null;

      // The legacy opencode2 pin is preserved as-is in settings (no data loss)
      const saved = JSON.parse(fs.readFileSync(path.join(testDir, 'settings.json'), 'utf-8'));
      expect(saved.pinnedModels?.opencode).toEqual(['opencode/minimax-m2.5-free']);
      expect(saved.pinnedModels?.opencode2).toEqual(['opencode-go/glm-5.3-flash']);
    } finally {
      if (app) await app.close();
      removeTestDir(testDir);
    }
  });

  test('opencode launch script passes --auto when yolo mode is enabled', async () => {
    const testDir = getTestDir();
    let app: Awaited<ReturnType<typeof launchTauriApp>> | null = null;
    try {
      saveTestSettings(testDir);
      app = await launchTauriApp(testDir);
      const { page } = app;

      await page.evaluate(async () => {
        const api = (window as unknown as {
          electronAPI: {
            executeLaunch: (cfg: Record<string, unknown>) => Promise<boolean>;
          };
        }).electronAPI;
        await api.executeLaunch({
          tool: 'opencode',
          model: 'opencode/minimax-m2.5-free',
          folder: 'C:\\test\\work',
          yolo: true,
          prompt: 'test yolo message',
          mode: 'interactive',
        });
      });

      const scripts = readLaunchScripts(testDir);
      expect(scripts).toHaveLength(1);
      const script = scripts[0];
      expect(script).toContain("$ocArgs = @('--standalone', '--prompt', '");
      expect(script).toContain("', '--auto')");
      expect(script).toMatch(/\$env:OPENCODE_CONFIG = '[^']+pp-model\.json'/);

      await app.close();
      app = null;
    } finally {
      if (app) await app.close();
      removeTestDir(testDir);
    }
  });

  test('opencode launch script omits --auto when yolo mode is disabled', async () => {
    const testDir = getTestDir();
    let app: Awaited<ReturnType<typeof launchTauriApp>> | null = null;
    try {
      saveTestSettings(testDir);
      app = await launchTauriApp(testDir);
      const { page } = app;

      await page.evaluate(async () => {
        const api = (window as unknown as {
          electronAPI: {
            executeLaunch: (cfg: Record<string, unknown>) => Promise<boolean>;
          };
        }).electronAPI;
        await api.executeLaunch({
          tool: 'opencode',
          model: 'opencode/minimax-m2.5-free',
          folder: 'C:\\test\\work',
          yolo: false,
          prompt: 'safe mode message',
          mode: 'interactive',
        });
      });

      const calls = readLaunchCalls(testDir);
      expect(calls).toHaveLength(1);
      expect(calls[0].yolo).toBe(false);
      expect(calls[0].normalizedModel).toBe('opencode/minimax-m2.5-free');

      const scripts = readLaunchScripts(testDir);
      expect(scripts).toHaveLength(1);
      const script = scripts[0];
      expect(script).toMatch(/\$env:OPENCODE_CONFIG = '[^']+pp-model\.json'/);
      expect(script).toContain("$ocArgs = @('--standalone', '--prompt', '");
      expect(script).not.toContain("'--auto'");

      await app.close();
      app = null;
    } finally {
      if (app) await app.close();
      removeTestDir(testDir);
    }
  });
});
