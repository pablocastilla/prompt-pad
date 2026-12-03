import { test, expect } from '@playwright/test';
import * as path from 'path';
import * as fs from 'fs';
import * as os from 'os';
import { removeTestDir } from './helpers';
import { launchTauriApp, type TauriAppInstance } from './tauriApp';

function getTestDir(): string {
  const dir = path.join(os.tmpdir(), `pp-remote-test-${crypto.randomUUID()}`);
  fs.mkdirSync(dir, { recursive: true });
  return dir;
}

test.describe('Remote sessions URL formatting (Rust Tauri binary)', () => {
  test('formats local fallback and external URLs with active key and QR SVG', async () => {
    const testDir = getTestDir();
    let app: TauriAppInstance | null = null;
    try {
      fs.writeFileSync(path.join(testDir, 'settings.json'), JSON.stringify({
        theme: 'dark',
        language: 'en',
        useOneDrive: false,
      }));
      app = await launchTauriApp(testDir);
      const { port, key } = await app.page.evaluate(() => window.electronAPI.startRemoteSessions());

      // Falls back to local host and port when externalUrl is empty or undefined
      for (const emptyVal of [undefined, '', '   ']) {
        const res = await app.page.evaluate((u) => window.electronAPI.getRemoteSessionsQr(u), emptyVal);
        expect(res.url).toMatch(new RegExp(`^http://(\\d+\\.\\d+\\.\\d+\\.\\d+|127\\.0\\.0\\.1):${port}/\\?key=${key}$`));
        expect(res.qr).toContain('<svg');
      }

      // Domain-only external URL
      const domainRes = await app.page.evaluate(() => window.electronAPI.getRemoteSessionsQr('https://sessions.example.com'));
      expect(domainRes.url).toBe(`https://sessions.example.com/?key=${key}`);

      // Preserves port in external URL
      const portRes = await app.page.evaluate(() => window.electronAPI.getRemoteSessionsQr('http://myserver.org:8443'));
      expect(portRes.url).toBe(`http://myserver.org:8443/?key=${key}`);

      // Preserves trailing slash and paths
      const slashRes = await app.page.evaluate(() => window.electronAPI.getRemoteSessionsQr('https://example.com/sessions/'));
      expect(slashRes.url).toBe(`https://example.com/sessions/?key=${key}`);
      const noSlashRes = await app.page.evaluate(() => window.electronAPI.getRemoteSessionsQr('https://example.com/sessions'));
      expect(noSlashRes.url).toBe(`https://example.com/sessions?key=${key}`);

      // Appends key when existing query params exist
      const queryRes = await app.page.evaluate(() => window.electronAPI.getRemoteSessionsQr('https://example.com/?tag=mobile'));
      expect(queryRes.url).toBe(`https://example.com/?tag=mobile&key=${key}`);

      // Replaces existing key in URL with current active key
      const replaceRes = await app.page.evaluate(() => window.electronAPI.getRemoteSessionsQr('https://example.com/?key=oldkey'));
      expect(replaceRes.url).toBe(`https://example.com/?key=${key}`);

      // Prepends http:// if protocol is omitted
      const noProtoRes = await app.page.evaluate(() => window.electronAPI.getRemoteSessionsQr('example.com:4127'));
      expect(noProtoRes.url).toBe(`http://example.com:4127/?key=${key}`);

      await app.close();
      app = null;
    } finally {
      if (app) await app.close();
      removeTestDir(testDir);
    }
  });
});

