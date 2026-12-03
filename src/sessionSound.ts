import { useEffect, useRef } from 'react';
import { t } from './i18n';
import { useStore } from './store';
import type { OpenCodeSession, OpenCodeSessionStatus } from './types';

const POLL_MS = 3000;

interface SessionSignals {
  turnId: string;
  status: OpenCodeSessionStatus;
  questions: Set<string>;
  pending: Set<string>;
  announcedPending: Set<string>;
}

type SessionSignalMap = Map<string, SessionSignals>;

export interface SessionNotifications {
  finished: OpenCodeSession[];
  finishedMain: OpenCodeSession[];
  questions: OpenCodeSession[];
}

const TERMINAL_TOOL = new Set(['completed', 'error']);

function isTerminal(status: OpenCodeSessionStatus): boolean {
  return status === 'completed' || status === 'error';
}

export function isMainSession(session: Pick<OpenCodeSession, 'parentId'>): boolean {
  return !session.parentId || session.parentId.trim() === '';
}

function sessionKey(session: OpenCodeSession): string {
  return `${session.source || 'opencode'}:${session.id}`;
}

function sourceDisplayName(source?: OpenCodeSession['source']): string {
  if (source === 'antigravity') return t('sessionsAntigravityBadge');
  if (source === 'claude-code') return t('sessionsClaudeBadge');
  if (source === 'codex') return t('sessionsCodexBadge');
  return 'OpenCode';
}

function folderBasename(directory: string): string {
  const parts = directory.split(/[\\/]/).filter(Boolean);
  return parts[parts.length - 1] || '';
}

/** Tool ids of OpenCode `question` calls that are still waiting for an answer. */
function openQuestionIds(session: OpenCodeSession): string[] {
  return session.activity
    .filter(item => item.type === 'tool' && item.tool === 'question' && !TERMINAL_TOOL.has(item.status || 'pending'))
    .map(item => item.id);
}

/**
 * Non-question tools stuck in `pending` state. They usually fly past it in
 * milliseconds, so a tool still pending across two polls is almost certainly
 * waiting for the user to approve it.
 */
function pendingApprovalIds(session: OpenCodeSession): string[] {
  if (session.status !== 'working') return [];
  return session.activity
    .filter(item => item.type === 'tool' && item.tool !== 'question' && (item.status || 'pending') === 'pending')
    .map(item => item.id);
}

/**
 * Detect the transitions worth a sound: a turn that just reached a terminal
 * state, an open `question`, or a tool waiting for approval. All are
 * transition-based, so state already present when Prompt Pad starts stays silent.
 */
export function detectSessionNotifications(
  known: SessionSignalMap,
  sessions: OpenCodeSession[],
): SessionNotifications {
  const finished: OpenCodeSession[] = [];
  const questions: OpenCodeSession[] = [];
  const seen = new Set<string>();
  for (const session of sessions) {
    const key = sessionKey(session);
    seen.add(key);
    const previous = known.get(key);
    if (isTerminal(session.status) && previous && !isTerminal(previous.status)) {
      finished.push(session);
    }
    const open = openQuestionIds(session);
    const pending = pendingApprovalIds(session);
    const waitingApproval = previous
      ? pending.filter(id => previous.pending.has(id) && !previous.announcedPending.has(id))
      : [];
    if (waitingApproval.length > 0 || (previous && open.some(id => !previous.questions.has(id)))) {
      questions.push(session);
    }
    known.set(key, {
      turnId: session.turnId,
      status: session.status,
      questions: new Set(open),
      pending: new Set(pending),
      announcedPending: new Set([...(previous?.announcedPending ?? []), ...waitingApproval].filter(id => pending.includes(id))),
    });
  }
  for (const id of [...known.keys()]) {
    if (!seen.has(id)) known.delete(id);
  }
  return { finished, finishedMain: finished.filter(isMainSession), questions };
}

let audioContext: AudioContext | null = null;

/**
 * Play a soft chime with the Web Audio API. It needs no bundled asset, works on
 * every platform Electron supports and stays best-effort: any failure (no audio
 * device, blocked context, headless run) is swallowed.
 */
