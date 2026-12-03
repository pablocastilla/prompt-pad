import { test, expect } from '@playwright/test';
import * as path from 'path';
import * as fs from 'fs';
import * as os from 'os';
import { execFileSync } from 'child_process';
import { removeTestDir } from './helpers';
import { launchTauriApp, type TauriAppInstance } from './tauriApp';

const TEST_SCRIPT_PREFIX = 'pp-encoding-test-';

function getTempPath(filename: string): string {
  return path.join(os.tmpdir(), filename);
}

function runPS1AndGetOutput(psPath: string): string {
  const outPath = psPath.replace(/\.ps1$/, '-out.txt');
  const psCmd =
    `$ErrorActionPreference = 'Stop'\n` +
    `try { . '${psPath.replace(/'/g, "''")}' *>&1 | Out-File -LiteralPath '${outPath.replace(/'/g, "''")}' -Encoding UTF8 } ` +
    `catch { $_.Exception.Message | Out-File -LiteralPath '${outPath.replace(/'/g, "''")}' -Encoding UTF8 }`;
  const wrapperPath = psPath.replace(/\.ps1$/, '-wrap.ps1');
  try {
    fs.writeFileSync(wrapperPath, '\uFEFF' + psCmd, 'utf-8');
    try {
      execFileSync('powershell.exe', [
        '-NoProfile', '-ExecutionPolicy', 'Bypass', '-File', wrapperPath,
      ], { timeout: 15000 });
    } catch { /* PowerShell may exit non-zero on Set-Location errors */ }
    if (fs.existsSync(outPath)) {
      return fs.readFileSync(outPath, 'utf-8').trim();
    }
    return '';
  } finally {
    try { fs.unlinkSync(wrapperPath); } catch { /* ok */ }
    try { fs.unlinkSync(outPath); } catch { /* ok */ }
  }
}

