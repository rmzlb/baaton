/**
 * AIAssistant — Right sidebar AI panel using AI Elements SDK.
 *
 * Same rendering quality as /ai (AIChat) but in a sidebar form factor.
 * Uses: Conversation, Message, MessageResponse, PromptInput, Shimmer, Suggestions.
 */

import { useRef, useEffect, useCallback, useState, useMemo, memo } from 'react';
import { useQuery, useQueryClient } from '@tanstack/react-query';
import {
  Sparkles, Trash2, Bot, Copy, Check, RefreshCw, ThumbsUp, ThumbsDown,
  Plus, MessageSquare, PanelRightClose, AlertCircle, History,
  LayoutDashboard, Inbox, PlusCircle, CalendarDays, FileText, TrendingUp,
} from 'lucide-react';
import { useAuth } from '@clerk/clerk-react';
import { useChat } from '@ai-sdk/react';
import { DefaultChatTransport } from 'ai';
import type { UIMessage } from 'ai';
import { shouldAutoContinueAfterApproval } from '@/lib/ai-continue';
import {
  createSessionId,
  formatRelativeAge,
  isSessionIdle,
  loadStoredSessions,
  readTabActiveSessionId,
  resolveInitialActiveSessionId,
  saveStoredSessions,
  upsertActiveSession,
  writeTabActiveSessionId,
  type StoredChatSession,
} from '@/lib/ai-session';
import { useUIStore } from '@/stores/ui';
import { useNotificationStore } from '@/stores/notifications';
import { useApi } from '@/hooks/useApi';
import { useTranslation } from '@/hooks/useTranslation';
import { TOOL_SCHEMAS } from '@/lib/ai-skills';
import { cn } from '@/lib/utils';
import {
  Conversation,
  ConversationContent,
  ConversationScrollButton,
} from '@/components/ai-elements/conversation';
import {
  Message,
  MessageContent,
  MessageResponse,
  MessageActions,
  MessageAction,
} from '@/components/ai-elements/message';
import {
  PromptInput,
  PromptInputTextarea,
  PromptInputFooter,
  PromptInputSubmit,
} from '@/components/ai-elements/prompt-input';
import { Shimmer } from '@/components/ai-elements/shimmer';
import { Reasoning, ReasoningTrigger, ReasoningContent } from '@/components/ai-elements/reasoning';
import { Suggestions, Suggestion } from '@/components/ai-elements/suggestion';
import { ToolPartRenderer } from '@/components/ai/ToolPartRenderer';
import { BatchConfirmation } from '@/components/ai/BatchConfirmation';
import { makeThinkingMessage } from '@/lib/ai-thinking';

// ─── Helpers ────────────────────────────────────

const PROPOSE_TOOLS = ['propose_issue', 'propose_update_issue', 'propose_bulk_update', 'propose_comment'];

/** Maps proposal tools to their write-mutation counterparts. */
const PROPOSE_TO_WRITE: Record<string, string> = {
  propose_issue: 'create_issue',
  propose_update_issue: 'update_issue',
  propose_bulk_update: 'bulk_update_issues',
  propose_comment: 'add_comment',
};

/**
 * Filter out approved propose_* parts when the corresponding write tool
 * already succeeded in the same message. The "Issue created" card is
 * sufficient feedback — the separate "Approuvé" badge is redundant noise.
 */
function filterRedundantProposals(toolParts: Array<{ type: string; state?: string; output?: unknown }>): typeof toolParts {
  const completedWrites = new Set(
    toolParts
      .filter(p => p.state === 'output-available')
      .map(p => p.type.replace(/^tool-/, '')),
  );
  return toolParts.filter(p => {
    const name = p.type.replace(/^tool-/, '');
    const writeName = PROPOSE_TO_WRITE[name];
    if (!writeName) return true; // not a proposal → keep
    // Hide if the write counterpart succeeded
    return !completedWrites.has(writeName);
  });
}

function isPendingProposal(part: { type: string; state?: string }): boolean {
  const toolName = part.type.replace(/^tool-/, '');
  return PROPOSE_TOOLS.includes(toolName) && (part as any).state === 'input-available';
}

function getTextFromMessage(msg: UIMessage): string {
  return msg.parts
    .filter((p): p is { type: 'text'; text: string } => p.type === 'text')
    .map(p => p.text)
    .join('');
}

function isToolPart(part: { type: string }): boolean {
  return part.type.startsWith('tool-') || part.type === 'dynamic-tool';
}

// ─── Session persistence ───────────────────────

