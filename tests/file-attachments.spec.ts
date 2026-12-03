import { test, expect } from '@playwright/test';
import * as path from 'path';
import * as fs from 'fs';
import * as os from 'os';
import { removeTestDir } from './helpers';
import { launchTauriApp } from './tauriApp';

const RED_PIXEL_PNG_DATA_URL = 'data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAIAAACQd1PeAAAADElEQVQI12P4z8AAAAMAAgH2Qh4cAAAAAElFTkSuQmCC';

function getTestDir(): string {
  const dir = path.join(os.tmpdir(), `pp-test-${crypto.randomUUID()}`);
  fs.mkdirSync(dir, { recursive: true });
  return dir;
}

test.describe('File Attachment feature', () => {
  test('AttachedFilesBar drop zone is present in the editor', async () => {
    const testDir = getTestDir();
    let app: Awaited<ReturnType<typeof launchTauriApp>> | null = null;
    try {
      app = await launchTauriApp(testDir);
      const { page } = app;

      // The drop zone button should be visible
      const dropZone = page.locator('.attach-drop-zone');
      await expect(dropZone).toBeVisible();

      await app.close();
      app = null;
    } finally {
      if (app) await app.close();
      removeTestDir(testDir);
    }
  });

  test('getFileInfo IPC handler returns valid file metadata', async () => {
    const testDir = getTestDir();
    let app: Awaited<ReturnType<typeof launchTauriApp>> | null = null;
    const tmpFile = path.join(os.tmpdir(), `pp-test-attach-${crypto.randomUUID()}.txt`);
    try {
      fs.writeFileSync(tmpFile, 'Hello from attached file', 'utf-8');

      app = await launchTauriApp(testDir);
      const { page } = app;

      // Call getFileInfo through the preload bridge (renderer context)
      const fileInfo = await page.evaluate(async (fp: string) => {
        return (window as unknown as { electronAPI: { getFileInfo: (p: string) => Promise<{ name: string; size: number } | null> } })
          .electronAPI.getFileInfo(fp);
      }, tmpFile);

      expect(fileInfo).not.toBeNull();
      expect(fileInfo?.name).toBe(path.basename(tmpFile));
      expect(fileInfo?.size).toBeGreaterThan(0);

      await app.close();
      app = null;
    } finally {
      if (app) await app.close();
      fs.rmSync(tmpFile, { force: true });
      removeTestDir(testDir);
    }
  });

  test('getFileInfo IPC handler returns metadata for existing files', async () => {
    const testDir = getTestDir();
    let app: Awaited<ReturnType<typeof launchTauriApp>> | null = null;
    try {
      app = await launchTauriApp(testDir);
      const { page } = app;

      // Test with the project package.json
      const pkgPath = path.join(__dirname, '..', 'package.json');

      const info = await page.evaluate(async (fp: string) => {
        return (window as unknown as { electronAPI: { getFileInfo: (p: string) => Promise<{ name: string; size: number } | null> } })
          .electronAPI.getFileInfo(fp);
      }, pkgPath);

      expect(info).not.toBeNull();
      expect(info?.name).toBe('package.json');
      expect(info?.size).toBeGreaterThan(0);

      // Non-existent file returns null
      const missing = await page.evaluate(async (fp: string) => {
        return (window as unknown as { electronAPI: { getFileInfo: (p: string) => Promise<{ name: string; size: number } | null> } })
          .electronAPI.getFileInfo(fp);
      }, '/does/not/exist.txt');
      expect(missing).toBeNull();

      await app.close();
      app = null;
    } finally {
      if (app) await app.close();
      removeTestDir(testDir);
    }
  });

  test('Dragging files over textarea applies file-drag-over style', async () => {
    const testDir = getTestDir();
    let app: Awaited<ReturnType<typeof launchTauriApp>> | null = null;
    try {
      app = await launchTauriApp(testDir);
      const { page } = app;

      const textarea = page.locator('.editor-textarea');
      await expect(textarea).toBeVisible();

      // Simulate dragover with Files type
      await page.evaluate(() => {
        const ta = document.querySelector('.editor-textarea') as HTMLElement;
        const evt = new DragEvent('dragover', { bubbles: true, cancelable: true });
        Object.defineProperty(evt, 'dataTransfer', {
          value: { types: ['Files'], dropEffect: '', effectAllowed: 'all' },
        });
        ta.dispatchEvent(evt);
      });

      // The textarea should gain the file-drag-over class
      await expect(textarea).toHaveClass(/file-drag-over/, { timeout: 3000 });

      await app.close();
      app = null;
    } finally {
      if (app) await app.close();
      removeTestDir(testDir);
    }
  });

  test('AttachedFilesBar drop zone handles drop event', async () => {
    const testDir = getTestDir();
    let app: Awaited<ReturnType<typeof launchTauriApp>> | null = null;
    try {
      app = await launchTauriApp(testDir);
      const { page } = app;

      const bar = page.locator('.attached-files-bar');
      await expect(bar).toBeVisible();

      // Simulate drag-over on the bar
      await page.evaluate(() => {
        const barEl = document.querySelector('.attached-files-bar') as HTMLElement;
        const overEvt = new DragEvent('dragover', { bubbles: true, cancelable: true });
        Object.defineProperty(overEvt, 'dataTransfer', {
          value: { types: ['Files'], dropEffect: '', effectAllowed: 'all' },
        });
        barEl.dispatchEvent(overEvt);
      });

      await expect(bar).toHaveClass(/drag-over/, { timeout: 3000 });

      // Simulate dragleave
      await page.evaluate(() => {
        const barEl = document.querySelector('.attached-files-bar') as HTMLElement;
        barEl.dispatchEvent(new DragEvent('dragleave', { bubbles: true }));
      });

      await expect(bar).not.toHaveClass(/drag-over/, { timeout: 3000 });

      await app.close();
      app = null;
    } finally {
      if (app) await app.close();
      removeTestDir(testDir);
    }
  });

  test('saveBlob IPC handler saves bytes as a temp PNG file', async () => {
    const testDir = getTestDir();
    let app: Awaited<ReturnType<typeof launchTauriApp>> | null = null;
    let savedPath: string | undefined;
    try {
      app = await launchTauriApp(testDir);
      const { page } = app;

      // Minimal 1×1 red PNG (89 bytes) – same bytes that Snipping Tool would produce
      const PNG_1x1 = [
        137,80,78,71,13,10,26,10,0,0,0,13,73,72,68,82,0,0,0,1,0,0,0,1,8,2,0,0,0,
        144,119,83,222,0,0,0,12,73,68,65,84,8,215,99,248,207,192,0,0,0,2,0,1,
        226,33,188,51,0,0,0,0,73,69,78,68,174,66,96,130,
      ];

      const result = await page.evaluate(async (bytes: number[]) => {
        return (window as unknown as {
          electronAPI: { saveBlob: (b: number[], ext: string) => Promise<{ name: string; path: string; size: number } | null> }
        }).electronAPI.saveBlob(bytes, 'png');
      }, PNG_1x1);

      expect(result).not.toBeNull();
      expect(result?.name).toMatch(/^Pasted Image .+\.png$/);
      expect(result?.size).toBeGreaterThan(0);
      expect(result?.path).toMatch(/\.png$/);
      savedPath = result?.path;

      await app.close();
      app = null;
    } finally {
      if (app) await app.close();
      if (savedPath) fs.rmSync(savedPath, { force: true });
      removeTestDir(testDir);
    }
  });

  test('Pasting image clipboard data shows an attached file chip', async () => {
    const testDir = getTestDir();
    let app: Awaited<ReturnType<typeof launchTauriApp>> | null = null;
    let chipPath: string | null = null;
    try {
      app = await launchTauriApp(testDir);
      const { page } = app;

      const textarea = page.locator('.editor-textarea');
      await textarea.click();
      await page.evaluate((dataUrl: string) => {
        const base64 = dataUrl.split(',')[1] ?? '';
        const binary = atob(base64);
        const bytes = new Uint8Array(binary.length);
        for (let i = 0; i < binary.length; i += 1) {
          bytes[i] = binary.charCodeAt(i);
        }

        const blob = new Blob([bytes], { type: 'image/png' });
        const file = new File([blob], 'pasted-image.png', { type: 'image/png' });
        const dataTransfer = new DataTransfer();
        dataTransfer.items.add(file);

        const event = new Event('paste', { bubbles: true, cancelable: true }) as Event & { clipboardData: DataTransfer };
        Object.defineProperty(event, 'clipboardData', { value: dataTransfer });

        const target = document.querySelector('.editor-textarea');
        if (!(target instanceof HTMLElement)) {
          throw new Error('Editor element not found');
        }

        target.dispatchEvent(event);
      }, RED_PIXEL_PNG_DATA_URL);

      const chip = page.locator('.attach-chip').first();
      await expect(chip).toBeVisible({ timeout: 5000 });
      await expect(chip).toContainText('Pasted Image');

      chipPath = await chip.getAttribute('title');

      await app.close();
      app = null;
    } finally {
      if (app) await app.close();
      if (chipPath) fs.rmSync(chipPath, { force: true });
      removeTestDir(testDir);
    }
  });
});
