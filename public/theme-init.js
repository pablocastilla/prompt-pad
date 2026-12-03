(function () {
  var raw = window.__PROMPT_PAD_INITIAL_THEME__;
  if (!raw) {
    try {
      raw = localStorage.getItem('prompt-pad:theme');
    } catch (_e) {}
  }
  var normalized = typeof raw === 'string' ? raw.trim().toLowerCase() : '';
  var theme =
    normalized === 'light' ||
    normalized === 'dark' ||
    normalized === 'gaudy' ||
    normalized === 'cyberpunk'
      ? normalized
      : 'dark';

  window.__PROMPT_PAD_INITIAL_THEME__ = theme;
  if (document.documentElement) {
    document.documentElement.setAttribute('data-theme', theme);
  }
  var meta = document.querySelector('meta[name="color-scheme"]');
  if (meta) {
    meta.setAttribute('content', theme === 'light' ? 'light' : 'dark');
  }
})();
