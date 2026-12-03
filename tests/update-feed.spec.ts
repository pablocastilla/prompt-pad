import { test, expect } from '@playwright/test';
import { execFileSync } from 'node:child_process';
import { createHash } from 'node:crypto';
import * as fs from 'node:fs';
import * as http from 'node:http';
import * as os from 'node:os';
import * as path from 'node:path';
import type { AddressInfo } from 'node:net';
import { removeTestDir } from './helpers';
import { launchTauriApp, type TauriAppInstance } from './tauriApp';

const SAMPLE_FEED_XML = `<?xml version="1.0" encoding="UTF-8"?>
<feed xmlns="http://www.w3.org/2005/Atom">
  <title>Release notes from prompt-pad</title>
  <entry>
    <id>tag:github.com,2008:Repository/123/v2.9.0</id>
    <updated>2026-09-10T13:52:54Z</updated>
    <link rel="alternate" type="text/html" href="https://github.com/pablocastilla/prompt-pad/releases/tag/v2.9.0"/>
    <title>v2.9.0</title>
  </entry>
  <entry>
    <id>tag:github.com,2008:Repository/123/v9.0.0-beta.1</id>
    <updated>2026-09-10T13:52:40Z</updated>
    <link rel="alternate" type="text/html" href="https://github.com/pablocastilla/prompt-pad/releases/tag/v9.0.0-beta.1"/>
    <title>v9.0.0-beta.1</title>
  </entry>
  <entry>
    <id>tag:github.com,2008:Repository/123/v2.100.0</id>
    <updated>2026-09-10T13:52:06Z</updated>
    <link rel="alternate" type="text/html" href="https://github.com/pablocastilla/prompt-pad/releases/tag/v2.100.0"/>
    <title>v2.100.0</title>
  </entry>
  <entry>
    <id>tag:github.com,2008:Repository/123/v2.51.0</id>
    <updated>2026-07-08T10:08:57Z</updated>
    <link rel="alternate" type="text/html" href="https://github.com/pablocastilla/prompt-pad/releases/tag/v2.51.0"/>
    <title>v2.51.0</title>
  </entry>
  <entry>
    <id>tag:github.com,2008:Repository/123/main</id>
    <updated>2026-07-08T10:08:57Z</updated>
    <link rel="alternate" type="text/html" href="https://github.com/pablocastilla/prompt-pad/releases/tag/main"/>
    <title>main</title>
  </entry>
</feed>`;

interface MockUpdateServer {
  baseUrl: string;
  requests: string[];
  close: () => Promise<void>;
}

async function startMockUpdateServer(
  handler: (reqPath: string, res: http.ServerResponse) => void,
): Promise<MockUpdateServer> {
  const requests: string[] = [];
  const server = http.createServer((req, res) => {
    const reqPath = new URL(req.url || '/', 'http://127.0.0.1').pathname;
    requests.push(reqPath);
    handler(reqPath, res);
  });
  await new Promise<void>((resolve, reject) => {
    server.once('error', reject);
    server.listen(0, '127.0.0.1', () => resolve());
  });
  const port = (server.address() as AddressInfo).port;
  return {
    baseUrl: `http://127.0.0.1:${port}`,
    requests,
    close: () =>
      new Promise<void>((resolve, reject) => {
        server.closeAllConnections?.();
        server.close((err) => (err ? reject(err) : resolve()));
      }),
  };
}