test.describe('PS1 encoding with BOM', () => {
  test('PS1 file written with BOM preserves accented characters', async () => {
    const id = Date.now().toString();
    const psPath = getTempPath(TEST_SCRIPT_PREFIX + id + '.ps1');

    const accentedDir = 'C:\\Users\\ÁlvaroSánchezFlores\\Desktop\\solución\\visión';
    const accentedModel = 'modelo-con-tildes-áéíóúñ';

    const script = [
      "Set-Location -LiteralPath '" + accentedDir.replace(/'/g, "''") + "'",
      "$args = @('--model', '" + accentedModel.replace(/'/g, "''") + "')",
      "Write-Host 'done'",
    ].join('\n');

    try {
      fs.writeFileSync(psPath, '\uFEFF' + script, 'utf-8');

      expect(fs.existsSync(psPath)).toBe(true);

      const bytes = fs.readFileSync(psPath);
      expect(bytes[0]).toBe(0xEF);
      expect(bytes[1]).toBe(0xBB);
      expect(bytes[2]).toBe(0xBF);

      const content = fs.readFileSync(psPath, 'utf-8');
      expect(content).toContain('ÁlvaroSánchezFlores');
      expect(content).toContain('solución');
      expect(content).toContain('visión');
      expect(content).toContain('modelo-con-tildes-áéíóúñ');
      expect(content).not.toContain('Ã');
    } finally {
      try { fs.unlinkSync(psPath); } catch { /* clean up */ }
    }
  });

  test('PS1 file without BOM would mangle accented characters when read as ANSI', async () => {
    const id = Date.now().toString();
    const psPath = getTempPath(TEST_SCRIPT_PREFIX + id + '-nobom.ps1');

    const accentedDir = 'C:\\Users\\ÁlvaroSánchezFlores\\Desktop\\solución\\visión';

    const script = [
      "Set-Location -LiteralPath '" + accentedDir.replace(/'/g, "''") + "'",
      "Write-Host 'done'",
    ].join('\n');

    try {
      fs.writeFileSync(psPath, script, 'utf-8');

      const bytes = fs.readFileSync(psPath);
      expect(bytes[0]).not.toBe(0xEF);

      const content = fs.readFileSync(psPath, 'utf-8');
      expect(content).toContain('ÁlvaroSánchezFlores');
      expect(content).toContain('solución');
      expect(content).toContain('visión');

      const buffer = fs.readFileSync(psPath);
      const latin1Content = buffer.toString('latin1');
      expect(latin1Content).toContain('Ã');
    } finally {
      try { fs.unlinkSync(psPath); } catch { /* clean up */ }
    }
  });

  test('PS1 with BOM can be verified by PowerShell', async () => {
    if (process.platform !== 'win32') {
      test.skip();
      return;
    }

    const id = Date.now().toString();
    const psPath = getTempPath(TEST_SCRIPT_PREFIX + id + '.ps1');

    const accentedPath = 'C:\\Users\\Público\\Documentos\\información';

    const script = [
      "Write-Output 'Path: " + accentedPath.replace(/'/g, "''") + "'",
    ].join('\n');

    try {
      fs.writeFileSync(psPath, '\uFEFF' + script, 'utf-8');
      const output = runPS1AndGetOutput(psPath);

      expect(output).toContain('información');
      expect(output).not.toContain('informaciÃ³n');
      expect(output).not.toContain('Ã');
    } finally {
      try { fs.unlinkSync(psPath); } catch { /* clean up */ }
    }
  });

  test('all special Spanish characters survive BOM round-trip with PowerShell', async () => {
    if (process.platform !== 'win32') {
      test.skip();
      return;
    }

    const id = Date.now().toString();
    const psPath = getTempPath(TEST_SCRIPT_PREFIX + id + '.ps1');

    const specialChars = 'á é í ó ú ü ñ Á É Í Ó Ú Ü Ñ';
    const script = [
      "Write-Output '" + specialChars + "'",
    ].join('\n');

    try {
      fs.writeFileSync(psPath, '\uFEFF' + script, 'utf-8');
      const output = runPS1AndGetOutput(psPath);

      expect(output).toBe(specialChars);
    } finally {
      try { fs.unlinkSync(psPath); } catch { /* clean up */ }
    }
  });

  test('PS1 with BOM and accented Set-Location does not error on PowerShell parse', async () => {
    if (process.platform !== 'win32') {
      test.skip();
      return;
    }

    const id = Date.now().toString();
    const psPath = getTempPath(TEST_SCRIPT_PREFIX + id + '.ps1');

    const accentedDir = 'C:\\Users\\JoséMariño\\proyectos-código\\aplicación';

    const script = [
      "$dir = '" + accentedDir.replace(/'/g, "''") + "'",
      "Write-Output $dir",
    ].join('\n');

    try {
      fs.writeFileSync(psPath, '\uFEFF' + script, 'utf-8');
      const output = runPS1AndGetOutput(psPath);

      expect(output).toContain('JoséMariño');
      expect(output).toContain('proyectos-código');
      expect(output).toContain('aplicación');
      expect(output).not.toContain('Ã');
    } finally {
      try { fs.unlinkSync(psPath); } catch { /* clean up */ }
    }
  });

  test('BOM-PS1 round-trips the full script structure used by Prompt Pad', async () => {
    if (process.platform !== 'win32') {
      test.skip();
      return;
    }

    const id = Date.now().toString();
    const psPath = getTempPath(TEST_SCRIPT_PREFIX + id + '.ps1');

    const workDir = 'C:\\Users\\MáximoPérez\\Desktop\\solución-IA\\visiom';
    const model = 'opencode/deepseek-v4-pro';
    const message = 'Lee el archivo con tildes y caracteres especiales: áéíóúñ';

    const script = [
      "$workDir = '" + workDir.replace(/'/g, "''") + "'",
      "$model   = '" + model.replace(/'/g, "''") + "'",
      "$message = '" + message.replace(/'/g, "''") + "'",
      "Write-Output ('workDir=' + $workDir)",
      "Write-Output ('model='   + $model)",
      "Write-Output ('message=' + $message)",
    ].join('\n');

    try {
      fs.writeFileSync(psPath, '\uFEFF' + script, 'utf-8');
      const output = runPS1AndGetOutput(psPath);

      expect(output).toContain('workDir=C:\\Users\\MáximoPérez\\Desktop\\solución-IA\\visiom');
      expect(output).toContain('model=opencode/deepseek-v4-pro');
      expect(output).toContain('message=Lee el archivo con tildes y caracteres especiales: áéíóúñ');
      expect(output).not.toContain('Ã');
      expect(output).not.toContain('MÃ¡ximo');
      expect(output).not.toContain('PÃ©rez');
    } finally {
      try { fs.unlinkSync(psPath); } catch { /* clean up */ }
    }
  });

  test('executeLaunch generates OpenCode PS1 script with preserved accents and temp model config', async () => {
    const testDir = fs.mkdtempSync(path.join(os.tmpdir(), 'pp-ps1-tauri-'));
    let app: TauriAppInstance | null = null;
    const launchDirs: string[] = [];
    try {
      app = await launchTauriApp(testDir);

      const ok = await app.page.evaluate(() =>
        window.electronAPI.executeLaunch({
          tool: 'opencode2',
          model: 'opencode/minimax-m2.5-free',
          folder: 'C:\\test\\work\\solución',
          yolo: false,
          prompt: 'Mira a ver qué ha pasado aquí y proponme una solución.',
          mode: 'interactive',
        }),
      );
      expect(ok).toBe(true);

      await app.close();
      app = null;

      const scriptFiles = fs.readdirSync(testDir).filter(f => f.startsWith('launch-script-') && f.endsWith('.ps1'));
      expect(scriptFiles).toHaveLength(1);
      const id = scriptFiles[0].replace(/^launch-script-/, '').replace(/\.ps1$/, '');
      launchDirs.push(path.join(os.tmpdir(), `pp-launch-${id}`));

      const script = fs.readFileSync(path.join(testDir, scriptFiles[0]), 'utf8');
      expect(script).toContain("Set-Location -LiteralPath 'C:\\test\\work\\solución'");
      expect(script).toContain('$env:OPENCODE_CONFIG =');
      expect(script).toContain('pp-model.json');
      expect(script).toContain('--standalone');
      expect(script).toContain('--prompt');
      expect(script).toContain('Mira a ver qué ha pasado aquí y proponme una solución.');
      expect(script).toContain('& $opencodePath @ocArgs');
      expect(script).not.toContain('Ã');
    } finally {
      if (app) await app.close();
      for (const d of launchDirs) removeTestDir(d);
      removeTestDir(testDir);
    }
  });

  test('PowerShell 5.1 Get-Content with -Encoding UTF8 preserves Spanish tildes and avoids Mojibake', async () => {
    if (process.platform !== 'win32') {
      test.skip();
      return;
    }

    const id = Date.now().toString();
    const testJson = getTempPath(TEST_SCRIPT_PREFIX + id + '-payload.json');
    const accentedPrompt = 'Mira a ver qué ha pasado aquí y proponme una solución. Tildes: á é í ó ú ñ Á É Í Ó Ú Ñ';
    const jsonContent = JSON.stringify({ parts: [{ type: 'text', text: accentedPrompt }] });

    // Write UTF-8 without BOM (standard Node fs.writeFileSync output)
    fs.writeFileSync(testJson, jsonContent, 'utf-8');

    const psPath = getTempPath(TEST_SCRIPT_PREFIX + id + '-test.ps1');
    const script = [
      `$utf8Raw = Get-Content -LiteralPath '${testJson.replace(/'/g, "''")}' -Raw -Encoding UTF8`,
      `$parsed = $utf8Raw | ConvertFrom-Json`,
      `Write-Output ('UTF8: ' + $parsed.parts[0].text)`,
      `$ansiRaw = Get-Content -LiteralPath '${testJson.replace(/'/g, "''")}' -Raw`,
      `$bytesAnsi = [Text.Encoding]::UTF8.GetBytes($ansiRaw)`,
      `$mangled = [Text.Encoding]::UTF8.GetString($bytesAnsi) | ConvertFrom-Json`,
      `Write-Output ('MANGLED: ' + $mangled.parts[0].text)`,
    ].join('\n');

    try {
      fs.writeFileSync(psPath, '\uFEFF' + script, 'utf-8');
      const output = runPS1AndGetOutput(psPath);

      // With -Encoding UTF8: Spanish accents survive intact
      expect(output).toContain('UTF8: ' + accentedPrompt);
      expect(output).toContain('qué ha pasado aquí');
      expect(output).toContain('solución');
      expect(output).toContain('á é í ó ú ñ');

      // Without -Encoding UTF8 in PowerShell 5.1: accents are mangled into Mojibake (Ã)
      expect(output).toContain('MANGLED:');
      expect(output).toContain('quÃ');
      expect(output).toContain('aquÃ');
      expect(output).toContain('soluciÃ');
    } finally {
      try { fs.unlinkSync(testJson); } catch { /* clean up */ }
      try { fs.unlinkSync(psPath); } catch { /* clean up */ }
    }
  });
});