const STORAGE_KEY = 'baaton-ai-panel-sessions';
const TAB_ACTIVE_KEY = 'baaton-ai-panel-active-session';
const CLEARED_FLAG_KEY = 'baaton-ai-sessions-cleared';
const MAX_SESSIONS = 30;

function extractTitle(msgs: UIMessage[]): string {
  const firstUser = msgs.find(m => m.role === 'user');
  if (!firstUser) return 'New Chat';
  const text = firstUser.parts.find(p => p.type === 'text');
  return ((text as any)?.text ?? 'New Chat').slice(0, 40);
}

// ─── Session list item ─────────────────────────

const SessionItem = memo(function SessionItem({
  s, active, onSelect, onDelete,
}: {
  s: StoredChatSession;
  active: boolean;
  onSelect: () => void;
  onDelete: () => void;
}) {
  const { t } = useTranslation();
  return (
    <div
      onClick={onSelect}
      className={cn(
        'group flex items-center gap-2 rounded-lg px-2.5 py-1.5 cursor-pointer transition-colors',
        active
          ? 'bg-surface-hover text-primary'
          : 'text-secondary hover:bg-surface/80 hover:text-primary',
      )}
    >
      <MessageSquare size={12} className="shrink-0 text-muted/60" />
      <span className="flex-1 text-[11px] truncate">{s.title || t('aiChat.newChat')}</span>
      <span className="shrink-0 text-[10px] text-muted/60 group-hover:hidden">
        {formatRelativeAge(s.updatedAt)}
      </span>
      <button
        onClick={e => { e.stopPropagation(); onDelete(); }}
        className="shrink-0 rounded p-0.5 hidden group-hover:inline-flex text-muted hover:!text-red-400 transition-colors"
      >
        <Trash2 size={10} />
      </button>
    </div>
  );
});

// ─── Copy button ───────────────────────────────

function CopyButton({ content }: { content: string }) {
  const { t } = useTranslation();
  const [copied, setCopied] = useState(false);
  const handleCopy = () => {
    navigator.clipboard.writeText(content).catch(() => {});
    setCopied(true);
    setTimeout(() => setCopied(false), 1500);
  };
  return (
    <MessageAction tooltip={copied ? t('aiChat.copied') : t('aiChat.copy')} onClick={handleCopy}>
      {copied ? <Check size={12} className="text-emerald-400" /> : <Copy size={12} />}
    </MessageAction>
  );
}

// ─── Last message actions (hover) ──────────────

function LastMessageActions({
  text,
  onRegenerate,
  isStreaming,
}: {
  text: string;
  onRegenerate?: () => void;
  isStreaming: boolean;
}) {
  const { t } = useTranslation();
  if (isStreaming || !text) return null;

  return (
    <MessageActions className="opacity-0 group-hover:opacity-100 transition-opacity mt-1">
      <CopyButton content={text} />
      {onRegenerate && (
        <MessageAction tooltip={t('aiChat.regenerate')} onClick={onRegenerate}>
          <RefreshCw size={12} />
        </MessageAction>
      )}
      <MessageAction tooltip="J'aime">
        <ThumbsUp size={12} />
      </MessageAction>
      <MessageAction tooltip="Je n'aime pas">
        <ThumbsDown size={12} />
      </MessageAction>
    </MessageActions>
  );
}

// ─── Suggestions ───────────────────────────────

function useSuggestions() {
  const { t } = useTranslation();
  return [
    { label: t('ai.suggestionSummary'), prompt: t('ai.suggestionSummaryPrompt') },
    { label: t('ai.suggestionTriage'), prompt: t('ai.suggestionTriagePrompt') },
    { label: t('ai.suggestionCreate'), prompt: t('ai.suggestionCreatePrompt') },
    { label: t('ai.suggestionSprint'), prompt: t('ai.suggestionSprintPrompt') },
    { label: t('ai.suggestionRecap'), prompt: t('ai.suggestionRecapPrompt') },
  ];
}

// ─── Empty State (Baaton dashboard vibe) ───────

function getTimeGreeting(t: (key: string) => string): string {
  const hour = new Date().getHours();
  if (hour < 6) return t('ai.greetingNight') || 'Bonne nuit.';
  if (hour < 12) return t('ai.greetingMorning') || 'Bonjour.';
  if (hour < 18) return t('ai.greetingAfternoon') || 'Bon retour.';
  return t('ai.greetingEvening') || 'Bonsoir.';
}

interface EmptyStateProps {
  skillCount: number;
  projectCount: number;
  canSend: boolean;
  onSend: (text: string) => void;
  recentSessions: StoredChatSession[];
  totalSessions: number;
  onSelectSession: (id: string) => void;
  onOpenHistory: () => void;
}