test.describe('Remote sessions external URL Playwright integration', () => {
  test('uses external URL for QR and mobile URL display in Sessions panel', async () => {
    const testDir = getTestDir();
    let app: TauriAppInstance | null = null;
    try {
      fs.writeFileSync(path.join(testDir, 'settings.json'), JSON.stringify({
        theme: 'dark',
        language: 'en',
        useOneDrive: false,
        remoteSessionsExternalUrl: 'https://mysessions.example.com:8080',
      }));

      app = await launchTauriApp(testDir);
      const { page } = app;

      // Open Sessions tab via activity bar
      await page.locator('.activity-btn[data-tour-id="sessions"]').click();
      await expect(page.locator('.sessions-panel')).toBeVisible();

      // Click "View on mobile"
      const mobileBtn = page.locator('.sessions-remote button.btn').first();
      await expect(mobileBtn).toBeVisible();
      await mobileBtn.click();

      // Check card is visible
      const card = page.locator('.sessions-remote-card');
      await expect(card).toBeVisible();

      // URL code element should contain external URL and key query param
      const codeEl = card.locator('code');
      await expect(codeEl).toBeVisible();
      const displayedUrl = await codeEl.textContent();
      expect(displayedUrl).toMatch(/^https:\/\/mysessions\.example\.com:8080\/\?key=[a-f0-9]+$/);

      // QR SVG should be generated
      const qrEl = card.locator('.sessions-remote-qr svg');
      await expect(qrEl).toBeVisible();

      // External hint text should be displayed
      await expect(card).toContainText(/Scan the QR with your phone to open the external URL/i);

      // Now change external URL via Settings panel
      await page.locator('.activity-btn[data-tour-id="settings"]').click();
      await expect(page.locator('.settings-panel')).toBeVisible();

      const urlInput = page.locator('#remote-sessions-url');
      await expect(urlInput).toBeVisible();
      await expect(urlInput).toHaveValue('https://mysessions.example.com:8080');

      await urlInput.fill('https://newtunnel.ngrok.app');
      await page.waitForTimeout(200);

      // Reopen Sessions tab
      await page.locator('.activity-btn[data-tour-id="sessions"]').click();
      await expect(page.locator('.sessions-panel')).toBeVisible();

      // The URL should have updated
      const updatedUrl = await card.locator('code').textContent();
      expect(updatedUrl).toMatch(/^https:\/\/newtunnel\.ngrok\.app\/\?key=[a-f0-9]+$/);

      // Clear the URL in Settings and verify it reverts to local LAN IP
      await page.locator('.activity-btn[data-tour-id="settings"]').click();
      await expect(page.locator('.settings-panel')).toBeVisible();
      await urlInput.fill('');
      await page.waitForTimeout(200);

      await page.locator('.activity-btn[data-tour-id="sessions"]').click();
      const revertedUrl = await card.locator('code').textContent();
      expect(revertedUrl).toMatch(/^http:\/\/(\d+\.\d+\.\d+\.\d+|127\.0\.0\.1):\d+\/\?key=[a-f0-9]+$/);
      await expect(card).toContainText(/Scan the QR with your phone \(same Wi-Fi\)/i);

      await app.close();
      app = null;
    } finally {
      if (app) await app.close();
      removeTestDir(testDir);
    }
  });

  test('OneDrive sync is never touched when configuring remote sessions external URL', async () => {
    const testDir = getTestDir();
    let app: TauriAppInstance | null = null;
    try {
      fs.writeFileSync(path.join(testDir, 'settings.json'), JSON.stringify({
        theme: 'dark',
        language: 'en',
        useOneDrive: false,
      }));

      app = await launchTauriApp(testDir);
      const { page } = app;

      await page.locator('.activity-btn[data-tour-id="settings"]').click();
      await expect(page.locator('.settings-panel')).toBeVisible();

      const urlInput = page.locator('#remote-sessions-url');
      await urlInput.fill('https://tunnel.example.com');
      await page.waitForTimeout(200);

      const savedSettings = JSON.parse(fs.readFileSync(path.join(testDir, 'settings.json'), 'utf8'));
      expect(savedSettings.useOneDrive).toBe(false);
      expect(savedSettings.remoteSessionsExternalUrl).toBe('https://tunnel.example.com');

      await app.close();
      app = null;
    } finally {
      if (app) await app.close();
      removeTestDir(testDir);
    }
  });
});
