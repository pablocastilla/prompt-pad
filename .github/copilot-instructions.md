# Prompt Pad – Copilot Instructions

## Project overview

**Prompt Pad** is a cross-platform desktop app (Windows & macOS) built with **Tauri v2 + Rust (Edition 2024) + React + TypeScript**.  
It lets developers write, organise, and fire AI prompts directly to **OpenCode**, **GitHub Copilot CLI**, **Claude Code**, **Codex**, and **Antigravity** from a native WebView2 / WKWebView window.

---

## Tech stack

| Layer | Library / Tool | Version |
|---|---|---|
| Native shell | Tauri | 2 |
| Backend language | Rust (latest stable) | Edition 2024 |
| UI | React | 18 |
| Frontend language | TypeScript | 5 |
| State | Zustand | 5 |
| Bundler | Vite | 6 |
| SQLite | rusqlite (bundled) | 0.43 |
| Mobile HTTP server | Axum | 0.8 |
| Packaging | Tauri Bundler (NSIS / DMG) | 2 |
| Package managers | npm + Cargo | – |

---

## Folder structure

```
src-tauri/        Rust + Tauri v2 backend
  src/
    lib.rs        Tauri builder, command registration, WebView2 test profile setup
    main.rs       Binary entry point (Prompt-Pad)
    app_state.rs  AppState & PROMPT_PAD_TEST_DIR isolation
    types.rs      Shared Rust serde types (matching src/types.ts)
    session_types.rs  Session & interaction Rust types
    storage.rs    Atomic JSON I/O, settings/phrases/launches/history/session, OneDrive sync
    models.rs     Provider model discovery, caching, mocks, models.dev pricing
    files_clipboard.rs  File open/save, dialogs, clipboard image (arboard + image)
    git_prs.rs    Git status/diff & GitHub PR stats
    updater.rs    GitHub Releases atom feed & latest.yml / latest-mac.yml updater
    launcher.rs & launcher_scripts.rs  Terminal launch execution & .ps1/.sh builders
    opencode_api.rs  OpenCode v1/v2 HTTP client
    opencode_sessions.rs, antigravity_sessions.rs, cli_sessions.rs  Read-only session readers
    remote_server.rs  Axum mobile sessions server & QR code generator
  Cargo.toml      Rust Edition 2024 crate manifest
  tauri.conf.json Tauri v2 app, window, and bundler configuration
  capabilities/   Tauri v2 ACL capabilities
  nsis/hooks.nsh  NSIS pre/post-install hooks (cleans stale Electron v3 files)
src/              React frontend
  tauriBridge.ts  Maps window.electronAPI to Tauri invoke()/listen() + drag-drop events
  main.tsx        Entry point (imports tauriBridge.ts before App)
  components/     All UI components
  store.ts        Zustand global state
  types.ts        Shared TypeScript types + ElectronAPI interface
  i18n.ts         English / Spanish translations (flat key-value)
  App.tsx         Root component, startup effects, session restore
  App.css         All styles (CSS custom properties, 4 themes)
scripts/          generate-update-yml.mjs (latest.yml / latest-mac.yml generator)
resources/        icon.png (2048×2048, transparent background)
```

---

## Architecture rules

### IPC bridge (Rust / Tauri ↔ React)
- All frontend IPC goes through `window.electronAPI` implemented in `src/tauriBridge.ts` using `@tauri-apps/api/core` (`invoke`) and `@tauri-apps/api/event` (`listen`), typed in `src/types.ts` (`ElectronAPI` interface).
- New IPC commands must be: implemented as `#[tauri::command]` in `src-tauri/src/`, registered in `tauri::generate_handler![...]` in `src-tauri/src/lib.rs`, mapped in `src/tauriBridge.ts` (note Tauri automatically maps Rust `snake_case` parameters to JS `camelCase` keys), and typed on `ElectronAPI` in `src/types.ts`.
- Never use synchronous IPC (`clipboardHasImage()` returns `false`; callers use async `readClipboardImage()`).

### State management
- Single Zustand store in `src/store.ts`.
- All async side-effects (file I/O, IPC) happen in React `useEffect` hooks or event handlers, **not** inside the store.

### File I/O & Test Isolation
- All writes use `atomic_write()` (write to `.tmp` then rename) to prevent data corruption.
- Local data directory: `~/.prompt-pad/`
- OneDrive sync directory (when enabled): `%OneDrive%/Apps/PromptPad/` (Win) or `~/Library/CloudStorage/OneDrive-Personal/Apps/PromptPad/` (mac).
- `settings.json` is **always** stored locally; only `phrases.json`, `launches.json`, and `launch-history.json` move to OneDrive.
- On first OneDrive enable, local files are **migrated** automatically (copy, then the new path is used).
- When `PROMPT_PAD_TEST_DIR` is set, all app data, WebView2 `data_directory`, and session database discovery are strictly isolated to that directory and OneDrive sync is always bypassed.

### Session autosave
- Tab state (title, content, path, phraseRanges) is saved to `~/.prompt-pad/session.json` via a **600 ms debounce** whenever `tabs` or `activeTabId` changes.
- On startup, `App.tsx` restores the session after loading settings/phrases/launches.

### Models
- Dynamic provider lists and curated catalogs live in `src-tauri/src/models.rs` and `src/types.ts`.
- Always sanitize/normalize model IDs at the IPC boundary.

---

## Internationalisation

- Translations live in `src/i18n.ts` as a `{ en: {...}, es: {...} }` constant.
- Both `en` and `es` keys **must be kept in sync** (same keys, same order).
- Use `t('key')` everywhere; never hardcode UI strings.
- Language auto-detects from the `system_locale` Tauri command; manual override stored in `settings.json`.

---

## Theming

Four themes controlled by `data-theme` attribute on `<html>`: `light`, `dark`, `gaudy`, `cyberpunk`.  
All colours are CSS custom properties defined in `App.css`. Never use hard-coded colours in components.

---

## Build & run commands

```bash
npm run dev             # Dev mode (Vite + Tauri window)
npm run build:frontend  # Compile TS + Vite frontend bundle
npm run build           # Compile TS + Vite + Rust release binary
npm run test:rust       # Run Rust unit tests
npm test                # Run Playwright tests
npm run dist:win        # Build Windows NSIS installer
npm run dist:mac        # Build macOS .dmg + .app bundle
```

---

## Key data types (src/types.ts & src-tauri/src/types.rs)

```typescript
Tab          { id, title, content, path, dirty, lastSavedAt, attachedFiles, phraseRanges }
Phrase       { id, name, content, shortcut? }
LaunchConfig { id, name, folder, shortcut? }
Settings     { theme, language, useOneDrive?, sessionSoundEnabled?, pinnedModels?, ... }
SessionData  { tabs: Pick<Tab, 'id'|'title'|'content'|'path'|'phraseRanges'>[], activeTabId }
```

---

## Coding conventions

- **English** for all code, comments, and commit messages.
- **Conventional commits**: `feat:`, `fix:`, `refactor:`, `chore:`, etc.
- No default exports except for the root `App` component.
- CSS class names follow BEM-light: `block`, `block-element`, `block--modifier`.
- No inline styles except for truly dynamic values.
- Security: validate/sanitize all data arriving through IPC (model ids, file paths) before use.
