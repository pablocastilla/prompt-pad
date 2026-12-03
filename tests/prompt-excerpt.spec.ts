import { test, expect } from '@playwright/test';
import * as fs from 'fs';
import * as os from 'os';
import * as path from 'path';
import { removeTestDir } from './helpers';
import { launchTauriApp, type TauriAppInstance } from './tauriApp';

function getTestDir(): string {
  const dir = path.join(os.tmpdir(), `pp-excerpt-${crypto.randomUUID()}`);
  fs.mkdirSync(dir, { recursive: true });
  return dir;
}

async function runExcerptViaLaunch(
  app: TauriAppInstance,
  testDir: string,
  prompt: string,
  phraseRanges?: Array<{ start: number; end: number }>,
): Promise<{ summary: string; title: string; launchDir: string; text: string }> {
  const existing = new Set(
    fs.readdirSync(testDir).filter(f => f.startsWith('launch-call-') && f.endsWith('.json')),
  );

  const ok = await app.page.evaluate(
    async ({ promptText, ranges }) => {
      return window.electronAPI.executeLaunch({
        tool: 'opencode',
        model: 'opencode/deepseek-v4.1-flash-free',
        folder: 'C:\\tmp\\excerpt-test',
        yolo: false,
        prompt: promptText,
        mode: 'interactive',
        phraseRanges: ranges,
      });
    },
    { promptText: prompt, ranges: phraseRanges },
  );
  expect(ok).toBe(true);

  const created = fs
    .readdirSync(testDir)
    .filter(f => f.startsWith('launch-call-') && f.endsWith('.json') && !existing.has(f));
  expect(created).toHaveLength(1);
  const id = created[0].replace(/^launch-call-/, '').replace(/\.json$/, '');
  const launchDir = path.join(os.tmpdir(), `pp-launch-${id}`);

  const sendPayload = JSON.parse(fs.readFileSync(path.join(launchDir, `pp-send-${id}.json`), 'utf8'));
  const createPayload = JSON.parse(fs.readFileSync(path.join(launchDir, `pp-create-${id}.json`), 'utf8'));
  const text = String(sendPayload.parts[0].text);
  // The prompt-first seed keeps the session title summary in a trailing comment.
  const summaryMatch = text.match(/\| summary: (.*?) -->/);
  const summary = summaryMatch ? summaryMatch[1] : '';
  return { summary, title: String(createPayload.title), launchDir, text };
}