function playNotes(frequencies: number[]): void {
  try {
    const Ctor = window.AudioContext
      || (window as unknown as { webkitAudioContext?: typeof AudioContext }).webkitAudioContext;
    if (!Ctor) return;
    audioContext = audioContext ?? new Ctor();
    if (audioContext.state === 'suspended') void audioContext.resume();
    const start = audioContext.currentTime;
    const master = audioContext.createGain();
    master.gain.value = 1;
    master.connect(audioContext.destination);
    for (const [index, frequency] of frequencies.entries()) {
      const at = start + index * 0.12;
      const oscillator = audioContext.createOscillator();
      const gain = audioContext.createGain();
      oscillator.type = 'sine';
      oscillator.frequency.value = frequency;
      gain.gain.setValueAtTime(0.0001, at);
      gain.gain.exponentialRampToValueAtTime(0.06, at + 0.02);
      gain.gain.exponentialRampToValueAtTime(0.0001, at + 0.3);
      oscillator.connect(gain);
      gain.connect(master);
      oscillator.start(at);
      oscillator.stop(at + 0.32);
    }
  } catch {
    // Audio is a convenience, never a hard requirement.
  }
}

/** Finished / error turn: a gentle E5 → B5 pair. */
export function playSessionSound(): void {
  playNotes([659.25, 987.77]);
}

/** Agent is asking a question: a distinct C5 → G5 pair. */
export function playQuestionSound(): void {
  playNotes([523.25, 783.99]);
}

/**
 * Poll the local sessions in the background and play a soft chime whenever a turn
 * finishes or the agent asks a question, plus show an on-screen notification when
 * a main (non-subagent) chat finishes — even when the sessions board is not open.
 */
export function useSessionSound(soundEnabled: boolean, notificationEnabled = true): void {
  const known = useRef<SessionSignalMap>(new Map());
  const soundEnabledRef = useRef(soundEnabled);
  soundEnabledRef.current = soundEnabled;
  const notificationEnabledRef = useRef(notificationEnabled);
  notificationEnabledRef.current = notificationEnabled;

  useEffect(() => {
    let disposed = false;
    let timer: ReturnType<typeof setTimeout>;
    const poll = async () => {
      try {
        const [opencode, antigravity, claude, codex] = await Promise.allSettled([
          window.electronAPI.getOpenCodeSessions(),
          window.electronAPI.getAntigravitySessions(),
          window.electronAPI.getClaudeSessions(),
          window.electronAPI.getCodexSessions(),
        ]);
        if (disposed) return;
        const sessions = [
          ...(opencode.status === 'fulfilled' ? opencode.value.sessions : []),
          ...(antigravity.status === 'fulfilled' ? antigravity.value.sessions : []),
          ...(claude.status === 'fulfilled' ? claude.value.sessions : []),
          ...(codex.status === 'fulfilled' ? codex.value.sessions : []),
        ];
        const { finished, finishedMain, questions } = detectSessionNotifications(known.current, sessions);
        if (soundEnabledRef.current) {
          if (questions.length > 0) playQuestionSound();
          if (finished.length > 0) playSessionSound();
        }
        if (notificationEnabledRef.current && finishedMain.length > 0) {
          const addSessionNotification = useStore.getState().addSessionNotification;
          for (const session of finishedMain) {
            const source = session.source || 'opencode';
            const status = session.status === 'error' ? 'error' : 'completed';
            const sourceLabel = sourceDisplayName(source);
            const statusLabel = status === 'error' ? t('sessionNotifyError') : t('sessionNotifyDone');
            const title = session.title?.trim() || folderBasename(session.directory) || session.id;
            addSessionNotification({
              sessionId: session.id,
              source,
              status,
              title,
              directory: session.directory || '',
            });
            void window.electronAPI.notifyDesktop?.({
              title: `${sourceLabel} · ${statusLabel}`,
              body: title,
              sessionId: session.id,
              source,
              status,
            }).catch(() => {});
          }
        }
      } catch {
        // The sessions board surfaces database errors; notifications stay silent.
      } finally {
        if (!disposed) timer = setTimeout(poll, POLL_MS);
      }
    };
    void poll();
    return () => { disposed = true; clearTimeout(timer); };
  }, []);
}
