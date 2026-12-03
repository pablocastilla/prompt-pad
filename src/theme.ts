import type { Settings } from './types';

export const VALID_THEMES = ['light', 'dark', 'gaudy', 'cyberpunk'] as const;
export type AppTheme = Settings['theme'];

const THEME_STORAGE_KEY = 'prompt-pad:theme';

/** Normalizes any persisted or unknown theme value to a supported theme ID. */
export function normalizeTheme(value: unknown): AppTheme {
  if (typeof value !== 'string') return 'dark';
  const normalized = value.trim().toLowerCase();
  if (
    normalized === 'light' ||
    normalized === 'dark' ||
    normalized === 'gaudy' ||
    normalized === 'cyberpunk'
  ) {
    return normalized;
  }
  return 'dark';
}

/** Resolves the earliest known theme synchronously before React renders. */
export function getInitialTheme(): AppTheme {
  if (typeof window === 'undefined') return 'dark';
  const fromInit = window.__PROMPT_PAD_INITIAL_THEME__;
  if (fromInit) return normalizeTheme(fromInit);
  const fromAttr = document.documentElement?.getAttribute('data-theme');
  if (fromAttr) return normalizeTheme(fromAttr);
  try {
    const stored = localStorage.getItem(THEME_STORAGE_KEY);
    if (stored) return normalizeTheme(stored);
  } catch {
    // Ignore storage access errors in restricted contexts
  }
  return 'dark';
}

/** Applies the theme attribute, color-scheme meta hint, and localStorage cache. */
export function applyThemeToDocument(value: unknown): AppTheme {
  const theme = normalizeTheme(value);
  if (typeof document !== 'undefined') {
    document.documentElement.setAttribute('data-theme', theme);
    const meta = document.querySelector('meta[name="color-scheme"]');
    if (meta) {
      meta.setAttribute('content', theme === 'light' ? 'light' : 'dark');
    }
  }
  if (typeof window !== 'undefined') {
    window.__PROMPT_PAD_INITIAL_THEME__ = theme;
    try {
      localStorage.setItem(THEME_STORAGE_KEY, theme);
    } catch {
      // Ignore storage access errors
    }
  }
  return theme;
}

/** Smoothly dismisses the pre-hydration startup splash without blocking interaction. */
export function dismissStartupSplash(): void {
  if (typeof document === 'undefined') return;
  document.documentElement.setAttribute('data-startup-ready', 'true');
  const splash = document.getElementById('startup-splash');
  if (!splash) return;
  if (splash.getAttribute('data-state') === 'leaving') return;

  splash.setAttribute('data-state', 'leaving');

  const cleanup = () => {
    splash.remove();
  };

  const animations = typeof splash.getAnimations === 'function' ? splash.getAnimations() : [];
  if (animations.length === 0) {
    cleanup();
    return;
  }

  void Promise.race([
    Promise.allSettled(animations.map(a => a.finished)),
    new Promise<void>(resolve => setTimeout(resolve, 600)),
  ]).then(cleanup);
}
