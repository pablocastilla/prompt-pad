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
    ...overrides,
  };
  fs.writeFileSync(path.join(testDir, 'settings.json'), JSON.stringify(settings, null, 2));
}

function saveLaunches(testDir: string, launches: unknown[]) {
  fs.writeFileSync(path.join(testDir, 'launches.json'), JSON.stringify(launches, null, 2));
}

function readLaunchCalls(testDir: string): Array<Record<string, unknown>> {
  const files = fs.readdirSync(testDir).filter(f => f.startsWith('launch-call-') && f.endsWith('.json'));
  return files
    .map(f => JSON.parse(fs.readFileSync(path.join(testDir, f), 'utf-8')))
    .sort((a, b) => String(a.id ?? '').localeCompare(String(b.id ?? '')));
}

function readLaunchScripts(testDir: string): string[] {
  const files = fs.readdirSync(testDir).filter(f => f.startsWith('launch-script-') && f.endsWith('.ps1'));
  return files.map(f => fs.readFileSync(path.join(testDir, f), 'utf-8'));
}

test.describe('Launch with accented folder paths', () => {
  test('folder path with Spanish accents is preserved in launch call', async () => {
    const testDir = getTestDir();
    let app: Awaited<ReturnType<typeof launchTauriApp>> | null = null;
    try {
      saveTestSettings(testDir);
      saveLaunches(testDir, [
        { id: 'acc1', name: 'Proyecto con Tildes', folder: 'C:\\Users\\José\\Desktop\\solución\\visión' },
      ]);

      app = await launchTauriApp(testDir);
      const { page } = app;
      await page.waitForTimeout(300);

      await page.locator('.activity-btn').first().click();
      await page.waitForTimeout(200);

      const editor = page.locator('.editor-textarea');
      await editor.fill('probando con acentos: á é í ó ú ñ');

      const launchItem = page.locator('.launch-list-item').first();
      await launchItem.dblclick();
      await page.waitForTimeout(300);

      await expect(page.locator('.provider-picker-list')).toBeVisible({ timeout: 5000 });

      await page.locator('.provider-picker-list .provider-picker-item[data-provider="claude-code"]').click();
      await expect(page.locator('.model-picker-list')).toBeVisible({ timeout: 5000 });
      await page.locator('.model-picker-list .model-picker-item').first().click();
      await expect(page.locator('.model-picker-overlay')).not.toBeVisible({ timeout: 5000 });
      await page.waitForTimeout(500);

      const calls = readLaunchCalls(testDir);
      expect(calls.length).toBeGreaterThan(0);

      const lastCall = calls[calls.length - 1];
      expect(lastCall.folder).toBe('C:\\Users\\José\\Desktop\\solución\\visión');
      expect(lastCall.prompt).toContain('probando con acentos: á é í ó ú ñ');
      expect(String(lastCall.folder)).not.toContain('Ã');
      expect(String(lastCall.prompt)).not.toContain('Ã');

      await app.close();
      app = null;
    } finally {
      if (app) await app.close();
      removeTestDir(testDir);
    }
  });

  test('all special Spanish characters survive round-trip through launch call', async () => {
    const testDir = getTestDir();
    let app: Awaited<ReturnType<typeof launchTauriApp>> | null = null;
    try {
      saveTestSettings(testDir);
      saveLaunches(testDir, [
        { id: 'acc2', name: 'Prueba Ñandú', folder: 'C:\\Users\\MáximoPérez\\Documentos\\aplicación-niño\\cañón' },
      ]);

      app = await launchTauriApp(testDir);
      const { page } = app;
      await page.waitForTimeout(300);

      await page.locator('.activity-btn').first().click();
      await page.waitForTimeout(200);

      const editor = page.locator('.editor-textarea');
      await editor.fill('Prueba con caracteres ñ ü Á É Í Ó Ú');

      const launchItem = page.locator('.launch-list-item').first();
      await launchItem.dblclick();
      await page.waitForTimeout(300);

      await expect(page.locator('.provider-picker-list')).toBeVisible({ timeout: 5000 });

      await page.locator('.provider-picker-list .provider-picker-item[data-provider="claude-code"]').click();
      await expect(page.locator('.model-picker-list')).toBeVisible({ timeout: 5000 });
      await page.locator('.model-picker-list .model-picker-item').first().click();
      await expect(page.locator('.model-picker-overlay')).not.toBeVisible({ timeout: 5000 });
      await page.waitForTimeout(500);

      const calls = readLaunchCalls(testDir);
      expect(calls.length).toBeGreaterThan(0);

      const lastCall = calls[calls.length - 1];
      expect(lastCall.folder).toBe('C:\\Users\\MáximoPérez\\Documentos\\aplicación-niño\\cañón');
      expect(String(lastCall.folder)).not.toContain('Ã');
      expect(String(lastCall.prompt)).not.toContain('Ã');

      await app.close();
      app = null;
    } finally {
      if (app) await app.close();
      removeTestDir(testDir);
    }
  });

  test('prompt content with accents is preserved regardless of folder path', async () => {
    const testDir = getTestDir();
    let app: Awaited<ReturnType<typeof launchTauriApp>> | null = null;
    try {
      saveTestSettings(testDir);
      saveLaunches(testDir, [
        { id: 'acc3', name: 'Normal Folder', folder: 'C:\\projects\\normal' },
      ]);

      app = await launchTauriApp(testDir);
      const { page } = app;
      await page.waitForTimeout(300);

      await page.locator('.activity-btn').first().click();
      await page.waitForTimeout(200);

      const accentedPrompt = 'Lee el archivo "instrucción.txt" y refactoriza el método leerDatosÚnicos';
      const editor = page.locator('.editor-textarea');
      await editor.fill(accentedPrompt);

      const launchItem = page.locator('.launch-list-item').first();
      await launchItem.dblclick();
      await page.waitForTimeout(300);

      await expect(page.locator('.provider-picker-list')).toBeVisible({ timeout: 5000 });

      await page.locator('.provider-picker-list .provider-picker-item[data-provider="claude-code"]').click();
      await expect(page.locator('.model-picker-list')).toBeVisible({ timeout: 5000 });
      await page.locator('.model-picker-list .model-picker-item').first().click();
      await expect(page.locator('.model-picker-overlay')).not.toBeVisible({ timeout: 5000 });
      await page.waitForTimeout(500);

      const calls = readLaunchCalls(testDir);
      expect(calls.length).toBeGreaterThan(0);

      const lastCall = calls[calls.length - 1];
      expect(lastCall.prompt).toContain('instrucción');
      expect(lastCall.prompt).toContain('leerDatosÚnicos');
      expect(String(lastCall.prompt)).not.toContain('Ã');

      await app.close();
      app = null;
    } finally {
      if (app) await app.close();
      removeTestDir(testDir);
    }
  });

  test('OpenCode launch preserves accents in prompt and scripts with UTF8 encoding', async () => {
    const testDir = getTestDir();
    let app: Awaited<ReturnType<typeof launchTauriApp>> | null = null;
    try {
      saveTestSettings(testDir);
      saveLaunches(testDir, [
        { id: 'acc4', name: 'OpenCode con Tildes', folder: 'C:\\Users\\José\\proyectos\\solución' },
      ]);

      app = await launchTauriApp(testDir);
      const { page } = app;
      await page.waitForTimeout(300);

      await page.locator('.activity-btn').first().click();
      await page.waitForTimeout(200);

      const accentedPrompt = 'Mira a ver qué ha pasado aquí y proponme una solución. Tildes: á é í ó ú ñ';
      const editor = page.locator('.editor-textarea');
      await editor.fill(accentedPrompt);

      const launchItem = page.locator('.launch-list-item').first();
      await launchItem.dblclick();
      await page.waitForTimeout(300);

      await expect(page.locator('.provider-picker-list')).toBeVisible({ timeout: 5000 });

      await page.locator('.provider-picker-list .provider-picker-item[data-provider="opencode"]').click();
      await expect(page.locator('.model-picker-list')).toBeVisible({ timeout: 5000 });

      // Click the first model in the list to trigger launch
      await page.locator('.model-picker-item').first().click();
      await expect(page.locator('.model-picker-overlay')).not.toBeVisible({ timeout: 5000 });
      await page.waitForTimeout(500);

      const calls = readLaunchCalls(testDir);
      expect(calls.length).toBeGreaterThan(0);

      const lastCall = calls[calls.length - 1];
      expect(lastCall.folder).toBe('C:\\Users\\José\\proyectos\\solución');
      expect(lastCall.prompt).toBe(accentedPrompt);
      expect(String(lastCall.folder)).not.toContain('Ã');
      expect(String(lastCall.prompt)).not.toContain('Ã');

      const scripts = readLaunchScripts(testDir);
      expect(scripts.length).toBeGreaterThan(0);
      const lastScript = scripts[scripts.length - 1];
      expect(lastScript).toContain("Set-Location -LiteralPath 'C:\\Users\\José\\proyectos\\solución'");
      expect(lastScript).toContain("$ocArgs = @('--standalone', '--prompt'");
      expect(lastScript).toContain(accentedPrompt);
      expect(lastScript).toContain("| summary: Mira a ver qué ha pasado aquí y proponme una solución. Tildes: á é í ó ú ñ -->");
      expect(lastScript).not.toContain('Ã');

      await app.close();
      app = null;
    } finally {
      if (app) await app.close();
      removeTestDir(testDir);
    }
  });
});