function EmptyState({
  skillCount,
  projectCount,
  canSend,
  onSend,
  recentSessions,
  totalSessions,
  onSelectSession,
  onOpenHistory,
}: EmptyStateProps) {
  const { t } = useTranslation();
  const greeting = getTimeGreeting(t);

  const quickActions = [
    {
      id: 'overview',
      icon: LayoutDashboard,
      title: t('ai.suggestionSummary').replace(/^[\p{Emoji}\s]+/u, '') || "Vue d'ensemble",
      subtitle: 'Issues, sprints, milestones, SLA',
      prompt: t('ai.suggestionSummaryPrompt'),
    },
    {
      id: 'triage',
      icon: Inbox,
      title: t('ai.suggestionTriage').replace(/^[\p{Emoji}\s]+/u, '') || "Trier l'inbox",
      subtitle: 'Labels, priorité, assignés',
      prompt: t('ai.suggestionTriagePrompt'),
    },
    {
      id: 'create',
      icon: PlusCircle,
      title: t('ai.suggestionCreate').replace(/^[\p{Emoji}\s]+/u, '') || 'Créer une issue',
      subtitle: 'Avec description structurée',
      prompt: t('ai.suggestionCreatePrompt'),
    },
    {
      id: 'sprint',
      icon: TrendingUp,
      title: t('ai.suggestionSprint').replace(/^[\p{Emoji}\s]+/u, '') || 'Statut sprint',
      subtitle: 'Velocité, blockers, progrès',
      prompt: t('ai.suggestionSprintPrompt'),
    },
    {
      id: 'recap',
      icon: CalendarDays,
      title: t('ai.suggestionRecap').replace(/^[\p{Emoji}\s]+/u, '') || 'Activité semaine',
      subtitle: 'Tickets créés · changements de statut',
      prompt: t('ai.suggestionRecapPrompt'),
    },
    {
      id: 'prd',
      icon: FileText,
      title: 'Générer un PRD',
      subtitle: 'User stories + criteria',
      prompt: "Aide-moi à rédiger un PRD pour une nouvelle fonctionnalité. Demande-moi d'abord les détails.",
    },
  ];

  return (
    <div className="flex flex-col gap-5 py-4 px-1">
      {/* Greeting — Baaton "Good morning." style */}
      <div>
        <h2 className="text-2xl font-bold text-primary tracking-tight">
          {greeting}
        </h2>
        <p className="text-[13px] text-muted mt-1">
          {projectCount} projet{projectCount > 1 ? 's' : ''} · {skillCount} skills
        </p>
      </div>

      {/* Quick-action cards grid (Baaton metric card vibe) */}
      <div className="grid grid-cols-2 gap-2">
        {quickActions.map(action => {
          const Icon = action.icon;
          return (
            <button
              key={action.id}
              onClick={() => onSend(action.prompt)}
              disabled={!canSend}
              className="group relative text-left rounded-xl border border-border bg-surface p-3 hover:border-amber-500/40 hover:bg-amber-500/5 active:scale-[0.98] active:bg-amber-500/10 transition-[transform,colors,background-color,border-color] duration-150 ease-[cubic-bezier(0.16,1,0.3,1)] disabled:opacity-50 disabled:cursor-not-allowed focus:outline-none focus:ring-2 focus:ring-amber-500/30 will-change-transform"
            >
              <Icon size={14} className="text-amber-500 mb-1.5" />
              <div className="text-[11px] font-semibold text-primary leading-tight">
                {action.title}
              </div>
              <div className="text-[10px] text-muted mt-0.5 line-clamp-2 leading-snug">
                {action.subtitle}
              </div>
            </button>
          );
        })}
      </div>

      {/* Resume recent conversations (1-click access, HelmAI Hi parity) */}
      {recentSessions.length > 0 && (
        <div className="space-y-1.5">
          <div className="flex items-center justify-between px-0.5">
            <span className="text-[10px] font-semibold uppercase tracking-wider text-muted flex items-center gap-1.5">
              <History size={11} aria-hidden="true" />
              {t('aiChat.resumeSection', { defaultValue: 'Reprendre' })}
            </span>
            {totalSessions > recentSessions.length && (
              <button
                type="button"
                onClick={onOpenHistory}
                className="text-[10px] text-muted hover:text-primary transition-colors"
              >
                {t('aiChat.viewAllHistory', {
                  count: totalSessions,
                  defaultValue: `Historique (${totalSessions})`,
                })}
              </button>
            )}
          </div>
          <div className="space-y-1">
            {recentSessions.map(session => (
              <button
                key={session.id}
                type="button"
                onClick={() => onSelectSession(session.id)}
                className="w-full flex items-center justify-between gap-2 rounded-lg border border-border bg-surface/60 px-2.5 py-2 text-left hover:border-amber-500/40 hover:bg-surface-hover transition-colors focus:outline-none focus-visible:ring-2 focus-visible:ring-amber-500/30"
              >
                <span className="min-w-0 flex-1 truncate text-xs text-primary">
                  {session.title || t('aiChat.newChat')}
                </span>
                <span className="shrink-0 text-[10px] text-muted">
                  {formatRelativeAge(session.updatedAt)}
                </span>
              </button>
            ))}
          </div>
        </div>
      )}

      {/* Footer hint */}
      <p className="text-center text-[10px] text-muted/70">
        Ou tape une demande en langage naturel
      </p>
    </div>
  );
}

