import { chromium, Browser, Page } from '@playwright/test';
import { ChildProcess, execFile, spawn } from 'node:child_process';
import * as fs from 'node:fs';
import * as net from 'node:net';
import * as path from 'node:path';

export interface LaunchTauriOptions {
  env?: Record<string, string | undefined>;
  timeoutMs?: number;
}

export interface TauriAppInstance {
  app: Browser;
  page: Page;
  process: ChildProcess;
  cdpPort: number;
  close: () => Promise<void>;
}

export function resolveTauriBinaryPath(): string {
  if (process.env.PROMPT_PAD_BIN) {
    return process.env.PROMPT_PAD_BIN;
  }
  const binaryName = process.platform === 'win32' ? 'Prompt-Pad.exe' : 'Prompt-Pad';
  return path.join(__dirname, '..', 'src-tauri', 'target', 'release', binaryName);
}

async function getFreePort(): Promise<number> {
  return new Promise((resolve, reject) => {
    const server = net.createServer();
    server.unref();
    server.on('error', reject);
    server.listen(0, '127.0.0.1', () => {
      const address = server.address();
      if (!address || typeof address === 'string') {
        server.close();
        reject(new Error('Failed to allocate an ephemeral TCP port'));
        return;
      }
      const { port } = address;
      server.close((err) => {
        if (err) reject(err);
        else resolve(port);
      });
    });
  });
}

async function sleep(ms: number): Promise<void> {
  return new Promise((resolve) => setTimeout(resolve, ms));
}

async function waitForCdpReady(
  port: number,
  child: ChildProcess,
  getLogs: () => string,
  timeoutMs: number,
): Promise<void> {
  const deadline = Date.now() + timeoutMs;
  const versionUrl = `http://127.0.0.1:${port}/json/version`;

  while (Date.now() < deadline) {
    if (child.exitCode !== null) {
      throw new Error(
        `Tauri app exited early with code ${child.exitCode} before CDP became ready.\n${getLogs()}`,
      );
    }

    try {
      const res = await fetch(versionUrl);
      if (res.ok) {
        return;
      }
    } catch {
      // CDP endpoint not listening yet
    }
    await sleep(100);
  }

  throw new Error(
    `Timed out after ${timeoutMs}ms waiting for WebView2 CDP at ${versionUrl}.\n${getLogs()}`,
  );
}

async function findAppPage(browser: Browser, timeoutMs: number): Promise<Page> {
  const deadline = Date.now() + timeoutMs;

  while (Date.now() < deadline) {
    const contexts = browser.contexts();
    for (const ctx of contexts) {
      const pages = ctx.pages();
      const preferred =
        pages.find((p) => {
          const url = p.url();
          return url.includes('tauri.localhost') || url.startsWith('tauri://') || url.includes('localhost');
        }) ?? pages[0];
      if (preferred) {
        return preferred;
      }
    }
    await sleep(100);
  }

  throw new Error('Timed out waiting for Tauri WebView2 page over CDP');
}

async function killProcessTree(child: ChildProcess): Promise<void> {
  if (child.exitCode !== null || child.signalCode !== null) {
    return;
  }

  const exitPromise = new Promise<void>((resolve) => {
    child.once('exit', () => resolve());
    setTimeout(resolve, 3500);
  });

  if (process.platform === 'win32' && child.pid) {
    await new Promise<void>((resolve) => {
      execFile('taskkill', ['/PID', String(child.pid), '/T', '/F'], () => resolve());
    });
  } else {
    try {
      child.kill('SIGTERM');
    } catch {
      // Ignore if already dead
    }
    await sleep(300);
    if (child.exitCode === null && child.signalCode === null) {
      try {
        child.kill('SIGKILL');
      } catch {
        // Ignore if already dead
      }
    }
  }

  await exitPromise;
  // Brief grace period so Windows releases WebView2 profile file locks cleanly
  await sleep(150);
}

export async function launchTauriApp(
  testDir: string,
  opts: LaunchTauriOptions = {},
): Promise<TauriAppInstance> {
  const binaryPath = resolveTauriBinaryPath();
  if (!fs.existsSync(binaryPath)) {
    throw new Error(
      `Compiled Tauri binary not found at ${binaryPath}. Run "npm run build" first.`,
    );
  }

  fs.mkdirSync(testDir, { recursive: true });
  const port = await getFreePort();
  const timeoutMs = opts.timeoutMs ?? 15000;

  const extraBrowserArgs = opts.env?.WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS;
  const webviewArgs = extraBrowserArgs
    ? `${extraBrowserArgs} --remote-debugging-port=${port}`
    : `--remote-debugging-port=${port}`;

  const child = spawn(binaryPath, [], {
    env: {
      ...process.env,
      ...(opts.env ?? {}),
      PROMPT_PAD_TEST_DIR: testDir,
      WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS: webviewArgs,
    },
    stdio: ['ignore', 'pipe', 'pipe'],
  });

  let stdoutBuf = '';
  let stderrBuf = '';
  child.stdout?.on('data', (chunk: Buffer) => {
    stdoutBuf += chunk.toString();
  });
  child.stderr?.on('data', (chunk: Buffer) => {
    stderrBuf += chunk.toString();
  });

  const getLogs = () =>
    [stdoutBuf && `stdout:\n${stdoutBuf}`, stderrBuf && `stderr:\n${stderrBuf}`]
      .filter(Boolean)
      .join('\n');

  let browser: Browser | null = null;
  try {
    await waitForCdpReady(port, child, getLogs, timeoutMs);
    browser = await chromium.connectOverCDP(`http://127.0.0.1:${port}`);
    const page = await findAppPage(browser, timeoutMs);
    await page.waitForLoadState('domcontentloaded');
    await page.waitForFunction(
      () => Boolean((window as unknown as { electronAPI?: unknown }).electronAPI),
      undefined,
      { timeout: timeoutMs },
    );
    // Wait until App's initial async load (settings, launches, phrases, session)
    // has been applied so shortcut/launch tests never race the startup fetch.
    await page.waitForFunction(
      () => document.documentElement.getAttribute('data-startup-ready') === 'true',
      undefined,
      { timeout: timeoutMs },
    );
    await page.evaluate(
      () => new Promise<void>((resolve) => requestAnimationFrame(() => requestAnimationFrame(() => resolve()))),
    );

    let closed = false;
    const close = async () => {
      if (closed) return;
      closed = true;
      await browser?.close().catch(() => {});
      await killProcessTree(child);
    };

    return {
      app: browser,
      page,
      process: child,
      cdpPort: port,
      close,
    };
  } catch (err) {
    await browser?.close().catch(() => {});
    await killProcessTree(child);
    throw err;
  }
}
