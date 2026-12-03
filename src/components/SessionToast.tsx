import React from 'react';
import { t } from '../i18n';
import { useStore } from '../store';

function sourceLabel(source: string): string {
  if (source === 'antigravity') return t('sessionsAntigravityBadge');
  if (source === 'claude-code') return t('sessionsClaudeBadge');
  if (source === 'codex') return t('sessionsCodexBadge');
  return 'OpenCode';
}

function folderBasename(directory: string): string {
  const parts = directory.split(/[\\/]/).filter(Boolean);
  return parts[parts.length - 1] || directory;
}

export function SessionToast() {
  const notifications = useStore(s => s.sessionNotifications);
  const removeSessionNotification = useStore(s => s.removeSessionNotification);
  const openSessionsTab = useStore(s => s.openSessionsTab);
  const setFocusedSessionId = useStore(s => s.setFocusedSessionId);

  if (notifications.length === 0) return null;

  return (
    <div className="session-toast-container" aria-live="polite">
      {notifications.map(n => {
        const isError = n.status === 'error';
        const statusText = isError ? t('sessionNotifyError') : t('sessionNotifyDone');
        const folder = n.directory ? folderBasename(n.directory) : '';
        return (
          <div
            key={n.id}
            role="status"
            className={`session-toast session-toast-${n.status}`}
            data-notification-session-id={n.sessionId}
            data-notification-source={n.source}
            data-notification-status={n.status}
            onClick={() => {
              openSessionsTab();
              setFocusedSessionId(n.sessionId);
              removeSessionNotification(n.id);
            }}
          >
            <span className="session-toast-icon" aria-hidden="true">
              {isError ? '!' : '✓'}
            </span>
            <div className="session-toast-body">
              <div className="session-toast-meta">
                <span className="session-toast-source">{sourceLabel(n.source)}</span>
                <span className="session-toast-status">{statusText}</span>
              </div>
              <div className="session-toast-title">{n.title}</div>
              {folder && <div className="session-toast-folder">{folder}</div>}
            </div>
            <button
              type="button"
              className="session-toast-close"
              aria-label={t('dismissNotification')}
              title={t('dismissNotification')}
              onClick={e => {
                e.stopPropagation();
                removeSessionNotification(n.id);
              }}
            >
              ×
            </button>
          </div>
        );
      })}
    </div>
  );
}
