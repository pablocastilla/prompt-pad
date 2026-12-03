import { invoke } from '@tauri-apps/api/core';
import { listen } from '@tauri-apps/api/event';
import { getCurrentWebview } from '@tauri-apps/api/webview';
import type { ElectronAPI, PromptPadTestBridge } from './types';

function isTauriRuntime(): boolean {
  return typeof window !== 'undefined' && Boolean(window.__TAURI_INTERNALS__);
}

function invokeTauri<T>(command: string, args?: Record<string, unknown>): Promise<T> {
  if (!isTauriRuntime()) {
    return Promise.reject(new Error(`Tauri runtime is not available for command "${command}"`));
  }
  return invoke<T>(command, args);
}

export function createTauriElectronAPI(): ElectronAPI {
  return {
    // Settings
    loadSettings: () => invokeTauri('settings_load'),
    saveSettings: (settings) => invokeTauri('settings_save', { settings }),

    // Phrases
    loadPhrases: () => invokeTauri('phrases_load'),
    savePhrases: (phrases) => invokeTauri('phrases_save', { phrases }),

    // Launches
    loadLaunches: () => invokeTauri('launches_load'),
    saveLaunches: (launches) => invokeTauri('launches_save', { launches }),

    // Launch History
    loadLaunchHistory: () => invokeTauri('launch_history_load'),
    saveLaunchHistory: (entries) => invokeTauri('launch_history_save', { entries }),

    // Session (tab autosave)
    loadSession: () => invokeTauri('session_load'),
    saveSession: (session) => invokeTauri('session_save', { session }),

    // OneDrive
    detectOneDrive: () => invokeTauri('onedrive_detect'),

    // File operations
    saveFile: (filePath, content) => invokeTauri('file_save', { filePath, content }),
    saveFileAs: (content, defaultName) => invokeTauri('file_save_as', { content, defaultName }),
    openFile: () => invokeTauri('file_open'),
    getPromptsDir: () => invokeTauri('file_get_prompts_dir'),

    // Launch
    executeLaunch: (config) => invokeTauri('launch_execute', { config }),
    getOpenCodeModels: () => invokeTauri('models_get_opencode'),
    getCopilotModels: () => invokeTauri('models_get_copilot'),
    getAntigravityModels: () => invokeTauri('models_get_antigravity'),
    getClaudeCodeModels: () => invokeTauri('models_get_claude_code'),
    getCodexModels: () => invokeTauri('models_get_codex'),
    getDefaultModels: () => invokeTauri('models_get_defaults'),
    clearModelCache: () => invokeTauri('models_clear_cache'),

    // Clipboard & file attachments
    readClipboardImage: () => invokeTauri('clipboard_read_image'),
    // WebView2/Tauri has no synchronous IPC; callers fall back to async readClipboardImage().
    clipboardHasImage: () => false,
    pickFiles: () => invokeTauri('file_pick_files'),
    getFileInfo: (filePath) => invokeTauri('file_get_info', { filePath }),
    saveBlob: (bytes, ext) => invokeTauri('file_save_blob', { bytes, ext }),

    // Dialogs & system
    pickFolder: () => invokeTauri('dialog_pick_folder'),
    showWindow: () => (isTauriRuntime() ? invokeTauri('window_show') : Promise.resolve()),
    getLocale: () => invokeTauri('system_locale'),
    getAppVersion: () => invokeTauri('app_version'),

    // Updater
    checkForUpdates: () => invokeTauri('updater_check'),

    // VS Code
    openVsCode: (folder) => invokeTauri('vscode_open', { folder }),

    // Statistics & sessions
    getOpenCodeStats: () => invokeTauri('stats_opencode'),
    getOpenCodeSessions: () => invokeTauri('opencode_sessions_list'),
    dismissOpenCodeSession: (id, turnId) => invokeTauri('opencode_sessions_dismiss', { id, turnId }),
    restoreOpenCodeSessions: () => invokeTauri('opencode_sessions_restore'),
    getAntigravitySessions: () => invokeTauri('antigravity_sessions_list'),
    dismissAntigravitySession: (id, turnId) => invokeTauri('antigravity_sessions_dismiss', { id, turnId }),
    restoreAntigravitySessions: () => invokeTauri('antigravity_sessions_restore'),
    getClaudeSessions: () => invokeTauri('claude_sessions_list'),
    dismissClaudeSession: (id, turnId) => invokeTauri('claude_sessions_dismiss', { id, turnId }),
    restoreClaudeSessions: () => invokeTauri('claude_sessions_restore'),
    getCodexSessions: () => invokeTauri('codex_sessions_list'),
    dismissCodexSession: (id, turnId) => invokeTauri('codex_sessions_dismiss', { id, turnId }),
    restoreCodexSessions: () => invokeTauri('codex_sessions_restore'),
    getOpenCodeInteractions: () => invokeTauri('opencode_interactions_list'),
    replyOpenCodePermission: (requestId, reply, message) =>
      invokeTauri('opencode_interactions_permission_reply', { requestId, reply, message }),
    replyOpenCodeQuestion: (requestId, answers) =>
      invokeTauri('opencode_interactions_question_reply', { requestId, answers }),

    // Mobile sessions (remote server + QR)
    startRemoteSessions: () => invokeTauri('remote_sessions_start'),
    getRemoteSessionsQr: (externalUrl) => invokeTauri('remote_sessions_qr', { externalUrl }),
    sendOpenCodeMessage: (sessionId, text) => invokeTauri('opencode_sessions_send', { sessionId, text }),

    // Git & PRs & pricing
    getPRStats: () => invokeTauri('prs_stats'),
    getPricingData: () => invokeTauri('pricing_get'),
    getGitStatus: (folder) => invokeTauri('git_status', { folder }),
    getGitDiff: (folder, filePath, status) => invokeTauri('git_diff', { folder, filePath, status }),
    notifyDesktop: (payload) => invokeTauri('desktop_notify', payload),
  };
}

