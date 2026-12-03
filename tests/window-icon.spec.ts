import { test, expect } from '@playwright/test';
import * as path from 'path';
import * as fs from 'fs';
import * as os from 'os';
import { execFileSync } from 'child_process';
import { launchTauriApp } from './tauriApp';
import { removeTestDir } from './helpers';

const RESOURCES_DIR = path.join(__dirname, '..', 'resources');
const APP_VERSION: string = JSON.parse(
  fs.readFileSync(path.join(__dirname, '..', 'package.json'), 'utf8'),
).version;
const PACKAGED_WINDOWS_EXE = path.join(
  __dirname,
  '..',
  'src-tauri',
  'target',
  'release',
  'Prompt-Pad.exe',
);

interface WindowsVersionInfo {
  FileDescription: string;
  ProductName: string;
  OriginalFilename: string;
  InternalName: string;
  FileVersion: string;
}

function getTestDir(): string {
  const dir = path.join(os.tmpdir(), `pp-test-${crypto.randomUUID()}`);
  fs.mkdirSync(dir, { recursive: true });
  return dir;
}

function readWindowsVersionInfo(filePath: string): WindowsVersionInfo {
  const escapedPath = filePath.replace(/'/g, "''");
  const output = execFileSync(
    'powershell',
    [
      '-NoProfile',
      '-Command',
      `(Get-Item '${escapedPath}').VersionInfo | Select-Object FileDescription, ProductName, OriginalFilename, InternalName, FileVersion | ConvertTo-Json -Compress`,
    ],
    { encoding: 'utf-8' },
  );

  return JSON.parse(output) as WindowsVersionInfo;
}

test.describe('Window icon', () => {
  test('icon file exists and is not empty', () => {
    const icoPath = path.join(RESOURCES_DIR, 'icon.ico');
    expect(fs.existsSync(icoPath)).toBe(true);
    const stats = fs.statSync(icoPath);
    expect(stats.size).toBeGreaterThan(0);
  });

  test('PNG icon file exists and is not empty', () => {
    const pngPath = path.join(RESOURCES_DIR, 'icon.png');
    expect(fs.existsSync(pngPath)).toBe(true);
    const stats = fs.statSync(pngPath);
    expect(stats.size).toBeGreaterThan(0);
  });

  test('packaged Windows executable is branded instead of Electron', () => {
    test.skip(
      process.platform !== 'win32',
      'Windows executable metadata is only available on Windows.',
    );
    test.skip(
      !fs.existsSync(PACKAGED_WINDOWS_EXE),
      'Run npm run build to generate the packaged executable.',
    );

    const versionInfo = readWindowsVersionInfo(PACKAGED_WINDOWS_EXE);

    expect(versionInfo.ProductName).toBe('Prompt-Pad');
    expect(versionInfo.FileDescription).toBe('Prompt-Pad');
    expect(versionInfo.OriginalFilename).toBe('Prompt-Pad.exe');
    expect(versionInfo.InternalName).toBe('Prompt-Pad');
    const escapedVersion = APP_VERSION.replace(/\./g, '\\.');
    expect(versionInfo.FileVersion).toMatch(new RegExp(`^${escapedVersion}(\\.0)?$`));
  });

  test('app window loads successfully', async () => {
    const testDir = getTestDir();
    let app: Awaited<ReturnType<typeof launchTauriApp>> | null = null;
    try {
      app = await launchTauriApp(testDir);
      const { page } = app;

      const title = await page.title();
      expect(title).toBeDefined();

      const version = await page.evaluate(async () => {
        return (
          window as unknown as { electronAPI: { getAppVersion: () => Promise<string> } }
        ).electronAPI.getAppVersion();
      });
      expect(version).toBe(APP_VERSION);

      await app.close();
      app = null;
    } finally {
      if (app) await app.close();
      removeTestDir(testDir);
    }
  });
});
