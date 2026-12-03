import { test, expect } from '@playwright/test';
import { execFileSync } from 'node:child_process';
import { createHash } from 'node:crypto';
import * as fs from 'node:fs';
import * as os from 'os';
import * as path from 'path';
import { removeTestDir } from './helpers';
import { launchTauriApp, type TauriAppInstance } from './tauriApp';

const APP_VERSION: string = JSON.parse(
  fs.readFileSync(path.join(__dirname, '..', 'package.json'), 'utf8'),
).version;

function getTempDir(prefix: string): string {
  const dir = path.join(os.tmpdir(), `${prefix}-${crypto.randomUUID()}`);
  fs.mkdirSync(dir, { recursive: true });
  return dir;
}

test.describe('Rust 4.0.0 migration compatibility', () => {
  test(`getAppVersion() returns ${APP_VERSION}`, async () => {
    const testDir = getTempDir('pp-compat-ver');
    let app: TauriAppInstance | null = null;
    try {
      app = await launchTauriApp(testDir);
      const version = await app.page.evaluate(() => window.electronAPI.getAppVersion());
      expect(version).toBe(APP_VERSION);

      await app.close();
      app = null;
    } finally {
      if (app) await app.close();
      removeTestDir(testDir);
    }
  });

  test('loads legacy v3.x settings, phrases, launches, launch-history, and session without errors', async () => {
    const testDir = getTempDir('pp-compat-v3');
    let app: TauriAppInstance | null = null;
    try {
      // Legacy v3.x settings.json: missing new v4 fields, useOneDrive: true, plus unknown fields
      fs.writeFileSync(
        path.join(testDir, 'settings.json'),
        JSON.stringify({
          theme: 'dark',
          language: 'en',
          useOneDrive: true,
          legacyFlag: 'keep-me',
        }),
      );

      // Legacy v3.x phrases.json: numeric shortcuts (1, 0) and extra unknown fields
      fs.writeFileSync(
        path.join(testDir, 'phrases.json'),
        JSON.stringify([
          { id: 'p1', name: 'Phrase One', content: 'Legacy phrase 1', shortcut: 1, legacyCategory: 'qa' },
          { id: 'p0', name: 'Phrase Zero', content: 'Legacy phrase 0', shortcut: 0, extraTag: true },
        ]),
      );

      // Legacy v3.x launches.json: numeric shortcuts and legacy tool/model/yolo/mode fields
      fs.writeFileSync(
        path.join(testDir, 'launches.json'),
        JSON.stringify([
          {
            id: 'l1',
            name: 'Legacy Launch 1',
            tool: 'opencode2',
            model: 'opencode/minimax-m2.5-free',
            folder: 'C:\\legacy\\proj1',
            yolo: true,
            mode: 'interactive',
            shortcut: 1,
          },
          {
            id: 'l2',
            name: 'Legacy Launch 2',
            tool: 'copilot',
            folder: 'C:\\legacy\\proj2',
            shortcut: 0,
            deprecatedField: 42,
          },
        ]),
      );

      // Legacy v3.x launch-history.json: includes tool: 'opencode2'
      fs.writeFileSync(
        path.join(testDir, 'launch-history.json'),
        JSON.stringify([
          {
            id: 'h1',
            launchId: 'l1',
            launchName: 'Legacy Launch 1',
            tool: 'opencode2',
            model: 'opencode/minimax-m2.5-free',
            prompt: 'Fix legacy bug',
            timestamp: 1_700_000_000_000,
            folder: 'C:\\legacy\\proj1',
            legacyMeta: 'ignored-safely',
          },
        ]),
      );

      // Legacy v3.x session.json: tabs without phraseRanges
      fs.writeFileSync(
        path.join(testDir, 'session.json'),
        JSON.stringify({
          tabs: [
            { id: 'tab-legacy-1', title: 'Legacy Draft', content: 'Restored legacy draft', path: null },
          ],
          activeTabId: 'tab-legacy-1',
        }),
      );

      app = await launchTauriApp(testDir);
      const { page } = app;

      // Verify IPC deserialization
      const [settings, phrases, launches, history, session] = await page.evaluate(async () => {
        return Promise.all([
          window.electronAPI.loadSettings(),
          window.electronAPI.loadPhrases(),
          window.electronAPI.loadLaunches(),
          window.electronAPI.loadLaunchHistory(),
          window.electronAPI.loadSession(),
        ]);
      });

      expect(settings.theme).toBe('dark');
      expect(settings.language).toBe('en');
      expect(settings.openVsCodeShortcutModifier).toBe('ctrl+alt+shift');
      expect(settings.phraseShortcutModifier).toBe('ctrl');
      expect(settings.launchShortcutModifier).toBe('ctrl+shift');

      expect(phrases).toHaveLength(2);
      expect(phrases[0].shortcut).toBe('1');
      expect(phrases[1].shortcut).toBe('0');

      expect(launches).toHaveLength(2);
      expect(launches[0]).toMatchObject({ id: 'l1', name: 'Legacy Launch 1', folder: 'C:\\legacy\\proj1', shortcut: '1' });
      expect(launches[1]).toMatchObject({ id: 'l2', name: 'Legacy Launch 2', folder: 'C:\\legacy\\proj2', shortcut: '0' });

      expect(history).toHaveLength(1);
      expect(history[0]).toMatchObject({ id: 'h1', tool: 'opencode2', prompt: 'Fix legacy bug' });

      expect(session).not.toBeNull();
      expect(session!.tabs[0]).toMatchObject({ id: 'tab-legacy-1', content: 'Restored legacy draft' });

      // Verify UI renders legacy data cleanly
      await expect(page.locator('.editor-textarea')).toContainText('Restored legacy draft');

      await page.locator('.activity-btn').nth(1).click();
      await expect(page.locator('.phrase-item').nth(0).locator('.phrase-shortcut')).toHaveText('Ctrl+1');
      await expect(page.locator('.phrase-item').nth(1).locator('.phrase-shortcut')).toHaveText('Ctrl+0');

      await page.locator('.activity-btn').first().click();
      await expect(page.locator('.launch-list-item').nth(0).locator('.launch-shortcut')).toHaveText('Ctrl+Shift+1');
      await expect(page.locator('.launch-list-item').nth(1).locator('.launch-shortcut')).toHaveText('Ctrl+Shift+0');

      await app.close();
      app = null;
    } finally {
      if (app) await app.close();
      removeTestDir(testDir);
    }
  });

  test('strict OneDrive isolation ignores OneDriveConsumer sentinel even when useOneDrive is true', async () => {
    const testDir = getTempDir('pp-compat-sandbox');
    const sentinelOneDriveRoot = getTempDir('pp-onedrive-sentinel');
    const sentinelPromptPadDir = path.join(sentinelOneDriveRoot, 'Apps', 'PromptPad');
    fs.mkdirSync(sentinelPromptPadDir, { recursive: true });

    let app: TauriAppInstance | null = null;
    try {
      const sentinelSettings = JSON.stringify({ theme: 'gaudy', language: 'es', useOneDrive: true, sentinel: true });
      const sentinelPhrases = JSON.stringify([{ id: 'od-p', name: 'Sentinel', content: 'MUST NOT LOAD', shortcut: '1' }]);
      const sentinelLaunches = JSON.stringify([{ id: 'od-l', name: 'Sentinel Launch', folder: 'C:\\sentinel', shortcut: '1' }]);
      fs.writeFileSync(path.join(sentinelPromptPadDir, 'settings.json'), sentinelSettings);
      fs.writeFileSync(path.join(sentinelPromptPadDir, 'phrases.json'), sentinelPhrases);
      fs.writeFileSync(path.join(sentinelPromptPadDir, 'launches.json'), sentinelLaunches);

      fs.writeFileSync(
        path.join(testDir, 'settings.json'),
        JSON.stringify({ theme: 'light', language: 'en', useOneDrive: true }),
      );
      fs.writeFileSync(
        path.join(testDir, 'phrases.json'),
        JSON.stringify([{ id: 'sb-p', name: 'Sandbox', content: 'Sandbox only', shortcut: '2' }]),
      );
      fs.writeFileSync(
        path.join(testDir, 'launches.json'),
        JSON.stringify([{ id: 'sb-l', name: 'Sandbox Launch', folder: testDir, shortcut: '2' }]),
      );

      app = await launchTauriApp(testDir, {
        env: {
          OneDriveConsumer: sentinelOneDriveRoot,
          OneDrive: sentinelOneDriveRoot,
        },
      });
      const { page } = app;

      // Reads must come from testDir, never from the sentinel OneDrive dir
      const loaded = await page.evaluate(async () => ({
        settings: await window.electronAPI.loadSettings(),
        phrases: await window.electronAPI.loadPhrases(),
        launches: await window.electronAPI.loadLaunches(),
      }));
      expect(loaded.settings.theme).toBe('light');
      expect(loaded.settings.language).toBe('en');
      expect(loaded.phrases.map(p => p.id)).toEqual(['sb-p']);
      expect(loaded.launches.map(l => l.id)).toEqual(['sb-l']);

      // Writes must land in testDir and never touch the sentinel OneDrive dir
      await page.evaluate(async () => {
        await window.electronAPI.saveSettings({
          theme: 'cyberpunk',
          language: 'en',
          useOneDrive: true,
          phraseShortcutModifier: 'ctrl',
          launchShortcutModifier: 'ctrl+shift',
          openVsCodeShortcutModifier: 'ctrl+alt+shift',
        });
        await window.electronAPI.savePhrases([
          { id: 'sb-p2', name: 'Updated', content: 'Written to sandbox', shortcut: '3' },
        ]);
        await window.electronAPI.saveLaunches([
          { id: 'sb-l2', name: 'Updated Launch', folder: 'C:\\sandbox', shortcut: '3' },
        ]);
        await window.electronAPI.saveLaunchHistory([
          {
            id: 'sb-h1',
            launchId: 'sb-l2',
            launchName: 'Updated Launch',
            tool: 'opencode',
            model: 'opencode/deepseek-v4.1-flash-free',
            prompt: 'Sandbox history',
            timestamp: Date.now(),
            folder: 'C:\\sandbox',
          },
        ]);
      });

      await app.close();
      app = null;

      // Verify sentinel OneDrive files are completely untouched and no launch-history.json was created there
      expect(fs.readFileSync(path.join(sentinelPromptPadDir, 'settings.json'), 'utf8')).toBe(sentinelSettings);
      expect(fs.readFileSync(path.join(sentinelPromptPadDir, 'phrases.json'), 'utf8')).toBe(sentinelPhrases);
      expect(fs.readFileSync(path.join(sentinelPromptPadDir, 'launches.json'), 'utf8')).toBe(sentinelLaunches);
      expect(fs.existsSync(path.join(sentinelPromptPadDir, 'launch-history.json'))).toBe(false);

      // Verify sandbox files received the writes
      expect(JSON.parse(fs.readFileSync(path.join(testDir, 'settings.json'), 'utf8')).theme).toBe('cyberpunk');
      expect(JSON.parse(fs.readFileSync(path.join(testDir, 'phrases.json'), 'utf8'))[0].id).toBe('sb-p2');
      expect(JSON.parse(fs.readFileSync(path.join(testDir, 'launches.json'), 'utf8'))[0].id).toBe('sb-l2');
      expect(JSON.parse(fs.readFileSync(path.join(testDir, 'launch-history.json'), 'utf8'))[0].id).toBe('sb-h1');
    } finally {
      if (app) await app.close();
      removeTestDir(testDir);
      removeTestDir(sentinelOneDriveRoot);
    }
  });

  test('scripts/generate-update-yml.mjs generates valid latest.yml and latest-mac.yml for 4.0.0', () => {
    const dir = getTempDir('pp-compat-yml');
    try {
      const scriptPath = path.join(__dirname, '..', 'scripts', 'generate-update-yml.mjs');

      const winBytes = Buffer.from('prompt-pad-windows-installer-4.0.0-payload');
      const winSha = createHash('sha512').update(winBytes).digest('base64');
      const winExe = path.join(dir, 'Prompt-Pad-Setup-4.0.0.exe');
      const winYmlOut = path.join(dir, 'latest.yml');
      fs.writeFileSync(winExe, winBytes);

      execFileSync('node', [
        scriptPath,
        '--version', '4.0.0',
        '--file', winExe,
        '--out', winYmlOut,
      ]);

      const winYml = fs.readFileSync(winYmlOut, 'utf8');
      expect(winYml).toContain('version: 4.0.0');
      expect(winYml).toContain('files:');
      expect(winYml).toContain('  - url: Prompt-Pad-Setup-4.0.0.exe');
      expect(winYml).toContain(`    sha512: ${winSha}`);
      expect(winYml).toContain(`    size: ${winBytes.length}`);
      expect(winYml).toContain('path: Prompt-Pad-Setup-4.0.0.exe');
      expect(winYml).toContain(`sha512: ${winSha}`);
      expect(winYml).toMatch(/releaseDate: '\d{4}-\d{2}-\d{2}T/);

      const macBytes = Buffer.from('prompt-pad-macos-zip-4.0.0-payload');
      const macSha = createHash('sha512').update(macBytes).digest('base64');
      const macZip = path.join(dir, 'Prompt-Pad-4.0.0-mac.zip');
      const macYmlOut = path.join(dir, 'latest-mac.yml');
      fs.writeFileSync(macZip, macBytes);

      execFileSync('node', [
        scriptPath,
        '--version', 'v4.0.0',
        '--file', macZip,
        '--out', macYmlOut,
      ]);

      const macYml = fs.readFileSync(macYmlOut, 'utf8');
      expect(macYml).toContain('version: 4.0.0');
      expect(macYml).toContain('  - url: Prompt-Pad-4.0.0-mac.zip');
      expect(macYml).toContain(`    sha512: ${macSha}`);
      expect(macYml).toContain(`    size: ${macBytes.length}`);
      expect(macYml).toContain('path: Prompt-Pad-4.0.0-mac.zip');
      expect(macYml).toContain(`sha512: ${macSha}`);
    } finally {
      removeTestDir(dir);
    }
  });
});
