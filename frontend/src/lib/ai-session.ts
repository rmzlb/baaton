/**
 * Shared AI chat session lifecycle & persistence helpers for both
 * `AIAssistant` (sidebar panel) and `AIChat` (`/ai` full page).
 *
 * Aligned with HelmAI Hi:
 * - A fresh browser launch / new tab (no active tab binding in sessionStorage)
 *   starts on a clean empty conversation instead of silently reopening an old
 *   thread.
 * - Reloading the same tab within `AI_SESSION_IDLE_MS` (30 min) preserves the
 *   active conversation so in-progress work is never lost.
 * - Reopening the panel or returning to a pinned tab after >= 30 min idle
 *   automatically starts a fresh conversation while keeping previous ones in
 *   History (and 1-click resumable from the empty state).
 * - Empty drafts are never written to localStorage until a message is sent.
 */
import type { UIMessage } from 'ai';

export interface StoredChatSession {
  schema_version: 2;
  id: string;
  title: string;
  messages: UIMessage[];
  createdAt: number;
  updatedAt: number;
}

export const AI_SESSION_SCHEMA_VERSION = 2 as const;
export const AI_SESSION_IDLE_MS = 30 * 60 * 1000;

export function createSessionId(): string {
  return `${Date.now()}-${Math.random().toString(36).slice(2, 8)}`;
}

export function isSessionIdle(updatedAt: number, now = Date.now()): boolean {
  return !Number.isFinite(updatedAt) || now - updatedAt >= AI_SESSION_IDLE_MS;
}

export function stripHeavyParts(msg: UIMessage): UIMessage {
  return {
    ...msg,
    parts: msg.parts.map((part) => {
      if (!part.type.startsWith('tool-')) return part;
      const toolPart = part as Record<string, unknown>;
      const output = toolPart.output as Record<string, unknown> | undefined;
      if (!output) return part;
      return {
        ...toolPart,
        output: {
          result: output.result,
          summary: output.summary,
          component: output.component,
          approved: output.approved,
          finalValues: output.finalValues,
        },
      } as UIMessage['parts'][number];
    }),
  };
}

export function loadStoredSessions(
  storageKey: string,
  clearedFlagKey: string,
): StoredChatSession[] {
  try {
    const raw = localStorage.getItem(storageKey);
    if (!raw) return [];
    const parsed = JSON.parse(raw);
    if (!Array.isArray(parsed) || parsed.length === 0) return [];
    if (parsed[0]?.schema_version !== AI_SESSION_SCHEMA_VERSION) {
      console.warn('[Baaton AI] Session format outdated, clearing.');
      localStorage.removeItem(storageKey);
      sessionStorage.setItem(clearedFlagKey, '1');
      return [];
    }
    return parsed.filter(
      (s): s is StoredChatSession =>
        Boolean(
          s &&
            typeof s.id === 'string' &&
            Array.isArray(s.messages) &&
            s.messages.length > 0,
        ),
    );
  } catch {
    return [];
  }
}

export function saveStoredSessions(
  storageKey: string,
  sessions: StoredChatSession[],
  maxSessions: number,
): void {
  try {
    const trimmed = sessions
      .filter((s) => s.messages.length > 0)
      .slice(0, maxSessions)
      .map((s) => ({
        ...s,
        schema_version: AI_SESSION_SCHEMA_VERSION,
        messages: s.messages.slice(-80).map(stripHeavyParts),
      }));
    localStorage.setItem(storageKey, JSON.stringify(trimmed));
  } catch {
    // quota exceeded or private mode
  }
}

export function readTabActiveSessionId(tabKey: string): string | null {
  try {
    return sessionStorage.getItem(tabKey);
  } catch {
    return null;
  }
}

export function writeTabActiveSessionId(
  tabKey: string,
  id: string | null,
): void {
  try {
    if (id) sessionStorage.setItem(tabKey, id);
    else sessionStorage.removeItem(tabKey);
  } catch {
    // private mode
  }
}

/**
 * Pick the active session ID on mount:
 * - Same tab reload within 30 min (`tabActiveId` present & non-idle): keep it.
 * - Fresh launch / new tab / >= 30 min idle: return a brand-new draft ID so
 *   `useChat({ id })` stays stable when the user sends their first message.
 */
export function resolveInitialActiveSessionId(
  sessions: StoredChatSession[],
  tabActiveId: string | null,
  now = Date.now(),
): string {
  if (tabActiveId) {
    const existing = sessions.find((s) => s.id === tabActiveId);
    if (
      existing &&
      existing.messages.length > 0 &&
      !isSessionIdle(existing.updatedAt, now)
    ) {
      return existing.id;
    }
  }
  return createSessionId();
}

export function upsertActiveSession(
  sessions: StoredChatSession[],
  activeId: string,
  messages: UIMessage[],
  titleFallback: string,
  now = Date.now(),
): StoredChatSession[] {
  if (messages.length === 0) return sessions;
  const existing = sessions.find((s) => s.id === activeId);
  const next: StoredChatSession = existing
    ? {
        ...existing,
        messages,
        title: existing.title || titleFallback,
        updatedAt: now,
        schema_version: AI_SESSION_SCHEMA_VERSION,
      }
    : {
        schema_version: AI_SESSION_SCHEMA_VERSION,
        id: activeId,
        title: titleFallback,
        messages,
        createdAt: now,
        updatedAt: now,
      };
  return [next, ...sessions.filter((s) => s.id !== activeId)];
}

export function formatRelativeAge(updatedAt: number, now = Date.now()): string {
  const diffSec = Math.max(0, Math.floor((now - updatedAt) / 1000));
  if (diffSec < 60) return "à l'instant";
  const diffMin = Math.floor(diffSec / 60);
  if (diffMin < 60) return `il y a ${diffMin} min`;
  const diffHours = Math.floor(diffMin / 60);
  if (diffHours < 24) return `il y a ${diffHours}h`;
  const diffDays = Math.floor(diffHours / 24);
  return `il y a ${diffDays}j`;
}