test.describe('update feed resolution and manifest contract', () => {
  test('picks highest stable tag regardless of feed order and ignores prereleases via real Tauri updater', async () => {
    const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'pp-update-feed-'));
    const installerPath = path.join(dir, 'Prompt-Pad-Setup-2.100.0.exe');
    fs.writeFileSync(installerPath, 'dummy-installer-bytes');
    const ymlPath = path.join(dir, 'latest.yml');
    execFileSync('node', [
      path.join(__dirname, '..', 'scripts', 'generate-update-yml.mjs'),
      '--version', '2.100.0',
      '--file', installerPath,
      '--out', ymlPath,
    ]);
    const ymlContent = fs.readFileSync(ymlPath, 'utf8');

    const mock = await startMockUpdateServer((reqPath, res) => {
      if (reqPath === '/releases.atom') {
        res.writeHead(200, { 'Content-Type': 'application/atom+xml' });
        res.end(SAMPLE_FEED_XML);
        return;
      }
      if (reqPath === '/download/v2.100.0/latest.yml') {
        // Return 404 or valid YAML <= 4.0.0? Returning valid YAML with version 2.100.0 (< 4.0.0) exercises YAML parsing without triggering restart.
        res.writeHead(200, { 'Content-Type': 'text/yaml' });
        res.end(ymlContent);
        return;
      }
      res.writeHead(404);
      res.end('not found');
    });

    let app: TauriAppInstance | null = null;
    try {
      app = await launchTauriApp(dir, {
        env: { PROMPT_PAD_UPDATE_FEED_URL: `${mock.baseUrl}/releases.atom` },
      });

      const ok = await app.page.evaluate(() => window.electronAPI.checkForUpdates());
      expect(ok).toBe(true);

      await expect.poll(() => mock.requests.includes('/releases.atom'), { timeout: 10_000 }).toBe(true);
      await expect.poll(() => mock.requests.includes('/download/v2.100.0/latest.yml'), { timeout: 10_000 }).toBe(true);
      // Must NOT select prerelease v9.0.0-beta.1 or lower versions v2.9.0 / v2.51.0
      expect(mock.requests.some((r) => r.includes('v9.0.0-beta.1'))).toBe(false);
      expect(mock.requests.some((r) => r.includes('v2.51.0'))).toBe(false);
    } finally {
      if (app) await app.close();
      await mock.close();
      removeTestDir(dir);
    }
  });

  test('falls back to /latest/download and emits update:error when feed returns 500 or has no stable tags', async () => {
    const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'pp-update-err-'));
    const mock = await startMockUpdateServer((reqPath, res) => {
      if (reqPath === '/releases.atom') {
        res.writeHead(500);
        res.end('server error');
        return;
      }
      res.writeHead(404);
      res.end('not found');
    });

    let app: TauriAppInstance | null = null;
    try {
      app = await launchTauriApp(dir, {
        env: { PROMPT_PAD_UPDATE_FEED_URL: `${mock.baseUrl}/releases.atom` },
      });

      await app.page.evaluate(() => {
        (window as unknown as { __updateErrors: unknown[] }).__updateErrors = [];
        window.addEventListener('prompt-pad:update-error', (e) => {
          (window as unknown as { __updateErrors: unknown[] }).__updateErrors.push((e as CustomEvent).detail);
        });
      });

      await app.page.evaluate(() => window.electronAPI.checkForUpdates());

      await expect.poll(() => mock.requests.includes('/latest/download/latest.yml'), { timeout: 10_000 }).toBe(true);
      await expect.poll(
        () => app!.page.evaluate(() => (window as unknown as { __updateErrors: Array<{ message: string; detail: string }> }).__updateErrors.length),
        { timeout: 10_000 },
      ).toBeGreaterThan(0);

      const errors = await app.page.evaluate(
        () => (window as unknown as { __updateErrors: Array<{ message: string; detail: string }> }).__updateErrors,
      );
      expect(errors[0].message).toContain('404');
      expect(errors[0].detail).toContain('not been released yet');
    } finally {
      if (app) await app.close();
      await mock.close();
      removeTestDir(dir);
    }
  });

  test('generate-update-yml.mjs generates electron-updater YAML with exact SHA-512 and byte size', () => {
    const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'pp-yml-gen-'));
    try {
      const payload = Buffer.from('prompt-pad-4.0.0-binary-fixture');
      const expectedSha = createHash('sha512').update(payload).digest('base64');
      const exePath = path.join(dir, 'Prompt-Pad-Setup-4.0.0.exe');
      const outPath = path.join(dir, 'latest.yml');
      fs.writeFileSync(exePath, payload);

      execFileSync('node', [
        path.join(__dirname, '..', 'scripts', 'generate-update-yml.mjs'),
        '--version', 'v4.0.0',
        '--file', exePath,
        '--out', outPath,
      ]);

      const yml = fs.readFileSync(outPath, 'utf8');
      expect(yml).toContain('version: 4.0.0');
      expect(yml).toContain('url: Prompt-Pad-Setup-4.0.0.exe');
      expect(yml).toContain(`sha512: ${expectedSha}`);
      expect(yml).toContain(`size: ${payload.length}`);
      expect(yml).toContain('path: Prompt-Pad-Setup-4.0.0.exe');
    } finally {
      removeTestDir(dir);
    }
  });
});
