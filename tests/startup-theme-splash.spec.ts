import { test, expect } from '@playwright/test';
import * as fs from 'node:fs';
import * as os from 'node:os';
import * as path from 'node:path';
import { removeTestDir } from './helpers';
import { launchTauriApp } from './tauriApp';

function createTempTestDir(prefix: string): string {
  const dir = path.join(os.tmpdir(), `${prefix}-${crypto.randomUUID()}`);
  fs.mkdirSync(dir, { recursive: true });
  return dir;
}

test.describe('Startup theme pre-initialization and splash screen', () => {
  test('starts directly in gaudy theme without flashing black/dark before hydration', async () => {
    const testDir = createTempTestDir('pp-startup-gaudy');
    fs.writeFileSync(
      path.join(testDir, 'settings.json'),
      JSON.stringify({ theme: 'gaudy', language: 'en', useOneDrive: false }),
    );

    let app: Awaited<ReturnType<typeof launchTauriApp>> | null = null;
    try {
      app = await launchTauriApp(testDir);
      const { page } = app;

      // Native initialization_script must have injected gaudy before React/settings_load.
      const initialTheme = await page.evaluate(
        () => (window as unknown as { __PROMPT_PAD_INITIAL_THEME__?: string }).__PROMPT_PAD_INITIAL_THEME__,
      );
      expect(initialTheme).toBe('gaudy');
      await expect(page.locator('html')).toHaveAttribute('data-theme', 'gaudy');
      await expect(page.locator('html')).toHaveAttribute('data-startup-ready', 'true');

      // Splash should finish dismissing cleanly and editor should be interactive.
      await expect(page.locator('#startup-splash')).toHaveCount(0, { timeout: 3000 });
      const editor = page.locator('.editor-textarea');
      await expect(editor).toBeVisible();
      await editor.fill('Gaudy startup test');
      await expect(editor).toHaveText('Gaudy startup test');

      // Verify pre-hydration splash state directly on reload by holding loadSettings.
      await page.addInitScript(() => {
        const win = window as unknown as {
          electronAPI?: { loadSettings: () => Promise<unknown> };
          __releaseSettingsLoad?: () => void;
        };
        const gate = new Promise<void>(resolve => {
          win.__releaseSettingsLoad = resolve;
        });
        let apiRef = win.electronAPI;
        const wrap = (api: typeof apiRef) => {
          if (!api || typeof api.loadSettings !== 'function') return;
          const origLoad = api.loadSettings.bind(api);
          api.loadSettings = async () => {
            await gate;
            return origLoad();
          };
        };
        if (apiRef) {
          wrap(apiRef);
        } else {
          Object.defineProperty(win, 'electronAPI', {
            configurable: true,
            get() {
              return apiRef;
            },
            set(val) {
              apiRef = val;
              wrap(apiRef);
            },
          });
        }
      });

      await page.reload({ waitUntil: 'domcontentloaded' });

      // Even while settings_load is still pending, html and #startup-splash must already be gaudy!
      await expect(page.locator('html')).toHaveAttribute('data-theme', 'gaudy');
      const splash = page.locator('#startup-splash');
      await expect(splash).toBeVisible();
      await expect(splash).toHaveAttribute('data-state', 'loading');

      const splashStyles = await splash.evaluate(el => {
        const cs = getComputedStyle(el);
        return {
          bgColor: cs.backgroundColor,
          bgImage: cs.backgroundImage,
          titleColor: getComputedStyle(el.querySelector('.startup-splash-title')!).color,
        };
      });
      // Must be Gaudy plum (#140418 = rgb(20, 4, 24)) with radial aurora, never dark #09090b.
      expect(splashStyles.bgColor).toBe('rgb(20, 4, 24)');
      expect(splashStyles.bgColor).not.toBe('rgb(9, 9, 11)');
      expect(splashStyles.bgImage).toContain('radial-gradient');
      expect(splashStyles.titleColor).toBe('rgb(255, 244, 210)');

      // Release settings_load and verify splash exits cleanly into the interactive workspace.
      await page.evaluate(() => {
        (window as unknown as { __releaseSettingsLoad?: () => void }).__releaseSettingsLoad?.();
      });
      await expect(page.locator('html')).toHaveAttribute('data-startup-ready', 'true', { timeout: 5000 });
      await expect(splash).toHaveCount(0, { timeout: 3000 });
      await expect(page.locator('.editor-textarea')).toBeVisible();
    } finally {
      if (app) await app.close();
      removeTestDir(testDir);
    }
  });

  for (const tc of [
    { theme: 'light', expectedScheme: 'light', expectedBg: 'rgb(250, 250, 250)' },
    { theme: 'dark', expectedScheme: 'dark', expectedBg: 'rgb(9, 9, 11)' },
    { theme: 'cyberpunk', expectedScheme: 'dark', expectedBg: 'rgb(6, 9, 19)' },
    { theme: 'gaudy', expectedScheme: 'dark', expectedBg: 'rgb(20, 4, 24)' },
  ] as const) {
    test(`pre-initializes ${tc.theme} theme and color-scheme on startup`, async () => {
      const testDir = createTempTestDir(`pp-startup-${tc.theme}`);
      fs.writeFileSync(
        path.join(testDir, 'settings.json'),
        JSON.stringify({ theme: tc.theme, language: 'en', useOneDrive: false }),
      );

      let app: Awaited<ReturnType<typeof launchTauriApp>> | null = null;
      try {
        app = await launchTauriApp(testDir);
        const { page } = app;

        await expect(page.locator('html')).toHaveAttribute('data-theme', tc.theme);
        await expect(page.locator('html')).toHaveAttribute('data-startup-ready', 'true');
        await expect(page.locator('meta[name="color-scheme"]')).toHaveAttribute(
          'content',
          tc.expectedScheme,
        );
        const rootBg = await page.evaluate(() => getComputedStyle(document.documentElement).backgroundColor);
        expect(rootBg).toBe(tc.expectedBg);
        await expect(page.locator('#startup-splash')).toHaveCount(0, { timeout: 3000 });
      } finally {
        if (app) await app.close();
        removeTestDir(testDir);
      }
    });
  }

  test('falls back cleanly to dark theme for legacy or unknown settings without touching OneDrive', async () => {
    const testDir = createTempTestDir('pp-startup-legacy');
    // Legacy v3-style settings missing theme and requesting OneDrive (must stay isolated in test mode)
    fs.writeFileSync(
      path.join(testDir, 'settings.json'),
      JSON.stringify({ language: 'es', useOneDrive: true, theme: 'retired-unknown-theme' }),
    );

    let app: Awaited<ReturnType<typeof launchTauriApp>> | null = null;
    try {
      app = await launchTauriApp(testDir);
      const { page } = app;

      await expect(page.locator('html')).toHaveAttribute('data-theme', 'dark');
      await expect(page.locator('html')).toHaveAttribute('data-startup-ready', 'true');
      await expect(page.locator('#startup-splash')).toHaveCount(0, { timeout: 3000 });
      await expect(page.locator('.editor-textarea')).toBeVisible();
    } finally {
      if (app) await app.close();
      removeTestDir(testDir);
    }
  });

  test('changing theme to gaudy in settings persists for the next cold restart', async () => {
    const testDir = createTempTestDir('pp-startup-restart');
    fs.writeFileSync(
      path.join(testDir, 'settings.json'),
      JSON.stringify({ theme: 'dark', language: 'en', useOneDrive: false }),
    );

    let app: Awaited<ReturnType<typeof launchTauriApp>> | null = null;
    try {
      app = await launchTauriApp(testDir);
      const { page } = app;
      await expect(page.locator('html')).toHaveAttribute('data-theme', 'dark');

      await page.locator('.activity-btn[data-tour-id="settings"]').click();
      await expect(page.locator('.settings-panel')).toBeVisible();
      await page.locator('.theme-card').nth(2).click();
      await expect(page.locator('html')).toHaveAttribute('data-theme', 'gaudy');

      await app.close();
      app = null;

      app = await launchTauriApp(testDir);
      const relaunched = app.page;
      const initialTheme = await relaunched.evaluate(
        () => (window as unknown as { __PROMPT_PAD_INITIAL_THEME__?: string }).__PROMPT_PAD_INITIAL_THEME__,
      );
      expect(initialTheme).toBe('gaudy');
      await expect(relaunched.locator('html')).toHaveAttribute('data-theme', 'gaudy');
      await expect(relaunched.locator('html')).toHaveAttribute('data-startup-ready', 'true');
    } finally {
      if (app) await app.close();
      removeTestDir(testDir);
    }
  });
});