function initTauriBridge(): void {
  if (typeof window === 'undefined') return;

  if (!window.electronAPI) {
    window.electronAPI = createTauriElectronAPI();
  }

  const testBridge: PromptPadTestBridge = {
    setTestClockMs: (ms: number | null) => invokeTauri('test_set_clock_ms', { ms }),
    getDesktopNotifications: () => invokeTauri('test_get_desktop_notifications'),
    clearDesktopNotifications: () => invokeTauri('test_clear_desktop_notifications'),
  };
  if (!window.__PROMPT_PAD_TEST__) {
    window.__PROMPT_PAD_TEST__ = testBridge;
  }
  if (!window.__TAURI_TEST__) {
    window.__TAURI_TEST__ = testBridge;
  }

  if (!isTauriRuntime()) return;

  try {
    void getCurrentWebview()
      .onDragDropEvent((event) => {
        const payload = event.payload;
        if (payload.type === 'enter' || payload.type === 'over') {
          window.dispatchEvent(new CustomEvent('prompt-pad:tauri-drag-over', {
            detail: { position: payload.position },
          }));
        } else if (payload.type === 'leave') {
          window.dispatchEvent(new CustomEvent('prompt-pad:tauri-drag-leave'));
        } else if (payload.type === 'drop') {
          window.dispatchEvent(new CustomEvent('prompt-pad:tauri-drop', {
            detail: { paths: payload.paths, position: payload.position },
          }));
        }
      })
      .catch(() => {});
  } catch {
    // Ignore outside a full Tauri webview context
  }

  try {
    void listen('update:available', (event) => {
      window.dispatchEvent(new CustomEvent('prompt-pad:update-available', { detail: event.payload }));
    }).catch(() => {});

    void listen('update:error', (event) => {
      window.dispatchEvent(new CustomEvent('prompt-pad:update-error', { detail: event.payload }));
    }).catch(() => {});
  } catch {
    // Ignore outside a full Tauri event context
  }
}

initTauriBridge();