test.describe('promptExcerpt task extractor (Rust Tauri binary)', () => {
  test('skips leading persona and git setup boilerplate paragraphs to extract the core task', async () => {
    const testDir = getTestDir();
    let app: TauriAppInstance | null = null;
    const launchDirs: string[] = [];
    try {
      app = await launchTauriApp(testDir);
      const prompt = [
        'Eres un experto full stack en python, react y azure. Además eres experto en plantas fotovoltaicas y O&M.',
        '',
        'Vete a la rama develop y haz pull para tener lo último.',
        '',
        'puede ser que a partir de 70 no se puedan almacenar más sesiones en la pestaña de sesiones y por eso o se pueden cerrar?',
        '',
        'Itera hasta que lo tengas, prueba toda la funcionalidad con playwright.',
      ].join('\n');

      const result = await runExcerptViaLaunch(app, testDir, prompt);
      const { summary, launchDir } = result;
      launchDirs.push(launchDir);
      expect(result.text.startsWith(prompt)).toBe(true);
      expect(result.text).not.toMatch(/^Read the file at/);
      expect(summary).toContain('puede ser que a partir de 70 no se puedan almacenar más sesiones');
      expect(summary).not.toContain('Eres un experto');
      expect(summary).not.toContain('Vete a la rama develop');
    } finally {
      if (app) await app.close();
      for (const d of launchDirs) removeTestDir(d);
      removeTestDir(testDir);
    }
  });

  test('extracts task from explicit marker like Tarea: or Task:', async () => {
    const testDir = getTestDir();
    let app: TauriAppInstance | null = null;
    const launchDirs: string[] = [];
    try {
      app = await launchTauriApp(testDir);
      const prompt = [
        '# Contexto',
        'Aplicación para gestionar prompts de inteligencia artificial.',
        '',
        '# Tarea: Arreglar el bug de cierre de sesiones en el panel lateral',
        'Actualmente el botón de cerrar no responde cuando hay muchas sesiones.',
      ].join('\n');

      const { summary, launchDir } = await runExcerptViaLaunch(app, testDir, prompt);
      launchDirs.push(launchDir);
      expect(summary).toContain('Arreglar el bug de cierre de sesiones en el panel lateral');
      expect(summary).not.toContain('Aplicación para gestionar');
    } finally {
      if (app) await app.close();
      for (const d of launchDirs) removeTestDir(d);
      removeTestDir(testDir);
    }
  });

  test('strips matching saved phrases from the start of the prompt', async () => {
    const testDir = getTestDir();
    let app: TauriAppInstance | null = null;
    const launchDirs: string[] = [];
    try {
      const cabecera = 'Eres un desarrollador experto en TypeScript y Electron.\nReglas del proyecto: no romper compatibilidad.';
      fs.writeFileSync(path.join(testDir, 'phrases.json'), JSON.stringify([
        { id: 'p1', name: 'Cabecera', content: cabecera, shortcut: '1' },
      ]));
      app = await launchTauriApp(testDir);
      const prompt = cabecera + '\n\nImplementa el soporte para mostrar actividad de Antigravity en tiempo real.';

      const { summary, launchDir } = await runExcerptViaLaunch(app, testDir, prompt);
      launchDirs.push(launchDir);
      expect(summary).toContain('Implementa el soporte para mostrar actividad de Antigravity');
      expect(summary).not.toContain('Eres un desarrollador experto');
    } finally {
      if (app) await app.close();
      for (const d of launchDirs) removeTestDir(d);
      removeTestDir(testDir);
    }
  });

  test('handles single-paragraph prompts, strips quotes, collapses whitespace and truncates with ellipsis', async () => {
    const testDir = getTestDir();
    let app: TauriAppInstance | null = null;
    const launchDirs: string[] = [];
    try {
      app = await launchTauriApp(testDir);

      const single1 = await runExcerptViaLaunch(app, testDir, 'script test');
      launchDirs.push(single1.launchDir);
      expect(single1.summary).toBe('script test');

      const single2 = await runExcerptViaLaunch(app, testDir, 'Fix login bug');
      launchDirs.push(single2.launchDir);
      expect(single2.summary).toBe('Fix login bug');

      const quoted = await runExcerptViaLaunch(app, testDir, 'Fix the "auth" timeout bug\n\nwith extra   spaces\nand newlines');
      launchDirs.push(quoted.launchDir);
      expect(quoted.summary).not.toContain('"');
      expect(quoted.summary).toContain('Fix the auth timeout bug with extra spaces and newlines');

      const long = await runExcerptViaLaunch(app, testDir, 'A'.repeat(250));
      launchDirs.push(long.launchDir);
      expect(long.summary.length).toBeLessThanOrEqual(200);
      expect(long.summary.endsWith('…')).toBe(true);
      expect(long.title.length).toBeLessThanOrEqual(80);
      expect(long.title.endsWith('…')).toBe(true);
    } finally {
      if (app) await app.close();
      for (const d of launchDirs) removeTestDir(d);
      removeTestDir(testDir);
    }
  });

  test('strips phraseRanges at start, middle, multiple spans, and takes priority over phrases.json', async () => {
    const testDir = getTestDir();
    let app: TauriAppInstance | null = null;
    const launchDirs: string[] = [];
    try {
      const cabecera = 'Eres un experto en React.\nReglas: código limpio.';
      fs.writeFileSync(path.join(testDir, 'phrases.json'), JSON.stringify([
        { id: 'p1', name: 'Cabecera', content: cabecera, shortcut: '1' },
      ]));
      app = await launchTauriApp(testDir);

      // Start
      const r1 = await runExcerptViaLaunch(
        app,
        testDir,
        cabecera + '\n\nImplementa el nuevo panel de sesiones.',
        [{ start: 0, end: cabecera.length }],
      );
      launchDirs.push(r1.launchDir);
      expect(r1.summary).toContain('Implementa el nuevo panel de sesiones');
      expect(r1.summary).not.toContain('Eres un experto en React');

      // Middle
      const phrase = 'Prueba siempre con Playwright antes de cerrar.';
      const prefix = 'Arregla el bug del login.\n\n';
      const middlePrompt = prefix + phrase + '\n\nItera hasta que pase todo.';
      const r2 = await runExcerptViaLaunch(
        app,
        testDir,
        middlePrompt,
        [{ start: prefix.length, end: prefix.length + phrase.length }],
      );
      launchDirs.push(r2.launchDir);
      expect(r2.summary).toContain('Arregla el bug del login');
      expect(r2.summary).toContain('Itera hasta que pase todo');
      expect(r2.summary).not.toContain('Prueba siempre con Playwright');

      // Multiple spans
      const phraseA = 'Eres un experto en QA.';
      const phraseB = 'Usa Playwright para las pruebas.';
      const multiPrompt = phraseA + '\n\nArregla el contador de sesiones.\n\n' + phraseB;
      const r3 = await runExcerptViaLaunch(
        app,
        testDir,
        multiPrompt,
        [
          { start: 0, end: phraseA.length },
          { start: multiPrompt.length - phraseB.length, end: multiPrompt.length },
        ],
      );
      launchDirs.push(r3.launchDir);
      expect(r3.summary).toContain('Arregla el contador de sesiones');
      expect(r3.summary).not.toContain('Eres un experto');
      expect(r3.summary).not.toContain('Usa Playwright');

      // Priority over phrases.json when user typed note before phrase
      const priorPrefix = 'Nota previa.\n';
      const priorPrompt = priorPrefix + cabecera + '\n\nArregla el bug de render.';
      const r4 = await runExcerptViaLaunch(
        app,
        testDir,
        priorPrompt,
        [{ start: priorPrefix.length, end: priorPrefix.length + cabecera.length }],
      );
      launchDirs.push(r4.launchDir);
      expect(r4.summary).toContain('Arregla el bug de render');
      expect(r4.summary).not.toContain('Eres un experto en React');

      // Edge-case ranges (empty, clamped out-of-bounds, full-span -> empty summary / fallback "Prompt" title)
      const r5 = await runExcerptViaLaunch(app, testDir, 'hola mundo', [{ start: 4, end: 100 }]);
      launchDirs.push(r5.launchDir);
      expect(r5.summary).toBe('hola');

      const r6 = await runExcerptViaLaunch(app, testDir, 'hola mundo', [{ start: 0, end: 999 }]);
      launchDirs.push(r6.launchDir);
      expect(r6.summary).toBe('');
      expect(r6.title).toBe('Prompt');
    } finally {
      if (app) await app.close();
      for (const d of launchDirs) removeTestDir(d);
      removeTestDir(testDir);
    }
  });
});
