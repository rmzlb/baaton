import { describe, it, expect } from 'vitest';
import type { UIMessage } from 'ai';
import {
  AI_SESSION_IDLE_MS,
  AI_SESSION_SCHEMA_VERSION,
  isSessionIdle,
  resolveInitialActiveSessionId,
  upsertActiveSession,
  type StoredChatSession,
} from '../ai-session';
import { shouldAutoContinueAfterApproval } from '../ai-continue';

function userMessage(text: string): UIMessage {
  return {
    id: `m-${Math.random().toString(36).slice(2)}`,
    role: 'user',
    parts: [{ type: 'text', text }],
  };
}

function stored(id: string, updatedAt: number): StoredChatSession {
  return {
    schema_version: AI_SESSION_SCHEMA_VERSION,
    id,
    title: 'Ancienne discussion',
    messages: [userMessage('ADJJ / ABDA')],
    createdAt: updatedAt,
    updatedAt,
  };
}

describe('ai-session lifecycle', () => {
  const now = 1_800_000_000_000;

  it('starts a brand-new draft session on fresh launch / new tab even when recent sessions exist', () => {
    const sessions = [stored('old-7d', now - 7 * 86_400_000), stored('recent-5m', now - 5 * 60_000)];
    const picked = resolveInitialActiveSessionId(sessions, null, now);
    expect(picked).not.toBe('old-7d');
    expect(picked).not.toBe('recent-5m');
  });

  it('resumes the active session on same-tab reload within 30 minutes', () => {
    const sessions = [stored('active-10m', now - 10 * 60_000)];
    const picked = resolveInitialActiveSessionId(sessions, 'active-10m', now);
    expect(picked).toBe('active-10m');
  });

  it('starts fresh when the tab session has been idle >= 30 minutes', () => {
    const sessions = [stored('stale-31m', now - AI_SESSION_IDLE_MS - 60_000)];
    const picked = resolveInitialActiveSessionId(sessions, 'stale-31m', now);
    expect(picked).not.toBe('stale-31m');
    expect(isSessionIdle(now - AI_SESSION_IDLE_MS, now)).toBe(true);
    expect(isSessionIdle(now - AI_SESSION_IDLE_MS + 1_000, now)).toBe(false);
  });

  it('does not persist empty drafts and moves active session to the top on first message', () => {
    const existing = [stored('prev', now - 10_000)];
    expect(upsertActiveSession(existing, 'draft-1', [], 'New Chat', now)).toEqual(existing);

    const updated = upsertActiveSession(existing, 'draft-1', [userMessage('DPEC Libération')], 'DPEC Libération', now);
    expect(updated).toHaveLength(2);
    expect(updated[0].id).toBe('draft-1');
    expect(updated[0].title).toBe('DPEC Libération');
    expect(updated[1].id).toBe('prev');
  });
});

describe('shouldAutoContinueAfterApproval', () => {
  it('returns false when the last message is a new user prompt after old proposals', () => {
    const messages = [
      userMessage('ADJJ'),
      {
        id: 'a1',
        role: 'assistant',
        parts: [
          {
            type: 'tool-propose_issue',
            toolCallId: 'c1',
            state: 'output-available',
            input: { title: 'ADJJ' },
            output: { approved: true },
          },
        ],
      },
      userMessage('dans le menu DPEC du site liberation'),
    ] as unknown as UIMessage[];

    expect(shouldAutoContinueAfterApproval({ messages })).toBe(false);
  });

  it('returns true on partial batch approval (1 approved + 1 cancelled)', () => {
    const messages = [
      userMessage('crée 2 tickets'),
      {
        id: 'a1',
        role: 'assistant',
        parts: [
          {
            type: 'tool-propose_issue',
            toolCallId: 'c1',
            state: 'output-available',
            input: { title: 'A' },
            output: { approved: true },
          },
          {
            type: 'tool-propose_issue',
            toolCallId: 'c2',
            state: 'output-available',
            input: { title: 'B' },
            output: { approved: false },
          },
        ],
      },
    ] as unknown as UIMessage[];

    expect(shouldAutoContinueAfterApproval({ messages })).toBe(true);
  });

  it('returns false when all proposals are cancelled or already executed', () => {
    const allCancelled = [
      {
        id: 'a1',
        role: 'assistant',
        parts: [
          {
            type: 'tool-propose_issue',
            toolCallId: 'c1',
            state: 'output-available',
            output: { approved: false },
          },
        ],
      },
    ] as unknown as UIMessage[];
    expect(shouldAutoContinueAfterApproval({ messages: allCancelled })).toBe(false);

    const alreadyExecuted = [
      {
        id: 'a1',
        role: 'assistant',
        parts: [
          {
            type: 'tool-propose_issue',
            toolCallId: 'c1',
            state: 'output-available',
            output: { approved: true },
          },
          {
            type: 'tool-create_issue',
            toolCallId: 'c2',
            state: 'output-available',
            output: { result: 'Created HLM-299' },
          },
        ],
      },
    ] as unknown as UIMessage[];
    expect(shouldAutoContinueAfterApproval({ messages: alreadyExecuted })).toBe(false);
  });
});
