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

function saveTestSettings(testDir: string) {
  fs.writeFileSync(path.join(testDir, 'settings.json'), JSON.stringify({
    theme: 'light',
    language: 'en',
    useOneDrive: false,
  }, null, 2));
}

function readLatestFile(testDir: string, prefix: string, ext: string): string {
  const files = fs.readdirSync(testDir)
    .filter(f => f.startsWith(prefix) && f.endsWith(ext))
    .sort();
  expect(files.length).toBeGreaterThan(0);
  return fs.readFileSync(path.join(testDir, files[files.length - 1]), 'utf-8');
}

function readLaunchCalls(testDir: string): Array<{ tool: string; model: string; normalizedModel: string }> {
  return fs.readdirSync(testDir)
    .filter(f => f.startsWith('launch-call-') && f.endsWith('.json'))
    .sort()
    .map(f => JSON.parse(fs.readFileSync(path.join(testDir, f), 'utf-8')));
}

function cleanupPromptDirs(testDir: string) {
  for (const file of fs.readdirSync(testDir)) {
    if (!file.startsWith('launch-meta-') || !file.endsWith('.json')) continue;
    try {
      const meta = JSON.parse(fs.readFileSync(path.join(testDir, file), 'utf-8'));
      if (meta?.promptPath) fs.rmSync(path.dirname(meta.promptPath), { recursive: true, force: true });
    } catch { /* best effort */ }
  }
}

test.describe('Claude Code launcher script', () => {
  test('passes the selected model and current permission mode', async () => {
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
          tool: 'claude-code',
          model: 'sonnet',
          folder: 'C:\\projects\\demo',
          yolo: true,
          prompt: 'Hello sonnet',
          mode: 'interactive',
        });
      });

      const ps1 = readLatestFile(testDir, 'launch-script-', '.ps1');
      expect(ps1).toContain("Set-Location -LiteralPath 'C:\\projects\\demo'");
      expect(ps1).toContain("$claudeArgs = @('--model', 'sonnet', '--permission-mode', 'bypassPermissions', 'Hello sonnet");
      expect(ps1).toContain('& claude @claudeArgs');
      expect(ps1).not.toContain('--full-auto');

      await app.close();
      app = null;
    } finally {
      if (app) await app.close();
      cleanupPromptDirs(testDir);
      removeTestDir(testDir);
    }
  });

  test('omits --model when the CLI default is selected', async () => {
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
          tool: 'claude-code',
          model: 'default',
          folder: 'C:\\projects\\demo',
          yolo: true,
          prompt: 'Hello default',
          mode: 'interactive',
        });
      });

      const ps1 = readLatestFile(testDir, 'launch-script-', '.ps1');
      expect(ps1).not.toContain('--model');
      expect(ps1).toContain("'--permission-mode', 'bypassPermissions'");

      await app.close();
      app = null;
    } finally {
      if (app) await app.close();
      cleanupPromptDirs(testDir);
      removeTestDir(testDir);
    }
  });

  test('supports non-interactive print mode and safe yolo=false', async () => {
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
          tool: 'claude-code',
          model: 'haiku',
          folder: 'C:\\projects\\demo',
          yolo: false,
          prompt: 'Hello print',
          mode: 'print',
        });
      });

      const ps1 = readLatestFile(testDir, 'launch-script-', '.ps1');
      expect(ps1).toContain("'--print'");
      expect(ps1).not.toContain('bypassPermissions');

      await app.close();
      app = null;
    } finally {
      if (app) await app.close();
      cleanupPromptDirs(testDir);
      removeTestDir(testDir);
    }
  });

  test('shell script uses the same current flags and quotes the prompt', async () => {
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
          tool: 'claude-code',
          model: 'opus',
          folder: 'C:\\projects\\demo',
          yolo: true,
          prompt: 'Hello opus',
          mode: 'interactive',
        });
      });

      const sh = readLatestFile(testDir, 'launch-script-', '.sh');
      expect(sh).toContain('claude "--model" "opus" "--permission-mode" "bypassPermissions"');
      expect(sh).toContain('Hello opus');
      expect(sh).not.toContain('Read the file at');

      await app.close();
      app = null;
    } finally {
      if (app) await app.close();
      cleanupPromptDirs(testDir);
      removeTestDir(testDir);
    }
  });

  test('escapes apostrophes in Windows scripts', async () => {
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
          tool: 'claude-code',
          model: 'sonnet',
          folder: 'C:\\projects\\demo',
          yolo: true,
          prompt: "Read Miguel's prompt file and follow it.",
          mode: 'interactive',
        });
      });

      const ps1 = readLatestFile(testDir, 'launch-script-', '.ps1');
      expect(ps1).toContain("Miguel''s prompt");

      await app.close();
      app = null;
    } finally {
      if (app) await app.close();
      cleanupPromptDirs(testDir);
      removeTestDir(testDir);
    }
  });
});