// ─── Main Component ────────────────────────────

export function AIAssistant() {
  const { t } = useTranslation();
  const PANEL_SUGGESTIONS = useSuggestions();
  const aiPanelOpen = useUIStore(s => s.aiPanelOpen);
  const setAiPanelOpen = useUIStore(s => s.setAiPanelOpen);
  const toggleAiPanel = useUIStore(s => s.toggleAiPanel);

  const [sessionsView, setSessionsView] = useState(false);
  const [sessions, setSessions] = useState<StoredChatSession[]>(() =>
    loadStoredSessions(STORAGE_KEY, CLEARED_FLAG_KEY),
  );
  // Fresh browser launch / new tab / >= 30 min idle starts on a clean draft
  // session ID (kept out of localStorage until the first message is sent).
  const [activeId, setActiveId] = useState<string>(() => {
    const loaded = loadStoredSessions(STORAGE_KEY, CLEARED_FLAG_KEY);
    return resolveInitialActiveSessionId(loaded, readTabActiveSessionId(TAB_ACTIVE_KEY));
  });

  const addNotification = useNotificationStore(s => s.addNotification);
  const apiClient = useApi();
  const queryClient = useQueryClient();
  const { getToken } = useAuth();

  const { data: projects = [] } = useQuery({
    queryKey: ['projects'],
    queryFn: () => apiClient.projects.list(),
    staleTime: 60_000,
  });

  // ── AI SDK v5+ transport & hook ──

  const transport = useMemo(() => new DefaultChatTransport({
    api: `${import.meta.env.VITE_API_URL ?? ''}/api/v1/ai/chat`,
    prepareSendMessagesRequest: async ({ messages, body }) => {
      const token = await getToken();
      return {
        headers: { Authorization: `Bearer ${token ?? ''}` },
        body: { ...body, messages, project_ids: projects.map(p => p.id) },
      };
    },
  }), [getToken, projects]);

  // eslint-disable-next-line react-hooks/exhaustive-deps
  const initialMessages = useMemo(() => {
    const session = sessions.find(s => s.id === activeId);
    return session?.messages ?? [];
  }, [activeId]);

  const {
    messages, sendMessage, status, stop, regenerate,
    setMessages, addToolOutput, error,
  } = useChat({
    id: activeId,
    transport,
    messages: initialMessages,
    // Only auto-continue after the user approves a propose_* tool. The default
    // helper would re-fire a request whenever ALL tool calls have outputs —
    // which is true for our server-resolved read tools too, causing duplicate
    // turns ("état des lieux" rendered twice, etc).
    sendAutomaticallyWhen: shouldAutoContinueAfterApproval,
    onFinish: () => {
      // A write skill (create/update/bulk/comment) may have landed this turn.
      // The board reads ['project-board', slug, orgId] and /all-issues reads
      // ['all-issues'] — both must refetch or the originating tab stays stale
      // (its own issue.created SSE is echo-suppressed via X-Client-Id).
      queryClient.invalidateQueries({ queryKey: ['issues'], refetchType: 'all' });
      queryClient.invalidateQueries({ queryKey: ['milestones'], refetchType: 'all' });
      queryClient.invalidateQueries({ queryKey: ['project-board'], refetchType: 'all' });
      queryClient.invalidateQueries({ queryKey: ['all-issues'], refetchType: 'all' });
      queryClient.invalidateQueries({ queryKey: ['my-issues'], refetchType: 'all' });
    },
    onError: (err) => {
      console.error('[AI panel]', err);
      // Auto-recovery: if the error looks like a corrupted history issue
      // (Gemini 400 "function call turn" or fetch failures after loop corruption),
      // reset the conversation so the user isn't stuck.
      const errStr = String(err?.message ?? err ?? '');
      const isCorruptedHistory =
        errStr.includes('function call turn') ||
        errStr.includes('function response turn') ||
        errStr.includes('INVALID_ARGUMENT');
      if (isCorruptedHistory && messages.length > 1) {
        console.warn('[AI panel] Corrupted history detected, resetting conversation');
        setMessages([]);
        addNotification({
          type: 'warning',
          title: 'Conversation r\u00e9initialis\u00e9e',
          message: "L'historique \u00e9tait corrompu. Nouvelle conversation d\u00e9marr\u00e9e.",
        });
      }
    },
  });

  const isStreaming = status === 'streaming' || status === 'submitted';

  const messagesRef = useRef(messages);
  messagesRef.current = messages;
  const activeIdRef = useRef(activeId);
  activeIdRef.current = activeId;
  const sessionsRef = useRef(sessions);
  sessionsRef.current = sessions;
  const isStreamingRef = useRef(isStreaming);
  isStreamingRef.current = isStreaming;
  const lastInteractionRef = useRef<number>(
    sessions.find(s => s.id === activeId)?.updatedAt ?? Date.now(),
  );

  // ── Sync session title to localStorage when streaming ends ──
  const prevStatusRef = useRef(status);
  useEffect(() => {
    const wasActive = prevStatusRef.current === 'streaming' || prevStatusRef.current === 'submitted';
    const isDone = status === 'ready';
    prevStatusRef.current = status;
    if (!wasActive || !isDone) return;

    const msgs = messagesRef.current;
    const sid = activeIdRef.current;
    if (!msgs.length || !sid) return;

    const now = Date.now();
    lastInteractionRef.current = now;
    setSessions(prev => {
      const firstUser = msgs.find(m => m.role === 'user');
      const userText = firstUser ? getTextFromMessage(firstUser) : '';
      const fallback = userText.slice(0, 40) || t('aiChat.newChat');
      const updated = upsertActiveSession(prev, sid, msgs, fallback, now);
      saveStoredSessions(STORAGE_KEY, updated, MAX_SESSIONS);
      return updated;
    });
  }, [status, t]);

  // ── Persist non-empty messages to localStorage ──
  useEffect(() => {
    if (messages.length === 0) return;
    const now = Date.now();
    writeTabActiveSessionId(TAB_ACTIVE_KEY, activeId);
    setSessions(prev => {
      const updated = upsertActiveSession(prev, activeId, messages, extractTitle(messages), now);
      saveStoredSessions(STORAGE_KEY, updated, MAX_SESSIONS);
      return updated;
    });
  }, [messages, activeId]);

  // ── Auto-start fresh conversation after >= 30 min idle on panel reopen or tab return ──
  const resetIfIdle = useCallback(() => {
    if (isStreamingRef.current) return;
    const current = sessionsRef.current.find(s => s.id === activeIdRef.current);
    if (!current) return;
    if (isSessionIdle(lastInteractionRef.current)) {
      writeTabActiveSessionId(TAB_ACTIVE_KEY, null);
      lastInteractionRef.current = Date.now();
      setActiveId(createSessionId());
      setSessionsView(false);
    }
  }, []);

  const prevPanelOpenRef = useRef(aiPanelOpen);
  useEffect(() => {
    const wasOpen = prevPanelOpenRef.current;
    prevPanelOpenRef.current = aiPanelOpen;
    if (aiPanelOpen && !wasOpen) {
      resetIfIdle();
    }
  }, [aiPanelOpen, resetIfIdle]);

  useEffect(() => {
    const onVisibilityChange = () => {
      if (document.visibilityState === 'visible') {
        resetIfIdle();
      }
    };
    document.addEventListener('visibilitychange', onVisibilityChange);
    return () => document.removeEventListener('visibilitychange', onVisibilityChange);
  }, [resetIfIdle]);

  // ── One-time toast after old sessions cleared ──
  useEffect(() => {
    if (sessionStorage.getItem(CLEARED_FLAG_KEY) === '1') {
      sessionStorage.removeItem(CLEARED_FLAG_KEY);
      addNotification({
        type: 'info',
        title: 'Sessions IA archivées',
        message: "L'IA a été mise à jour. Démarre une nouvelle conversation.",
      });
    }
  }, []); // eslint-disable-line react-hooks/exhaustive-deps

  // Cmd+J shortcut
  useEffect(() => {
    const handler = (e: KeyboardEvent) => {
      if ((e.metaKey || e.ctrlKey) && e.key === 'j') {
        e.preventDefault();
        toggleAiPanel();
      }
    };
    document.addEventListener('keydown', handler);
    return () => document.removeEventListener('keydown', handler);
  }, [toggleAiPanel]);

  const skillCount = Object.keys(TOOL_SCHEMAS).length;

  // ── Session management ──

  const handleNewSession = useCallback(() => {
    writeTabActiveSessionId(TAB_ACTIVE_KEY, null);
    lastInteractionRef.current = Date.now();
    setActiveId(createSessionId());
    setSessionsView(false);
  }, []);

  const handleSwitchSession = useCallback((id: string) => {
    writeTabActiveSessionId(TAB_ACTIVE_KEY, id);
    lastInteractionRef.current = Date.now();
    setActiveId(id);
    setSessionsView(false);
  }, []);

  const handleDeleteSession = useCallback((id: string) => {
    setSessions(prev => {
      const updated = prev.filter(s => s.id !== id);
      saveStoredSessions(STORAGE_KEY, updated, MAX_SESSIONS);
      return updated;
    });
    if (activeIdRef.current === id) {
      writeTabActiveSessionId(TAB_ACTIVE_KEY, null);
      lastInteractionRef.current = Date.now();
      setActiveId(createSessionId());
    }
  }, []);

  // ── Send ──

  const handleSend = useCallback(async (text: string) => {
    const msg = text.trim();
    if (!msg || isStreaming) return;
    lastInteractionRef.current = Date.now();
    await sendMessage({ text: msg });
  }, [isStreaming, sendMessage]);

  const handleRegenerate = useCallback(() => {
    if (isStreaming || !messages.length) return;
    void regenerate();
  }, [messages.length, isStreaming, regenerate]);

  const isEmpty = messages.length === 0 && !isStreaming;
  const canSend = !isStreaming;

  // ── FAB when closed ──

  if (!aiPanelOpen) {
    return (
      <button
        onClick={toggleAiPanel}
        aria-label={t('ai.openAssistant') || 'Open AI assistant (Cmd+J)'}
        // max() keeps the 1.5rem visual offset on devices without a home
        // indicator and lifts the FAB clear of it on notched iPhones in PWA mode.
        // Touch target 48×48 (above WCAG 2.5.5 minimum of 44).
        style={{ bottom: 'max(1.5rem, calc(env(safe-area-inset-bottom, 0px) + 0.5rem))' }}
        className="fixed right-4 sm:right-6 z-40 flex h-12 w-12 items-center justify-center rounded-full bg-amber-500 text-black shadow-lg transition-all duration-300 hover:scale-105 hover:bg-amber-400 focus:outline-none focus-visible:ring-2 focus-visible:ring-amber-500/60 focus-visible:ring-offset-2 focus-visible:ring-offset-bg"
      >
        <Sparkles size={20} aria-hidden="true" />
      </button>
    );
  }

  return (
    <>
      {/* Backdrop only on < lg viewports (where the panel is a full overlay).
          From lg+ the panel docks on the right and pushes the page via a
          right margin on AppLayout — so the page stays fully accessible to
          the left and the panel behaves like the left sidebar (mirror). */}
      <button
        type="button"
        aria-label={t('ai.closeAssistant') || 'Close AI panel'}
        onClick={() => setAiPanelOpen(false)}
        className="fixed inset-0 z-30 bg-black/40 backdrop-blur-sm lg:hidden"
      />

      <aside
        role="complementary"
        aria-label={t('ai.title') || 'AI assistant'}
        // Right sidebar — mirrors the left sidebar pattern.
        // Mobile (< lg):  full-screen overlay with backdrop above (slides in over content).
        // lg+:            420px column docked on the right; AppLayout adds
        //                 `lg:mr-[420px]` to the main wrapper so the page is
        //                 PUSHED (not covered). The user can keep working on
        //                 the visible left portion while chatting.
        className="animate-slide-in-right safe-pt safe-pr flex shrink-0 w-full sm:w-[420px] sm:min-w-[420px] sm:max-w-[90vw] flex-col border-l border-border bg-bg h-dvh [@supports_not(height:100dvh)]:h-screen fixed right-0 top-0 bottom-0 z-40 shadow-2xl lg:shadow-none will-change-transform"
      >
      {/* ── Header ── */}
      <div className="flex items-center justify-between px-3 sm:px-4 py-2 border-b border-border shrink-0 min-h-[48px]">
        <div className="flex items-center gap-2 min-w-0">
          <div className="flex h-8 w-8 items-center justify-center rounded-lg bg-amber-500/20 text-amber-500 shrink-0">
            <Sparkles size={14} aria-hidden="true" />
          </div>
          <div className="min-w-0">
            <h3 className="text-xs font-bold text-primary flex items-center gap-1.5">
              <span className="truncate">{t('ai.title')}</span>
              <span className="rounded-full bg-emerald-500/20 text-emerald-400 px-1.5 py-0 text-[9px] font-medium shrink-0">
                {skillCount} skills
              </span>
            </h3>
            <p className="text-[10px] text-muted truncate">
              {projects.length} {t('aiChat.projectsLabel')} · {t('aiChat.backendAgent')}
            </p>
          </div>
        </div>
        <div className="flex items-center gap-0.5 shrink-0">
          <button
            onClick={() => setSessionsView(!sessionsView)}
            aria-label={sessionsView ? t('aiChat.closeSessions') || 'Close sessions' : t('aiChat.openSessions') || 'Sessions'}
            aria-pressed={sessionsView}
            className={cn(
              'rounded-md inline-flex items-center justify-center min-w-[36px] min-h-[36px] transition-colors focus:outline-none focus-visible:ring-2 focus-visible:ring-amber-500/40',
              sessionsView ? 'bg-surface-hover text-primary' : 'text-muted hover:text-secondary hover:bg-surface-hover',
            )}
            title="Sessions"
          >
            <MessageSquare size={16} aria-hidden="true" />
          </button>
          <button
            onClick={handleNewSession}
            aria-label={t('aiChat.newChat')}
            className="rounded-md inline-flex items-center justify-center min-w-[36px] min-h-[36px] text-muted hover:text-secondary hover:bg-surface-hover transition-colors focus:outline-none focus-visible:ring-2 focus-visible:ring-amber-500/40"
            title={t('aiChat.newChat')}
          >
            <Plus size={16} aria-hidden="true" />
          </button>
          <button
            onClick={() => setAiPanelOpen(false)}
            aria-label={t('ai.closeAssistant') || 'Close AI panel'}
            className="rounded-md inline-flex items-center justify-center min-w-[36px] min-h-[36px] text-muted hover:text-secondary hover:bg-surface-hover transition-colors focus:outline-none focus-visible:ring-2 focus-visible:ring-amber-500/40"
            title={t('ai.closeAssistant') || 'Close'}
          >
            <PanelRightClose size={16} aria-hidden="true" />
          </button>
        </div>
      </div>

      {sessionsView ? (
        /* ── Sessions list ── */
        <div className="flex-1 overflow-y-auto p-2 space-y-0.5">
          {sessions.length === 0 ? (
            <p className="px-3 py-8 text-center text-xs text-muted/60">{t('aiChat.noConversations')}</p>
          ) : (
            sessions.map(s => (
              <SessionItem
                key={s.id}
                s={s}
                active={s.id === activeId}
                onSelect={() => handleSwitchSession(s.id)}
                onDelete={() => handleDeleteSession(s.id)}
              />
            ))
          )}
        </div>
      ) : (
        /* ── Chat area with AI Elements SDK ── */
        <>
          <Conversation>
            <ConversationContent className="gap-4 p-3">
              {isEmpty ? (
                <EmptyState
                  skillCount={skillCount}
                  projectCount={projects.length}
                  canSend={canSend}
                  onSend={handleSend}
                  recentSessions={sessions.slice(0, 3)}
                  totalSessions={sessions.length}
                  onSelectSession={handleSwitchSession}
                  onOpenHistory={() => setSessionsView(true)}
                />
              ) : (
                <>
                  {messages
                    .map((msg, i, arr) => {
                      const msgText = getTextFromMessage(msg);
                      const isLast = i === arr.length - 1;
                      const isThinking = msg.role === 'assistant' && isLast && isStreaming
                        && !msgText && !msg.parts.some(isToolPart);

                      return (
                        <Message from={msg.role} key={msg.id}>
                          <MessageContent>
                            {isThinking ? (
                              <div className="flex items-center gap-2 py-1">
                                <Bot size={14} className="text-accent shrink-0" />
                                <Shimmer className="text-sm text-muted/70">{t('aiChat.thinking')}</Shimmer>
                              </div>
                            ) : (() => {
                              if (msg.role === 'user') {
                                return msg.parts.map((part, idx) =>
                                  part.type === 'text'
                                    ? <p key={idx} className="whitespace-pre-wrap text-[13px]">{(part as any).text}</p>
                                    : null
                                );
                              }
                              const pending = msg.parts.filter(isPendingProposal);
                              const isBatch = pending.length >= 2;
                              if (isBatch) {
                                return (
                                  <>
                                    {msg.parts.filter(p => !isPendingProposal(p)).map((part, idx) => {
                                      if (part.type === 'text') {
                                        return <MessageResponse key={idx} isAnimating={isLast && status === 'streaming'}>{(part as any).text}</MessageResponse>;
                                      }
                                      if (isToolPart(part)) {
                                        return <ToolPartRenderer key={idx} part={part as any} addToolOutput={addToolOutput} />;
                                      }
                                      return null;
                                    })}
                                    <BatchConfirmation parts={pending as any} addToolOutput={addToolOutput} />
                                  </>
                                );
                              }
                              const textParts = msg.parts.filter(p => p.type === 'text');
                              const toolParts = filterRedundantProposals(msg.parts.filter(isToolPart) as any) as any[];
                              const combinedText = textParts.map(p => (p as any).text).join('\n');
                              if (toolParts.length > 0 && combinedText.length > 0) {
                                return (
                                  <>
                                    <Reasoning isStreaming={isStreaming && isLast} defaultOpen={isStreaming && isLast}>
                                      <ReasoningTrigger getThinkingMessage={makeThinkingMessage(t)} />
                                      <ReasoningContent>{combinedText}</ReasoningContent>
                                    </Reasoning>
                                    {toolParts.map((part, idx) => (
                                      <ToolPartRenderer key={`tool-${idx}`} part={part} addToolOutput={addToolOutput} />
                                    ))}
                                  </>
                                );
                              }
                              return msg.parts.map((part, idx) => {
                                if (part.type === 'text') {
                                  return <MessageResponse key={idx} isAnimating={isLast && status === 'streaming'}>{(part as any).text}</MessageResponse>;
                                }
                                if (isToolPart(part)) {
                                  // Skip redundant proposals when write mutation succeeded
                                  const name = part.type.replace(/^tool-/, '');
                                  const writeName = PROPOSE_TO_WRITE[name];
                                  if (writeName && msg.parts.some(p => p.type === `tool-${writeName}` && (p as any).state === 'output-available')) {
                                    return null;
                                  }
                                  return <ToolPartRenderer key={idx} part={part as any} addToolOutput={addToolOutput} />;
                                }
                                return null;
                              });
                            })()}
                          </MessageContent>

                          {isLast && msg.role === 'assistant' && (
                            <LastMessageActions
                              text={msgText}
                              onRegenerate={handleRegenerate}
                              isStreaming={isStreaming}
                            />
                          )}
                        </Message>
                      );
                    })}

                  {error && !isStreaming && (
                    <div className="flex items-center gap-2 rounded-lg bg-red-500/10 border border-red-500/20 px-3 py-2">
                      <AlertCircle size={14} className="text-red-400 shrink-0" />
                      <p className="text-xs text-red-300">{error.message}</p>
                    </div>
                  )}
                </>
              )}
            </ConversationContent>
            <ConversationScrollButton />
          </Conversation>

          {/* Quick suggestions while chatting */}
          {messages.length > 0 && messages.length < 4 && !isStreaming && (
            <div className="border-t border-border px-3 py-1.5 shrink-0">
              <Suggestions>
                {PANEL_SUGGESTIONS.slice(0, 4).map(s => (
                  <Suggestion
                    key={s.label}
                    suggestion={s.prompt}
                    onClick={handleSend}
                    disabled={!canSend}
                  >
                    {s.label}
                  </Suggestion>
                ))}
              </Suggestions>
            </div>
          )}

          {/* Input — AI Elements PromptInput. Bottom padding includes iOS safe-area. */}
          <div
            className="shrink-0 border-t border-border bg-bg px-3 pt-3"
            style={{ paddingBottom: 'max(1rem, env(safe-area-inset-bottom, 0px))' }}
          >
            <PromptInput onSubmit={({ text }) => { if (text.trim()) void handleSend(text); }}>
              <PromptInputTextarea
                placeholder={t('ai.placeholder')}
                disabled={!canSend}
                // text-base (16px) on mobile prevents iOS from auto-zooming the field on focus.
                // Drops back to 13px on sm+ for density.
                className="text-base sm:text-[13px]"
                enterKeyHint="send"
                autoCapitalize="sentences"
                autoCorrect="on"
              />
              <PromptInputFooter>
                <span className="text-[10px] text-muted truncate">
                  {t('aiChat.backendAgent')} · {skillCount} skills
                </span>
                <PromptInputSubmit
                  status={status === 'submitted' || status === 'streaming' ? 'streaming' : 'ready'}
                  onStop={stop}
                  className="bg-amber-500 text-black hover:bg-amber-400 rounded-lg"
                />
              </PromptInputFooter>
            </PromptInput>
          </div>
        </>
      )}
      </aside>
    </>
  );
}