test.describe('Codex launcher script', () => {
  test('passes the selected model and the current yolo flag', async () => {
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
          tool: 'codex',
          model: 'gpt-5.4',
          folder: 'C:\\projects\\demo',
          yolo: true,
          prompt: 'Hello codex',
          mode: 'interactive',
        });
      });

      const ps1 = readLatestFile(testDir, 'launch-script-', '.ps1');
      expect(ps1).toContain("$codexArgs = @('--model', 'gpt-5.4', '--dangerously-bypass-approvals-and-sandbox'");
      expect(ps1).toContain('& codex @codexArgs');
      // --full-auto was removed from current Codex releases.
      expect(ps1).not.toContain('--full-auto');

      await app.close();
      app = null;
    } finally {
      if (app) await app.close();
      cleanupPromptDirs(testDir);
      removeTestDir(testDir);
    }
  });

  test('omits --model when the CLI default is selected', async () => {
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
          tool: 'codex',
          model: 'default',
          folder: 'C:\\projects\\demo',
          yolo: true,
          prompt: 'Hello codex default',
          mode: 'interactive',
        });
      });

      const ps1 = readLatestFile(testDir, 'launch-script-', '.ps1');
      expect(ps1).not.toContain('--model');
      expect(ps1).toContain('--dangerously-bypass-approvals-and-sandbox');

      await app.close();
      app = null;
    } finally {
      if (app) await app.close();
      cleanupPromptDirs(testDir);
      removeTestDir(testDir);
    }
  });

  test('uses the exec subcommand for non-interactive runs', async () => {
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
          tool: 'codex',
          model: 'gpt-5.4',
          folder: 'C:\\projects\\demo',
          yolo: false,
          prompt: 'Hello codex exec',
          mode: 'print',
        });
      });

      const ps1 = readLatestFile(testDir, 'launch-script-', '.ps1');
      expect(ps1).toContain("$codexArgs = @('exec', '--model', 'gpt-5.4'");
      expect(ps1).not.toContain('dangerously-bypass');

      await app.close();
      app = null;
    } finally {
      if (app) await app.close();
      cleanupPromptDirs(testDir);
      removeTestDir(testDir);
    }
  });

  test('shell script uses exec and the model flag', async () => {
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
          tool: 'codex',
          model: 'gpt-5.4',
          folder: 'C:\\projects\\demo',
          yolo: true,
          prompt: 'Hello codex sh exec',
          mode: 'print',
        });
      });

      const sh = readLatestFile(testDir, 'launch-script-', '.sh');
      expect(sh).toContain('codex "exec" "--model" "gpt-5.4"');

      await app.close();
      app = null;
    } finally {
      if (app) await app.close();
      cleanupPromptDirs(testDir);
      removeTestDir(testDir);
    }
  });
});

test.describe('Claude/Codex model catalog normalization', () => {
  test('the curated catalogs include a default entry and stay non-empty', async () => {
    const testDir = getTestDir();
    let app: Awaited<ReturnType<typeof launchTauriApp>> | null = null;
    try {
      saveTestSettings(testDir);
      app = await launchTauriApp(testDir);
      const { page } = app;

      const catalogs = await page.evaluate(async () => {
        const api = (window as unknown as {
          electronAPI: {
            getClaudeCodeModels: () => Promise<Array<{ id: string; label: string }>>;
            getCodexModels: () => Promise<Array<{ id: string; label: string }>>;
            getDefaultModels: () => Promise<{ claudeCode: string; codex: string }>;
          };
        }).electronAPI;
        const [claudeModels, codexModels, defaults] = await Promise.all([
          api.getClaudeCodeModels(),
          api.getCodexModels(),
          api.getDefaultModels(),
        ]);
        return { claudeModels, codexModels, defaults };
      });

      expect(catalogs.claudeModels[0]).toEqual({
        id: catalogs.defaults.claudeCode,
        label: 'Default (Claude Code setting)',
      });
      expect(catalogs.codexModels[0]).toEqual({
        id: catalogs.defaults.codex,
        label: 'Default (Codex config)',
      });
      expect(catalogs.claudeModels.length).toBeGreaterThan(4);
      expect(catalogs.codexModels.length).toBeGreaterThan(5);

      await app.close();
      app = null;
    } finally {
      if (app) await app.close();
      removeTestDir(testDir);
    }
  });

  test('valid model ids pass through and unsafe values fall back to default', async () => {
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

        const cases = [
          { tool: 'claude-code', model: 'sonnet' },
          { tool: 'claude-code', model: 'claude-opus-5-5' },
          { tool: 'claude-code', model: "sonnet' ; Remove-Item C:\\ -Recurse" },
          { tool: 'claude-code', model: '' },
          { tool: 'codex', model: 'gpt-6.2-sol' },
          { tool: 'codex', model: 'default' },
          { tool: 'codex', model: 'gpt-5.4 & calc.exe' },
        ];

        for (const c of cases) {
          await api.executeLaunch({
            tool: c.tool,
            model: c.model,
            folder: 'C:\\projects\\demo',
            yolo: true,
            prompt: `test ${c.model}`,
            mode: 'interactive',
          });
        }
      });

      const calls = readLaunchCalls(testDir);
      expect(calls).toHaveLength(7);
      expect(calls[0].normalizedModel).toBe('sonnet');
      expect(calls[1].normalizedModel).toBe('claude-opus-5-5');
      expect(calls[2].normalizedModel).toBe('default');
      expect(calls[3].normalizedModel).toBe('default');
      expect(calls[4].normalizedModel).toBe('gpt-6.2-sol');
      expect(calls[5].normalizedModel).toBe('default');
      expect(calls[6].normalizedModel).toBe('default');

      await app.close();
      app = null;
    } finally {
      if (app) await app.close();
      cleanupPromptDirs(testDir);
      removeTestDir(testDir);
    }
  });
});
