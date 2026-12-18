import { useEffect, useRef, useState, useCallback, useMemo } from 'react';
import { useMutation, useQuery, useQueryClient } from '@tanstack/react-query';
import { useUser, useOrganization } from '@clerk/clerk-react';
import { useClerkMembers } from '@/hooks/useClerkMembers';
import { useOrgMembers } from '@/hooks/useOrgMembers';
import DOMPurify from 'dompurify';
import {
  X, ChevronDown, ChevronRight, Tag, User, Calendar,
  MessageSquare, Activity, Bot, CheckCircle2, AlertTriangle, OctagonAlert,
  Minus, ArrowUp, ArrowDown, Bug, Sparkles, Zap, HelpCircle,
  FileText, GitPullRequest, TestTube2, Paperclip, Upload, Image,
  Send, Plus, RotateCw, AlertCircle, Download, Eye, FileCode2, File as FileIcon,
  Pencil, Trash2, Check,
} from 'lucide-react';
import { useIssuesStore } from '@/stores/issues';
import { useNotificationStore } from '@/stores/notifications';
import { useApi } from '@/hooks/useApi';
import { useTranslation } from '@/hooks/useTranslation';
import { useFileUpload, validateFiles } from '@/hooks/useFileUpload';
import type { PendingFile } from '@/hooks/useFileUpload';
import { cn, timeAgo } from '@/lib/utils';
import { evaluateIssueSla } from '@/lib/sla';
import { NotionEditor } from '@/components/shared/NotionEditor';
import { MarkdownRenderer } from '@/components/shared/MarkdownRenderer';
import { parseTicketMarkdown, splitTicketPoints } from '@/lib/ticket-markdown';
import { ActivityTimeline } from '@/components/issues/ActivityTimeline';
import { creatorIdentity } from '@/lib/creator';
import { StatusTime } from '@/components/issues/StatusTime';
import { ApprovalCard } from '@/components/issues/ApprovalCard';
import { IssueRelations } from '@/components/issues/IssueRelations';
import { GitHubSection } from '@/components/github/GitHubSection';
import { ActivityFeed } from '@/components/activity/ActivityFeed';
import { IssueActivitySummary } from '@/components/issues/IssueActivitySummary';
import { ImageAnnotator } from '@/components/shared/ImageAnnotator';
import { IssueDrawerSkeleton } from '@/components/shared/Skeleton';
import { CopyableId } from '@/components/shared/CopyableId';
import { AgentRunCard } from '@/components/issues/AgentRunCard';
import { MentionTextarea } from '@/components/issues/MentionTextarea';
import { mentionChipLabel, splitMentions } from '@/lib/mentions';
import type { OrgMember } from '@/hooks/useOrgMembers';
import type { Issue, IssueStatus, IssuePriority, IssueType, TLDR, Comment, ProjectStatus, ProjectTag, Attachment, Milestone, Sprint } from '@/lib/types';

/* ── Constants ─────────────────────────────────── */

const TAG_COLORS = [
  '#ef4444', '#f97316', '#eab308', '#22c55e', '#06b6d4',
  '#3b82f6', '#8b5cf6', '#ec4899', '#f43f5e', '#14b8a6',
  '#a855f7', '#6366f1', '#0ea5e9', '#84cc16', '#fb923c',
];

const STATUS_OPTIONS: { key: IssueStatus; label: string; color: string }[] = [
  { key: 'todo', label: 'Draft', color: '#3b82f6' },
  { key: 'backlog', label: 'Backlog', color: '#6b7280' },
  { key: 'in_progress', label: 'In Progress', color: '#f59e0b' },
  { key: 'not_ok', label: 'Not OK', color: '#fa6400' },
  { key: 'in_review', label: 'In Review', color: '#8b5cf6' },
  { key: 'done', label: 'Done', color: '#22c55e' },
  { key: 'cancelled', label: 'Canceled', color: '#ef4444' },
];

const PRIORITY_OPTIONS: { key: IssuePriority; label: string; color: string; icon: typeof ArrowUp }[] = [
  { key: 'urgent', label: 'Urgent', color: '#ef4444', icon: OctagonAlert },
  { key: 'high', label: 'High', color: '#f97316', icon: ArrowUp },
  { key: 'medium', label: 'Medium', color: '#eab308', icon: Minus },
  { key: 'low', label: 'Low', color: '#6b7280', icon: ArrowDown },
];

const TYPE_CONFIG: Record<IssueType, { icon: typeof Bug; color: string; label: string; dot: string }> = {
  bug: { icon: Bug, color: 'text-red-400', label: 'Bug', dot: '#f87171' },
  feature: { icon: Sparkles, color: 'text-emerald-400', label: 'Feature', dot: '#34d399' },
  improvement: { icon: Zap, color: 'text-blue-400', label: 'Improvement', dot: '#60a5fa' },
  question: { icon: HelpCircle, color: 'text-purple-400', label: 'Question', dot: '#c084fc' },
};

// Same shape the status/priority dropdowns consume, so the type field reuses
// DropdownSelect instead of introducing a second select pattern in this sidebar.
const TYPE_OPTIONS = (Object.keys(TYPE_CONFIG) as IssueType[]).map((key) => ({
  key,
  label: TYPE_CONFIG[key].label,
  color: TYPE_CONFIG[key].dot,
}));

/* ── Props ─────────────────────────────────────── */

interface IssueDrawerProps {
  issueId: string;
  statuses?: ProjectStatus[];
  projectId?: string;
  onClose: () => void;
}

/**
 * Whether a document mousedown happened outside `el`. Uses the path captured when
 * the event was dispatched: a React handler may already have removed the target
 * from the DOM (e.g. choosing a mention), and `contains(target)` would then
 * wrongly report a click outside.
 */
function isOutside(e: MouseEvent, el: HTMLElement): boolean {
  return !e.composedPath().includes(el);
}

/* ── Main Component ────────────────────────────── */

export function IssueDrawer({ issueId, statuses, projectId, onClose }: IssueDrawerProps) {
  const { t } = useTranslation();
  const apiClient = useApi();
  const queryClient = useQueryClient();
  const { user } = useUser();
  const { membership } = useOrganization();
  const currentUserId = user?.id;
  const isAdmin = (membership?.role || '').includes('admin') || (membership?.role || '').includes('owner');
  const { resolveUserName } = useClerkMembers();

  const updateIssue = useIssuesStore((s) => s.updateIssue);
  const updateIssueOptimistic = useIssuesStore((s) => s.updateIssueOptimistic);
  const restoreIssues = useIssuesStore((s) => s.restoreIssues);
  const addNotification = useNotificationStore((s) => s.addNotification);
  const panelRef = useRef<HTMLDivElement>(null);
  const [editingTitle, setEditingTitle] = useState(false);
  const [titleDraft, setTitleDraft] = useState('');
  const [showTagPicker, setShowTagPicker] = useState(false);
  const [newTagName, setNewTagName] = useState('');
  const [commentText, setCommentText] = useState('');
  const [lightboxIndex, setLightboxIndex] = useState<number | null>(null);
  const [viewerAttachment, setViewerAttachment] = useState<Attachment | null>(null);
  const [editingDescription, setEditingDescription] = useState(false);
  const [descriptionDraft, setDescriptionDraft] = useState('');
  // Only text the user typed is ever saved: a draft nobody touched must not
  // overwrite a newer description written elsewhere (an agent, another tab).
  const [descriptionTouched, setDescriptionTouched] = useState(false);
  const [descriptionAsMarkdown, setDescriptionAsMarkdown] = useState(false);
  const [showAssigneePicker, setShowAssigneePicker] = useState(false);
  const [editingDueDate, setEditingDueDate] = useState(false);
  const [isDragging, setIsDragging] = useState(false);
  const [annotatingIndex, setAnnotatingIndex] = useState<number | null>(null);
  const [showUnsavedModal, setShowUnsavedModal] = useState(false);
  const [activeTab, setActiveTab] = useState<'comments' | 'activity'>('comments');
  const dragCounter = useRef(0);

  // ── File upload hook ──
  const { pendingFiles, isUploading, processFiles, retryFile, removePending } = useFileUpload({
    maxAttachments: 10,
    maxDimension: 1920,
    webpQuality: 0.82,
  });

  // ── Queries ──
  const { data: issue, isLoading } = useQuery({
    queryKey: ['issue', issueId],
    queryFn: async () => {
      const t0 = performance.now();
      const result = await apiClient.issues.get(issueId);
      console.info(`[perf] drawer issue detail: ${Math.round(performance.now() - t0)}ms`);
      return result;
    },
    staleTime: 10_000,
  });

  // Fetch members for the issue's org (not the sidebar active org)
  const { members: orgMembers } = useOrgMembers(issue?.org_id);

  const resolvedProjectId = projectId || issue?.project_id;
  const { data: projectTags = [] } = useQuery({
    queryKey: ['project-tags', resolvedProjectId],
    queryFn: () => apiClient.tags.listByProject(resolvedProjectId!),
    enabled: !!resolvedProjectId,
    staleTime: 5 * 60_000,
  });

  const { data: projectMilestones = [] } = useQuery({
    queryKey: ['milestones', resolvedProjectId],
    queryFn: () => apiClient.milestones.listByProject(resolvedProjectId!),
    enabled: !!resolvedProjectId,
    staleTime: 5 * 60_000,
  });

  const { data: projectSprints = [] } = useQuery({
    queryKey: ['sprints', resolvedProjectId],
    queryFn: () => apiClient.sprints.listByProject(resolvedProjectId!),
    enabled: !!resolvedProjectId,
    staleTime: 5 * 60_000,
  });

  // Fetch child issues (sub-issues) — reuses board cache if available
  const { data: allProjectIssues = [] } = useQuery({
    queryKey: ['issues', resolvedProjectId],
    queryFn: () => apiClient.issues.listByProject(resolvedProjectId!),
    enabled: !!resolvedProjectId,
    staleTime: 30_000,
  });

  const childIssues = useMemo(
    () => allProjectIssues.filter(i => i.parent_id === issueId),
    [allProjectIssues, issueId],
  );

  // ── Mutations ── (with optimistic updates for instant UI feedback)
  const updateMutation = useMutation({
    mutationFn: ({ field, value }: { field: string; value: unknown }) =>
      apiClient.issues.update(issueId, { [field]: value }),
    onMutate: async ({ field, value }) => {
      // Cancel in-flight queries
      await queryClient.cancelQueries({ queryKey: ['issue', issueId] });
      const previousIssue = queryClient.getQueryData<Issue>(['issue', issueId]);
      // Optimistically update the single-issue cache
      queryClient.setQueryData<Issue>(['issue', issueId], (old) =>
        old ? { ...old, [field]: value } : old,
      );
      // Optimistically update the Zustand store (returns snapshot for rollback)
      const previousZustand = updateIssueOptimistic(issueId, { [field]: value } as Partial<Issue>);
      return { previousIssue, previousZustand };
    },
    onError: (_err, _vars, context) => {
      // Roll back react-query cache
      if (context?.previousIssue) {
        queryClient.setQueryData(['issue', issueId], context.previousIssue);
      }
      // Roll back Zustand store
      if (context?.previousZustand) {
        restoreIssues(context.previousZustand);
      }
      // Show error toast
      addNotification({
        type: 'warning',
        title: t('optimistic.updateError'),
        message: t('optimistic.updateErrorDesc'),
      });
    },
    onSuccess: (updated) => {
      updateIssue(issueId, updated);
    },
    onSettled: () => {
      queryClient.invalidateQueries({ queryKey: ['issue', issueId] });
      queryClient.invalidateQueries({ queryKey: ['issues'] });
      queryClient.invalidateQueries({ queryKey: ['project-board'] });
      queryClient.invalidateQueries({ queryKey: ['all-issues'] });
    },
  });

  // A failed comment write must be seen: the draft stays in the box and the
  // reason is shown under it (BAA-33 — failures used to vanish silently).
  const commentFailure = useCallback(
    (err: unknown) => {
      const reason = err instanceof Error && err.message ? err.message : '';
      addNotification({
        type: 'warning',
        title: t('issueDrawer.commentError', { defaultValue: 'Comment not saved' }),
        message: reason || t('issueDrawer.commentErrorDesc', { defaultValue: 'Check your connection and try again.' }),
      });
    },
    [addNotification, t],
  );

  const commentMutation = useMutation({
    mutationFn: (body: string) => apiClient.comments.create(issueId, { body }),
    onSuccess: () => {
      setCommentText('');
      queryClient.invalidateQueries({ queryKey: ['issue', issueId] });
    },
    onError: commentFailure,
  });

  const updateCommentMutation = useMutation({
    mutationFn: ({ commentId, body }: { commentId: string; body: string }) =>
      apiClient.comments.update(issueId, commentId, body),
    onSuccess: () => {
      queryClient.invalidateQueries({ queryKey: ['issue', issueId] });
    },
    onError: commentFailure,
  });

  const deleteCommentMutation = useMutation({
    mutationFn: (commentId: string) => apiClient.comments.remove(issueId, commentId),
    onSuccess: () => {
      queryClient.invalidateQueries({ queryKey: ['issue', issueId] });
    },
    onError: commentFailure,
  });

  const createTagMutation = useMutation({
    mutationFn: (body: { name: string; color: string }) =>
      apiClient.tags.create(resolvedProjectId!, body),
    onSuccess: () => {
      queryClient.invalidateQueries({ queryKey: ['project-tags', resolvedProjectId] });
    },
  });

  // ── Unsaved description tracking ──
  const descriptionIsDirty = useRef(false);
  useEffect(() => {
    descriptionIsDirty.current =
      editingDescription && descriptionTouched && descriptionDraft !== (issue?.description || '');
  }, [editingDescription, descriptionTouched, descriptionDraft, issue?.description]);

  // Browser beforeunload warning
  useEffect(() => {
    const handler = (e: BeforeUnloadEvent) => {
      if (descriptionIsDirty.current) e.preventDefault();
    };
    window.addEventListener('beforeunload', handler);
    return () => window.removeEventListener('beforeunload', handler);
  }, []);

  // ── Focus trap: focus first focusable element when drawer opens ──
  useEffect(() => {
    if (panelRef.current) {
      const firstFocusable = panelRef.current.querySelector<HTMLElement>(
        'button, [href], input, select, textarea, [tabindex]:not([tabindex="-1"])',
      );
      firstFocusable?.focus();
    }
  }, [issueId]);

  // ── Keyboard / Click-outside ──
  useEffect(() => {
    const handler = (e: KeyboardEvent) => {
      if (e.key === 'Escape') {
        if (annotatingIndex !== null) {
          setAnnotatingIndex(null);
        } else if (viewerAttachment !== null) {
          setViewerAttachment(null);
        } else if (lightboxIndex !== null) {
          setLightboxIndex(null);
        } else {
          descriptionIsDirty.current ? setShowUnsavedModal(true) : onClose();
        }
      }
      // Focus trap: keep Tab within the drawer
      if (e.key === 'Tab' && panelRef.current) {
        const focusableElements = panelRef.current.querySelectorAll<HTMLElement>(
          'button, [href], input, select, textarea, [tabindex]:not([tabindex="-1"])',
        );
        if (focusableElements.length === 0) return;
        const first = focusableElements[0];
        const last = focusableElements[focusableElements.length - 1];
        if (e.shiftKey) {
          if (document.activeElement === first) {
            e.preventDefault();
            last.focus();
          }
        } else {
          if (document.activeElement === last) {
            e.preventDefault();
            first.focus();
          }
        }
      }
    };
    document.addEventListener('keydown', handler);
    return () => document.removeEventListener('keydown', handler);
  }, [onClose, lightboxIndex, viewerAttachment, annotatingIndex]);

  useEffect(() => {
    const handler = (e: MouseEvent) => {
      // Don't close drawer when lightbox, viewer or annotator is open
      if (lightboxIndex !== null || viewerAttachment !== null || annotatingIndex !== null) return;
      if (panelRef.current && isOutside(e, panelRef.current)) {
        descriptionIsDirty.current ? setShowUnsavedModal(true) : onClose();
      }
    };
    const timer = setTimeout(() => {
      document.addEventListener('mousedown', handler);
    }, 100);
    return () => {
      clearTimeout(timer);
      document.removeEventListener('mousedown', handler);
    };
  }, [onClose, lightboxIndex, viewerAttachment, annotatingIndex]);

  // ── Handlers ──
  const handleTitleSave = useCallback(() => {
    if (titleDraft.trim() && titleDraft !== issue?.title) {
      updateMutation.mutate({ field: 'title', value: titleDraft.trim() });
    }
    setEditingTitle(false);
  }, [titleDraft, issue?.title, updateMutation]);

  // Unsaved check helpers (simple functions, not useCallback, to avoid TDZ with Vite minifier)
  const hasUnsavedDescription =
    editingDescription && descriptionTouched && descriptionDraft !== (issue?.description || '');

  const handleDescriptionSave = useCallback(() => {
    if (hasUnsavedDescription) {
      updateMutation.mutate({ field: 'description', value: descriptionDraft });
    }
    setDescriptionTouched(false);
    setEditingDescription(false);
  }, [hasUnsavedDescription, descriptionDraft, updateMutation]);

  // ── Auto-save typed description after 3s of inactivity (Notion-style) ──
  const autoSaveTimerRef = useRef<ReturnType<typeof setTimeout> | null>(null);
  useEffect(() => {
    if (!hasUnsavedDescription) return;
    if (autoSaveTimerRef.current) clearTimeout(autoSaveTimerRef.current);
    autoSaveTimerRef.current = setTimeout(() => {
      updateMutation.mutate({ field: 'description', value: descriptionDraft });
      // Saved: a later change made elsewhere is not overwritten until the
      // user types again.
      setDescriptionTouched(false);
    }, 3000);
    return () => {
      if (autoSaveTimerRef.current) clearTimeout(autoSaveTimerRef.current);
    };
  }, [descriptionDraft, hasUnsavedDescription, updateMutation]);

  function startDescriptionEdit() {
    if (!issue || editingDescription) return;
    setDescriptionDraft(issue.description || '');
    setDescriptionAsMarkdown(!!issue.description?.trim() && !isHtmlDescription(issue.description));
    setDescriptionTouched(false);
    setEditingDescription(true);
  }

  // Stable identity: the rich editor receives it as its update handler.
  const changeDescriptionDraft = useCallback((value: string) => {
    setDescriptionDraft(value);
    setDescriptionTouched(true);
  }, []);

  function cancelDescriptionEdit() {
    setDescriptionTouched(false);
    setEditingDescription(false);
  }

  function handleDiscardAndClose() {
    setEditingDescription(false);
    setDescriptionTouched(false);
    setDescriptionDraft('');
    setShowUnsavedModal(false);
    onClose();
  }

  function handleSaveAndClose() {
    if (hasUnsavedDescription) {
      updateMutation.mutate({ field: 'description', value: descriptionDraft });
    }
    setEditingDescription(false);
    setDescriptionTouched(false);
    setShowUnsavedModal(false);
    onClose();
  }

  const handleFieldUpdate = useCallback(
    (field: string, value: unknown) => {
      updateMutation.mutate({ field, value });
    },
    [updateMutation],
  );

  const handleToggleTag = useCallback(
    (tagName: string) => {
      if (!issue) return;
      const currentTags = issue.tags || [];
      const newTags = currentTags.includes(tagName)
        ? currentTags.filter((t) => t !== tagName)
        : [...currentTags, tagName];
      handleFieldUpdate('tags', newTags);
    },
    [issue, handleFieldUpdate],
  );

  const handleCreateAndAddTag = useCallback(() => {
    if (!newTagName.trim()) return;
    const color = TAG_COLORS[Math.floor(Math.random() * TAG_COLORS.length)];
    createTagMutation.mutate(
      { name: newTagName.trim(), color },
      {
        onSuccess: () => {
          const currentTags = issue?.tags || [];
          if (!currentTags.includes(newTagName.trim())) {
            handleFieldUpdate('tags', [...currentTags, newTagName.trim()]);
          }
          setNewTagName('');
        },
      },
    );
  }, [newTagName, createTagMutation, issue?.tags, handleFieldUpdate]);

  const handleSubmitComment = useCallback(() => {
    if (!commentText.trim() || commentMutation.isPending) return;
    commentMutation.mutate(commentText.trim());
  }, [commentText, commentMutation]);

  // ── File upload handler (uses hook) ──
  // Attachments are written as a whole array, so we must never build that array
  // from a payload that could be missing entries. List endpoints and SSE events
  // deliberately return `attachments: []` (see `issue_list_columns` in the API),
  // so we always re-read the authoritative detail right before writing. Without
  // this, a stale/light cache entry would silently wipe existing attachments.
  const readFreshAttachments = useCallback(async (): Promise<Attachment[]> => {
    try {
      const fresh = await apiClient.issues.get(issueId);
      if (Array.isArray(fresh?.attachments)) return fresh.attachments;
    } catch (err) {
      console.error('[Upload] Could not re-read attachments before write:', err);
      throw err;
    }
    return [];
  }, [apiClient, issueId]);

  const handleFileUpload = useCallback(async (files: FileList | File[] | null) => {
    if (!files || files.length === 0 || !issue) return;

    const existingAttachments = issue.attachments || [];
    const fileArray = Array.from(files);

    // Pre-validate for user feedback
    const { valid, errors } = validateFiles(fileArray, existingAttachments.length, 10, 20 * 1024 * 1024, 5 * 1024 * 1024);

    if (errors.length > 0) {
      for (const err of errors) {
        if (err.reason === 'limit') {
          addNotification({ type: 'warning', title: t('upload.limitReached'), message: t('upload.limitReachedDesc', { max: 10 }) });
          break;
        } else if (err.reason === 'size') {
          addNotification({ type: 'warning', title: t('upload.fileTooLarge'), message: err.message });
        } else if (err.reason === 'type') {
          addNotification({ type: 'warning', title: t('upload.unsupportedType'), message: err.message });
        }
      }
    }

    if (valid.length === 0) return;

    // Toast: uploading
    addNotification({ type: 'info', title: t('upload.started'), message: t('upload.startedDesc', { count: valid.length }) });

    try {
      const newAttachments = await processFiles(files, existingAttachments);
      if (newAttachments.length > 0) {
        const allAttachments = [...(await readFreshAttachments()), ...newAttachments];
        await apiClient.issues.update(issueId, { attachments: allAttachments } as any);
        queryClient.invalidateQueries({ queryKey: ['issue', issueId] });
        addNotification({ type: 'success', title: t('upload.success'), message: t('upload.successDesc', { count: newAttachments.length }) });
      }
    } catch (err) {
      console.error('[Upload] Failed to save attachments:', err);
      addNotification({ type: 'warning', title: t('upload.error'), message: t('upload.errorDesc') });
    }
  }, [issue, issueId, apiClient, queryClient, processFiles, readFreshAttachments, addNotification, t]);

  const handleRetryFile = useCallback(async (fileId: string) => {
    if (!issue) return;
    const existingAttachments = issue.attachments || [];
    const result = await retryFile(fileId, existingAttachments);
    if (result) {
      try {
        const allAttachments = [...(await readFreshAttachments()), result];
        await apiClient.issues.update(issueId, { attachments: allAttachments } as any);
        queryClient.invalidateQueries({ queryKey: ['issue', issueId] });
        addNotification({ type: 'success', title: t('upload.success'), message: t('upload.successDesc', { count: 1 }) });
      } catch {
        addNotification({ type: 'warning', title: t('upload.error'), message: t('upload.errorDesc') });
      }
    }
  }, [issue, issueId, apiClient, queryClient, retryFile, readFreshAttachments, addNotification, t]);

  // ── Paste handler (skip when focused inside NotionEditor) ──
  useEffect(() => {
    const handlePaste = (e: ClipboardEvent) => {
      if (!panelRef.current) return;
      // If Novel/ProseMirror already handled this paste, skip
      if (e.defaultPrevented) return;
      // Don't intercept pastes in the Notion editor or other contenteditable areas
      // Check both activeElement AND event target (covers edge cases)
      const elements = [document.activeElement, e.target as Element].filter(Boolean);
      for (const el of elements) {
        if (!el) continue;
        const isEditable = el.getAttribute?.('contenteditable') === 'true'
          || (el as HTMLElement).tagName === 'TEXTAREA'
          || (el as HTMLElement).tagName === 'INPUT'
          || el.closest?.('[data-notion-editor]')
          || el.closest?.('.novel-editor')
          || el.closest?.('.ProseMirror')
          || el.closest?.('.tiptap');
        if (isEditable) return;
      }

      const items = e.clipboardData?.items;
      if (!items) return;
      const pasteFiles: File[] = [];
      for (const item of Array.from(items)) {
        if (item.kind === 'file') {
          const file = item.getAsFile();
          if (file) pasteFiles.push(file);
        }
      }
      if (pasteFiles.length > 0) {
        e.preventDefault();
        handleFileUpload(pasteFiles);
      }
    };
    document.addEventListener('paste', handlePaste);
    return () => document.removeEventListener('paste', handlePaste);
  }, [handleFileUpload]);

  // ── Drag & Drop (with counter to avoid flickering) ──
  const handleDragEnter = useCallback((e: React.DragEvent) => {
    e.preventDefault();
    e.stopPropagation();
    dragCounter.current += 1;
    if (e.dataTransfer.types.includes('Files')) {
      setIsDragging(true);
    }
  }, []);
  const handleDragOver = useCallback((e: React.DragEvent) => {
    e.preventDefault();
    e.stopPropagation();
  }, []);
  const handleDragLeave = useCallback((e: React.DragEvent) => {
    e.preventDefault();
    e.stopPropagation();
    dragCounter.current -= 1;
    if (dragCounter.current <= 0) {
      dragCounter.current = 0;
      setIsDragging(false);
    }
  }, []);
  const handleDrop = useCallback((e: React.DragEvent) => {
    e.preventDefault();
    e.stopPropagation();
    dragCounter.current = 0;
    setIsDragging(false);
    handleFileUpload(e.dataTransfer.files);
  }, [handleFileUpload]);

  const handleAnnotationSave = useCallback(async (annotatedBase64: string) => {
    if (!issue || annotatingIndex === null) return;
    const all = [...(issue.attachments || [])];
    const images = all.filter(
      (a) => a.mime_type?.startsWith('image/') || a.url?.startsWith('data:image/'),
    );
    const target = images[annotatingIndex];
    if (target) {
      const idx = all.indexOf(target);
      all[idx] = { ...target, url: annotatedBase64, mime_type: 'image/jpeg' };
      await apiClient.issues.update(issueId, { attachments: all } as any);
      queryClient.invalidateQueries({ queryKey: ['issue', issueId] });
    }
    setAnnotatingIndex(null);
    setLightboxIndex(null);
  }, [issue, annotatingIndex, issueId, apiClient, queryClient]);

  const handleDeleteAttachment = useCallback((attachmentUrl: string, imageIndex?: number) => {
    if (!issue) return;
    const all = issue.attachments || [];
    let next: typeof all;
    if (typeof imageIndex === 'number') {
      // Delete by index within image attachments to handle duplicates correctly
      const images = all.filter((a) => a.mime_type?.startsWith('image/') || a.url?.startsWith('data:image/'));
      const toRemove = images[imageIndex];
      if (!toRemove) return;
      // Find the actual index in the full array (first match by reference)
      const actualIdx = all.indexOf(toRemove);
      next = actualIdx >= 0 ? [...all.slice(0, actualIdx), ...all.slice(actualIdx + 1)] : all;
    } else {
      // Fallback: remove first match by URL (for backward compat)
      const idx = all.findIndex((a) => a.url === attachmentUrl);
      next = idx >= 0 ? [...all.slice(0, idx), ...all.slice(idx + 1)] : all;
    }
    apiClient.issues.update(issueId, { attachments: next } as any).then(() => {
      queryClient.invalidateQueries({ queryKey: ['issue', issueId] });
    });
  }, [issue, issueId, apiClient, queryClient]);

  const handleDeleteNonImageAttachment = useCallback((idx: number) => {
    if (!issue) return;
    const all = issue.attachments || [];
    const nonImages = all.filter((a) => !a.mime_type?.startsWith('image/') && !a.url?.startsWith('data:image/'));
    const toRemove = nonImages[idx];
    const next = all.filter((a) => a !== toRemove);
    apiClient.issues.update(issueId, { attachments: next } as any).then(() => {
      queryClient.invalidateQueries({ queryKey: ['issue', issueId] });
    });
  }, [issue, issueId, apiClient, queryClient]);

  const availableStatuses = statuses ?? STATUS_OPTIONS;

  // Get image attachments for lightbox
  const imageAttachments = useMemo(
    () => (issue?.attachments || []).filter(
      (a) => a.mime_type?.startsWith('image/') || a.url?.startsWith('data:image/'),
    ),
    [issue?.attachments],
  );

  const nonImageAttachments = useMemo(
    () => (issue?.attachments || []).filter(
      (a) => !a.mime_type?.startsWith('image/') && !a.url?.startsWith('data:image/'),
    ),
    [issue?.attachments],
  );

  // S3-backed attachments (separate `attachments` table). The API presigns
  // storage_url so these are directly fetchable/previewable. Mapped to the
  // inline Attachment shape for unified rendering (read-only, no inline delete).
  const tableAttachments = useMemo<Attachment[]>(
    () =>
      ((issue as Issue & { file_attachments?: import('@/lib/types').FileAttachment[] })?.file_attachments || [])
        .filter((f) => !!f.storage_url)
        .map((f) => ({
          url: f.storage_url as string,
          name: f.filename,
          size: f.size_bytes ?? 0,
          mime_type: f.content_type ?? '',
        })),
    [issue],
  );

  // ── Loading State ──
  if (isLoading || !issue) {
    return (
      <>
        <div className="fixed inset-0 z-40 bg-black/30 dark:bg-black/40 hidden md:block" aria-hidden="true" onClick={() => descriptionIsDirty.current ? setShowUnsavedModal(true) : onClose()} />
        <div
          ref={panelRef}
          className="fixed inset-0 md:inset-y-0 md:left-auto md:right-0 z-50 h-[100dvh] w-full md:w-[75vw] md:max-w-5xl bg-bg md:border-l border-border flex flex-col animate-slide-in-right overflow-hidden safe-pt safe-pb safe-pl safe-pr"
        >
          {/* Header skeleton */}
          <div className="flex items-center justify-between border-b border-border px-3 sm:px-4 py-2 sm:py-2.5 shrink-0">
            <div className="flex items-center gap-2">
              <div className="h-4 w-4 animate-pulse rounded-sm bg-surface-hover" />
              <div className="h-4 w-20 animate-pulse rounded bg-surface-hover" />
            </div>
            <button
              onClick={() => descriptionIsDirty.current ? setShowUnsavedModal(true) : onClose()}
              aria-label="Close issue drawer"
              className="rounded-md p-1 text-secondary hover:bg-surface-hover hover:text-primary transition-colors shrink-0"
            >
              <X size={16} />
            </button>
          </div>
          <IssueDrawerSkeleton />
        </div>
      </>
    );
  }

  const TypeIcon = TYPE_CONFIG[issue.type]?.icon || FileText;
  const typeColor = TYPE_CONFIG[issue.type]?.color || 'text-secondary';
  const currentStatus = availableStatuses.find((s) => s.key === issue.status);
  const currentPriority = PRIORITY_OPTIONS.find((p) => p.key === issue.priority);

  return (
    <>
      {/* Backdrop — hidden on mobile since drawer is full-screen */}
      <div className="fixed inset-0 z-40 bg-black/30 dark:bg-black/40 hidden md:block" aria-hidden="true" onClick={() => descriptionIsDirty.current ? setShowUnsavedModal(true) : onClose()} />

      {/* Panel — full-screen on mobile, side panel on tablet+ */}
      <div
        ref={panelRef}
        role="dialog"
        aria-modal="true"
        aria-labelledby="issue-drawer-title"
        className="fixed inset-0 md:inset-y-0 md:left-auto md:right-0 z-50 h-[100dvh] w-full md:w-[75vw] md:max-w-5xl bg-bg md:border-l border-border md:shadow-2xl flex flex-col animate-slide-in-right overflow-hidden safe-pt safe-pb safe-pl safe-pr"
      >
        {/* ── Header ── */}
        <div className="flex items-center justify-between gap-2 border-b border-border px-3 sm:px-4 py-2 sm:py-2.5 shrink-0">
          <div className="flex min-w-0 flex-1 items-center gap-1.5 sm:gap-2">
            <TypeIcon size={14} className={cn(typeColor, 'shrink-0')} />
            <CopyableId id={issue.display_id} className="text-[11px] sm:text-sm font-semibold text-accent shrink-0" iconSize={12} />
            <span className="hidden sm:inline text-[10px] text-muted shrink-0">· {timeAgo(issue.created_at)}</span>
            {(issue.created_by_name || issue.created_by_id) && (() => {
              const { name: creatorName, via: creatorVia } = creatorIdentity(issue, resolveUserName);
              return (
                <div
                  className="hidden sm:flex items-center gap-1.5 min-w-0"
                  title={creatorVia ? `${creatorName} · via ${creatorVia}` : creatorName}
                >
                  <span className="text-[10px] text-muted shrink-0">by</span>
                  <div className="h-5 w-5 rounded-full bg-accent/20 border border-accent/30 flex items-center justify-center text-[8px] font-mono font-bold text-accent">
                    {creatorName.slice(0, 2).toUpperCase()}
                  </div>
                  <span className="text-[11px] text-secondary font-medium truncate max-w-[120px]">
                    {creatorName}
                  </span>
                  {creatorVia && (
                    <span className="text-[10px] text-muted truncate max-w-[110px]">via {creatorVia}</span>
                  )}
                </div>
              );
            })()}
          </div>
          <button
            onClick={() => descriptionIsDirty.current ? setShowUnsavedModal(true) : onClose()}
            aria-label="Close issue drawer"
            className="rounded-md p-1 text-secondary hover:bg-surface-hover hover:text-primary transition-colors shrink-0"
          >
            <X size={16} aria-hidden="true" />
          </button>
        </div>

        {/* ── Body: Two-column layout ── */}
        <div className="flex-1 min-h-0 overflow-y-auto overscroll-contain md:overflow-hidden">
          <div className="flex min-h-full flex-col md:h-full md:flex-row">
            {/* LEFT COLUMN: Title, Description, Comments */}
            <div className="flex-1 min-w-0 space-y-5 border-b border-border p-4 pb-5 sm:p-5 md:border-b-0 md:border-r md:p-6 md:overflow-y-auto">
              {/* Title */}
              <div>
                {editingTitle ? (
                  <input
                    type="text"
                    value={titleDraft}
                    onChange={(e) => setTitleDraft(e.target.value)}
                    onBlur={handleTitleSave}
                    onKeyDown={(e) => {
                      if (e.key === 'Enter') handleTitleSave();
                      if (e.key === 'Escape') setEditingTitle(false);
                    }}
                    autoFocus
                    aria-label={t('issueDrawer.editTitle') || 'Edit issue title'}
                    className="w-full bg-transparent text-sm md:text-[15px] font-semibold text-primary outline-none border-b border-accent pb-1"
                  />
                ) : (
                  <h2
                    id="issue-drawer-title"
                    onClick={() => {
                      setTitleDraft(issue.title);
                      setEditingTitle(true);
                    }}
                    className="text-sm md:text-[15px] font-semibold text-primary cursor-pointer hover:text-accent transition-colors leading-snug"
                  >
                    {issue.title}
                  </h2>
                )}
              </div>

              {/* Description */}
              <DescriptionView
                description={issue.description}
                editing={editingDescription}
                editAsMarkdown={descriptionAsMarkdown}
                draft={descriptionDraft}
                hasUnsavedChanges={hasUnsavedDescription}
                isSaving={updateMutation.isPending}
                onStartEdit={startDescriptionEdit}
                onDraftChange={changeDescriptionDraft}
                onSave={handleDescriptionSave}
                onCancel={cancelDescriptionEdit}
                t={t}
              />

              {/* Divider */}
              <div className="border-t border-border" />

              {/* Comments & Activity Tabs */}
              <div>
                <div className="flex items-center gap-1 mb-3">
                  <button
                    onClick={() => setActiveTab('comments')}
                    className={`px-3 py-1.5 text-[11px] font-medium rounded-md transition-colors ${activeTab === 'comments' ? 'bg-accent/10 text-accent' : 'text-muted hover:text-secondary'}`}
                  >
                    Comments {issue.comments?.length ? `(${issue.comments.length})` : ''}
                  </button>
                  <button
                    onClick={() => setActiveTab('activity')}
                    className={`px-3 py-1.5 text-[11px] font-medium rounded-md transition-colors ${activeTab === 'activity' ? 'bg-accent/10 text-accent' : 'text-muted hover:text-secondary'}`}
                  >
                    Activity
                  </button>
                </div>

                {activeTab === 'comments' ? (
                  <CommentSection
                    comments={issue.comments || []}
                    commentText={commentText}
                    onCommentTextChange={setCommentText}
                    onSubmit={handleSubmitComment}
                    isPending={commentMutation.isPending}
                    error={commentMutation.isError ? (commentMutation.error instanceof Error ? commentMutation.error.message : '') || t('issueDrawer.commentErrorDesc', { defaultValue: 'Check your connection and try again.' }) : null}
                    members={orgMembers}
                    t={t}
                    issueId={issue.id}
                    currentUserId={currentUserId}
                    isAdmin={isAdmin}
                    onEditComment={(commentId, body) => updateCommentMutation.mutate({ commentId, body })}
                    onDeleteComment={(commentId) => deleteCommentMutation.mutate(commentId)}
                  />
                ) : (
                  <ActivityTimeline issueId={issue.id} reporterName={issue.reporter_name || issue.reporter_email} />
                )}
              </div>

              {/* GitHub Integration */}
              <GitHubSection issueId={issueId} />

              {/* Activity Feed */}
              <div className="border-t border-border pt-3">
                <label className="flex items-center gap-1.5 text-[10px] text-muted mb-2 uppercase tracking-wider font-medium">
                  <Activity size={10} />
                  {t('issueDrawer.activity')}
                </label>
                {/* Timestamps */}
                <div className="space-y-1.5 text-[11px] text-muted mb-3">
                  <div className="flex items-center gap-1.5">
                    <Calendar size={10} />
                    <span>{t('issueDrawer.createdTime', { time: timeAgo(issue.created_at) })}</span>
                  </div>
                  <div className="flex items-center gap-1.5">
                    <Calendar size={10} />
                    <span>{t('issueDrawer.updatedTime', { time: timeAgo(issue.updated_at) })}</span>
                  </div>
                  {issue.qualified_at && (
                    <div className="flex items-center gap-1.5">
                      <CheckCircle2 size={10} className="text-green-500" />
                      <span>{t('issueDrawer.qualifiedTime', { time: timeAgo(issue.qualified_at) })}</span>
                    </div>
                  )}
                </div>
                {/* Sub-issues section */}
                <SubIssuesSection
                  parentIssue={issue}
                  childIssues={childIssues}
                  projectId={resolvedProjectId!}
                  t={t}
                />

                {/* Activity summary: contributors + timing */}
                <IssueActivitySummary
                  issueId={issueId}
                  createdAt={issue.created_at}
                  closedAt={issue.closed_at ?? null}
                />

                {/* Activity log timeline */}
                <ActivityFeed issueId={issueId} limit={15} compact />
              </div>
            </div>

            {/* RIGHT COLUMN: Metadata Sidebar */}
            <div className="w-full shrink-0 space-y-3 bg-surface/30 p-2.5 pb-4 sm:p-4 sm:pb-5 md:w-56 md:p-3 md:pb-3 md:overflow-y-auto lg:w-60">
              <MetadataSidebar
                issue={issue}
                availableStatuses={availableStatuses}
                currentStatus={currentStatus}
                currentPriority={currentPriority}
                orgMembers={orgMembers}
                resolveUserName={resolveUserName}
                projectTags={projectTags}
                projectMilestones={projectMilestones}
                projectSprints={projectSprints}
                showTagPicker={showTagPicker}
                setShowTagPicker={setShowTagPicker}
                newTagName={newTagName}
                setNewTagName={setNewTagName}
                showAssigneePicker={showAssigneePicker}
                setShowAssigneePicker={setShowAssigneePicker}
                editingDueDate={editingDueDate}
                setEditingDueDate={setEditingDueDate}
                onFieldUpdate={handleFieldUpdate}
                onToggleTag={handleToggleTag}
                onCreateAndAddTag={handleCreateAndAddTag}
                t={t}
              />

              {/* Divider */}
              <div className="border-t border-border" />

              {/* Attachments */}
              <AttachmentSection
                imageAttachments={imageAttachments}
                nonImageAttachments={nonImageAttachments}
                tableAttachments={tableAttachments}
                pendingFiles={pendingFiles}
                isUploading={isUploading}
                isDragging={isDragging}
                onDragEnter={handleDragEnter}
                onDragOver={handleDragOver}
                onDragLeave={handleDragLeave}
                onDrop={handleDrop}
                onFileUpload={handleFileUpload}
                onDeleteImage={handleDeleteAttachment}
                onDeleteNonImage={handleDeleteNonImageAttachment}
                onRetryFile={handleRetryFile}
                onRemovePending={removePending}
                onLightbox={setLightboxIndex}
                onPreview={setViewerAttachment}
                t={t}
              />

              {/* Divider */}
              <div className="border-t border-border" />

              {/* TLDRs */}
              {issue.tldrs && issue.tldrs.length > 0 && (
                <div>
                  <label className="flex items-center gap-1.5 text-[10px] text-muted mb-2 uppercase tracking-wider font-medium">
                    <Bot size={10} />
                    {t('issueDrawer.agentTldrs')}
                  </label>
                  <div className="space-y-2">
                    {issue.tldrs.map((tldr: TLDR) => (
                      <TldrCard key={tldr.id} tldr={tldr} />
                    ))}
                  </div>
                </div>
              )}

              {/* Public Run Card (publish / unpublish completed agent sessions) */}
              <AgentRunCard issueId={issueId} />
            </div>
          </div>
        </div>
      </div>

      {/* Image Lightbox */}
      {lightboxIndex !== null && imageAttachments.length > 0 && annotatingIndex === null && (
        <ImageLightbox
          images={imageAttachments.map((a) => ({ url: a.url, name: a.name }))}
          currentIndex={lightboxIndex}
          onClose={() => setLightboxIndex(null)}
          onNavigate={setLightboxIndex}
          onAnnotate={(idx) => setAnnotatingIndex(idx)}
        />
      )}

      {/* Image Annotator */}
      {annotatingIndex !== null && imageAttachments[annotatingIndex] && (
        <ImageAnnotator
          imageUrl={imageAttachments[annotatingIndex].url}
          imageName={imageAttachments[annotatingIndex].name}
          onSave={handleAnnotationSave}
          onClose={() => setAnnotatingIndex(null)}
        />
      )}

      {/* Universal attachment viewer (PDF / HTML / image / fallback) */}
      {viewerAttachment && (
        <AttachmentViewer
          attachment={viewerAttachment}
          onClose={() => setViewerAttachment(null)}
        />
      )}

      {/* Unsaved Changes Modal */}
      {showUnsavedModal && (
        <div className="fixed inset-0 z-[60] flex items-center justify-center">
          <div className="fixed inset-0 bg-black/50 dark:bg-black/60" onClick={() => setShowUnsavedModal(false)} />
          <div className="relative z-10 w-full max-w-sm mx-4 rounded-xl bg-surface border border-border shadow-2xl p-6 animate-in fade-in zoom-in-95 duration-150">
            <div className="flex items-center gap-3 mb-3">
              <div className="flex-shrink-0 w-10 h-10 rounded-full bg-amber-500/10 flex items-center justify-center">
                <AlertTriangle size={20} className="text-amber-500" />
              </div>
              <div>
                <h3 className="text-sm font-semibold text-primary">{t('unsavedModal.title')}</h3>
                <p className="text-xs text-muted mt-0.5">{t('unsavedModal.description')}</p>
              </div>
            </div>
            <div className="flex items-center gap-2 mt-5">
              <button
                onClick={() => setShowUnsavedModal(false)}
                className="flex-1 rounded-lg border border-border px-3 py-2 text-xs font-medium text-secondary hover:bg-surface-hover transition-colors"
              >
                {t('unsavedModal.cancel')}
              </button>
              <button
                onClick={handleDiscardAndClose}
                className="flex-1 rounded-lg border border-red-500/30 bg-red-500/10 px-3 py-2 text-xs font-medium text-red-600 dark:text-red-400 hover:bg-red-500/20 transition-colors"
              >
                {t('unsavedModal.discard')}
              </button>
              <button
                onClick={handleSaveAndClose}
                className="flex-1 rounded-lg bg-accent px-3 py-2 text-xs font-medium text-black hover:bg-accent-hover transition-colors"
              >
                {t('unsavedModal.save')}
              </button>
            </div>
          </div>
        </div>
      )}
    </>
  );
}

/* ═══════════════════════════════════════════════════
   Sub-components
   ═══════════════════════════════════════════════════ */

/* ── Loading Skeleton ─────────────────────────── */

function LoadingSkeleton() {
  return (
    <div className="p-4 space-y-4 animate-pulse">
      {/* Header skeleton */}
      <div className="flex items-center gap-2">
        <div className="h-4 w-16 rounded bg-surface-hover" />
        <div className="h-4 w-32 rounded bg-surface-hover" />
      </div>
      {/* Title skeleton */}
      <div className="h-6 w-3/4 rounded bg-surface-hover" />
      {/* Two-column skeleton */}
      <div className="flex gap-4">
        <div className="flex-1 space-y-3">
          <div className="h-4 w-full rounded bg-surface-hover" />
          <div className="h-4 w-5/6 rounded bg-surface-hover" />
          <div className="h-4 w-2/3 rounded bg-surface-hover" />
          <div className="h-24 w-full rounded bg-surface-hover" />
        </div>
        <div className="w-56 space-y-3">
          <div className="h-4 w-full rounded bg-surface-hover" />
          <div className="h-4 w-full rounded bg-surface-hover" />
          <div className="h-4 w-3/4 rounded bg-surface-hover" />
          <div className="h-4 w-full rounded bg-surface-hover" />
          <div className="h-4 w-2/3 rounded bg-surface-hover" />
        </div>
      </div>
    </div>
  );
}

/* ── Description View ─────────────────────────── */

interface DescriptionViewProps {
  description: string | null;
  editing: boolean;
  editAsMarkdown: boolean;
  draft: string;
  hasUnsavedChanges: boolean;
  isSaving: boolean;
  onStartEdit: () => void;
  onDraftChange: (v: string) => void;
  onSave: () => void;
  onCancel: () => void;
  t: (key: string, vars?: Record<string, string | number>) => string;
}

/**
 * A description is either rich HTML written in this editor, or Markdown /
 * plain text (agents, the API, imports). Markdown is edited as Markdown: the
 * rich editor cannot round-trip it (code blocks, nested lists and marks inside
 * list items were lost, and the text was saved back as HTML).
 */
function isHtmlDescription(text: string | null): boolean {
  return (text || '').trim().startsWith('<');
}

function TicketPointsBody({ text, muted = false }: { text: string; muted?: boolean }) {
  const { items, ordered } = splitTicketPoints(text);
  const textClass = muted ? 'text-secondary' : 'text-primary';
  if (items.length <= 1) {
    return (
      <p className={cn('text-[12.5px] font-normal leading-[1.5] whitespace-pre-line', textClass)}>
        {items[0] ?? text}
      </p>
    );
  }
  return (
    <ul className="space-y-1">
      {items.map((item, idx) => (
        <li
          key={idx}
          className={cn(
            'grid grid-cols-[16px_1fr] gap-1.5 items-baseline text-[12.5px] font-normal leading-[1.5]',
            textClass,
          )}
        >
          <span
            className={
              ordered
                ? 'font-mono text-[11px] text-muted tabular-nums'
                : 'text-muted/70 text-center text-[12px]'
            }
          >
            {ordered ? `${idx + 1}.` : '•'}
          </span>
          <span>{item}</span>
        </li>
      ))}
    </ul>
  );
}

function StructuredDescription({ content }: { content: string }) {
  const parsed = useMemo(() => parseTicketMarkdown(content), [content]);

  if (!parsed.isStructured) {
    return (
      <div className="issue-desc-prose [&_p]:whitespace-pre-line">
        <MarkdownRenderer content={content} />
      </div>
    );
  }

  return (
    <div className="space-y-2.5">
      {(parsed.currentText || parsed.expectedText) && (
        <div className="space-y-2.5">
          {parsed.currentText && (
            <div className="border-l-2 border-border pl-3">
              <div className="text-[10px] font-medium uppercase tracking-wider text-muted mb-0.5">
                {parsed.currentLabel}
              </div>
              <TicketPointsBody text={parsed.currentText} muted />
            </div>
          )}
          {parsed.expectedText && (
            <div className="border-l-2 border-accent pl-3">
              <div className="text-[10px] font-medium uppercase tracking-wider text-accent mb-0.5">
                {parsed.expectedLabel}
              </div>
              <TicketPointsBody text={parsed.expectedText} />
            </div>
          )}
        </div>
      )}

      {parsed.topExtraMarkdown && (
        <div className="issue-desc-prose [&_p]:whitespace-pre-line">
          <MarkdownRenderer content={parsed.topExtraMarkdown} />
        </div>
      )}

      {parsed.openQuestions.length > 0 && (
        <div className="rounded-md border border-amber-500/25 bg-amber-500/5 px-2.5 py-1.5 text-[12px]">
          <div className="text-[10px] font-medium uppercase tracking-wider text-amber-600 dark:text-amber-400 mb-0.5">
            À arbitrer ({parsed.openQuestions.length})
          </div>
          <ul className="list-disc pl-4 space-y-0.5 font-normal text-secondary">
            {parsed.openQuestions.map((q, idx) => (
              <li key={idx}>{q}</li>
            ))}
          </ul>
        </div>
      )}

      {parsed.capturesMarkdown && (
        <div className="issue-desc-prose [&_img]:max-w-full [&_img]:rounded-md [&_img]:border [&_img]:border-border [&_img]:my-1.5">
          <MarkdownRenderer content={parsed.capturesMarkdown} />
        </div>
      )}

      {(parsed.detailsMarkdown || parsed.contextMarkdown) && (
        <div className="pt-1 border-t border-border divide-y divide-border">
          {parsed.detailsMarkdown && (
            <details className="group">
              <summary
                onDoubleClick={(e) => e.stopPropagation()}
                className="flex items-center justify-between gap-2 py-2 px-0.5 text-[12px] font-medium text-secondary cursor-pointer select-none hover:text-primary transition-colors list-none [&::-webkit-details-marker]:hidden focus:outline-none focus-visible:ring-1 focus-visible:ring-accent/40 rounded-sm"
              >
                <span className="flex items-center gap-1.5">
                  <ChevronRight size={12} className="text-muted transition-transform group-open:rotate-90" />
                  Détails &amp; dossier dev
                </span>
                <span className="text-[11px] font-normal text-muted tabular-nums">
                  {parsed.detailsCount} {parsed.detailsCount > 1 ? 'points' : 'point'}
                </span>
              </summary>
              <div className="pb-2.5 pl-4 issue-desc-prose [&_p]:whitespace-pre-line">
                <MarkdownRenderer content={parsed.detailsMarkdown} />
              </div>
            </details>
          )}

          {parsed.contextMarkdown && (
            <details className="group">
              <summary
                onDoubleClick={(e) => e.stopPropagation()}
                className="flex items-center gap-1.5 py-1.5 px-0.5 text-[11.5px] font-normal text-muted cursor-pointer select-none hover:text-secondary transition-colors list-none [&::-webkit-details-marker]:hidden focus:outline-none focus-visible:ring-1 focus-visible:ring-accent/40 rounded-sm"
              >
                <ChevronRight size={12} className="transition-transform group-open:rotate-90" />
                Contexte technique
              </summary>
              <div className="pb-2 pl-4 issue-desc-prose text-secondary [&_p]:whitespace-pre-line">
                <MarkdownRenderer content={parsed.contextMarkdown} />
              </div>
            </details>
          )}
        </div>
      )}
    </div>
  );
}

function DescriptionView({ description, editing, editAsMarkdown, draft, hasUnsavedChanges, isSaving, onStartEdit, onDraftChange, onSave, onCancel, t }: DescriptionViewProps) {
  if (editing) {
    return (
      <div>
        <label className="flex items-center gap-1.5 text-[10px] text-muted mb-1.5 uppercase tracking-wider font-medium">
          <FileText size={10} />
          {t('issueDrawer.description')}
          {isSaving && (
            <span className="ml-auto flex items-center gap-1 text-[9px] text-accent font-normal normal-case tracking-normal">
              <div className="h-2 w-2 rounded-full border border-accent border-t-transparent animate-spin" />
              {t('issueDrawer.autoSaving')}
            </span>
          )}
          {!isSaving && !hasUnsavedChanges && editing && (
            <span className="ml-auto flex items-center gap-1 text-[9px] text-emerald-500 font-normal normal-case tracking-normal">
              <CheckCircle2 size={9} />
              {t('issueDrawer.autoSaved')}
            </span>
          )}
        </label>
        <div className="rounded-lg bg-surface border border-border overflow-hidden">
          {editAsMarkdown ? (
            <textarea
              autoFocus
              value={draft}
              onChange={(e) => onDraftChange(e.target.value)}
              placeholder={t('issueDrawer.descriptionPlaceholder')}
              rows={Math.min(30, Math.max(8, draft.split('\n').length + 1))}
              className="block w-full min-h-[160px] resize-y bg-transparent p-3 font-mono text-[11px] leading-relaxed text-primary placeholder-muted outline-none"
            />
          ) : (
            <div className="min-h-[160px] issue-desc-prose">
              <NotionEditor
                initialContent={draft}
                onChange={onDraftChange}
                placeholder={t('issueDrawer.descriptionPlaceholder')}
              />
            </div>
          )}
          <div className="flex items-center justify-between border-t border-border px-3 py-1.5">
            <div className="flex items-center gap-2">
              <button
                onClick={onCancel}
                className="text-[11px] text-muted hover:text-primary transition-colors"
              >
                {t('common.cancel')}
              </button>
              <span className="text-[9px] text-muted/40">{t('issueDrawer.autoSaveHint')}</span>
            </div>
            <button
              onClick={onSave}
              className="rounded-md bg-accent px-2.5 py-1 text-[11px] font-medium text-black hover:bg-accent-hover transition-colors"
            >
              {t('issueDrawer.descriptionSave')}
            </button>
          </div>
        </div>
      </div>
    );
  }

  return (
    <div>
      <label className="flex items-center gap-1.5 text-[10px] text-muted mb-1.5 uppercase tracking-wider font-medium">
        <FileText size={10} />
        {t('issueDrawer.description')}
        <button
          type="button"
          onClick={onStartEdit}
          className="text-[9px] text-muted/50 ml-1 normal-case tracking-normal hover:text-accent transition-colors"
        >
          {t('issueDrawer.descriptionEdit')}
        </button>
      </label>
      {description ? (
        <div
          onDoubleClick={onStartEdit}
          className="rounded-lg bg-surface border border-border p-4 cursor-text hover:border-accent/30 transition-colors min-h-[80px]"
        >
          {isHtmlDescription(description) ? (
            <div
              className="issue-desc-prose prose prose-xs dark:prose-invert prose-headings:text-primary prose-p:text-secondary prose-li:text-secondary prose-a:text-accent prose-img:rounded-lg prose-img:border prose-img:border-border max-w-none text-[11px] leading-relaxed [&_img]:max-w-full [&_img]:my-2"
              dangerouslySetInnerHTML={{ __html: DOMPurify.sanitize(description, { ADD_DATA_URI_TAGS: ['img'], ADD_ATTR: ['target'], ALLOWED_URI_REGEXP: /^(?:(?:https?|data):)/i }) }}
            />
          ) : (
            <StructuredDescription content={description} />
          )}
        </div>
      ) : (
        <p
          className="text-xs text-muted italic cursor-pointer hover:text-accent transition-colors py-2"
          onDoubleClick={onStartEdit}
        >
          {t('issueDrawer.noDescription')}
        </p>
      )}
    </div>
  );
}

/* ── Metadata Sidebar ─────────────────────────── */

interface MetadataSidebarProps {
  issue: Issue;
  availableStatuses: ProjectStatus[] | typeof STATUS_OPTIONS;
  currentStatus: ProjectStatus | { key: string; label: string; color: string } | undefined;
  currentPriority: (typeof PRIORITY_OPTIONS)[number] | undefined;
  orgMembers: any[];
  resolveUserName: (userId?: string | null, fallbackName?: string | null) => string;
  projectTags: ProjectTag[];
  projectMilestones: Milestone[];
  projectSprints: Sprint[];
  showTagPicker: boolean;
  setShowTagPicker: (v: boolean) => void;
  newTagName: string;
  setNewTagName: (v: string) => void;
  showAssigneePicker: boolean;
  setShowAssigneePicker: (v: boolean) => void;
  editingDueDate: boolean;
  setEditingDueDate: (v: boolean) => void;
  onFieldUpdate: (field: string, value: unknown) => void;
  onToggleTag: (tagName: string) => void;
  onCreateAndAddTag: () => void;
  t: (key: string, vars?: Record<string, string | number>) => string;
}

function MetadataSidebar({
  issue,
  availableStatuses,
  currentStatus,
  currentPriority,
  orgMembers,
  resolveUserName,
  projectTags,
  projectMilestones,
  projectSprints,
  showTagPicker,
  setShowTagPicker,
  newTagName,
  setNewTagName,
  showAssigneePicker,
  setShowAssigneePicker,
  editingDueDate,
  setEditingDueDate,
  onFieldUpdate,
  onToggleTag,
  onCreateAndAddTag,
  t,
}: MetadataSidebarProps) {
  const [showMilestonePicker, setShowMilestonePicker] = useState(false);
  const [showSprintPicker, setShowSprintPicker] = useState(false);
  const [showEstimatePicker, setShowEstimatePicker] = useState(false);
  const TypeIcon = TYPE_CONFIG[issue.type]?.icon || FileText;
  const typeColor = TYPE_CONFIG[issue.type]?.color || 'text-secondary';
  const sla = evaluateIssueSla(issue);

  return (
    <>
      {/* Status */}
      <SidebarField label={t('issueDrawer.status')}>
        <DropdownSelect
          value={issue.status}
          options={availableStatuses.map((s) => ({
            key: s.key,
            label: s.label,
            color: s.color,
          }))}
          onChange={(v) => onFieldUpdate('status', v)}
          renderSelected={() => (
            <span className="flex items-center gap-1.5">
              <span
                className="h-2 w-2 rounded-full shrink-0"
                style={{ backgroundColor: currentStatus?.color }}
              />
              <span className="text-xs text-primary truncate">
                {currentStatus?.label || issue.status}
              </span>
            </span>
          )}
        />
        <StatusTime
          issueId={issue.id}
          status={issue.status}
          statusChangedAt={issue.status_changed_at}
          createdAt={issue.created_at}
          closedAt={issue.closed_at ?? null}
          labelFor={(key) => availableStatuses.find((s) => s.key === key)?.label ?? key}
          t={t}
        />
      </SidebarField>

      {/* Priority */}
      <SidebarField label={t('issueDrawer.priority')}>
        <DropdownSelect
          value={issue.priority || ''}
          options={[
            { key: '', label: 'None', color: '#555' },
            ...PRIORITY_OPTIONS.map((p) => ({
              key: p.key,
              label: p.label,
              color: p.color,
            })),
          ]}
          onChange={(v) => onFieldUpdate('priority', v || null)}
          renderSelected={() => (
            <span className="flex items-center gap-1.5">
              {currentPriority ? (
                <>
                  <currentPriority.icon size={12} style={{ color: currentPriority.color }} />
                  <span className="text-xs text-primary">{currentPriority.label}</span>
                </>
              ) : (
                <span className="text-xs text-muted">{t('issueDrawer.none')}</span>
              )}
            </span>
          )}
        />
      </SidebarField>

      {/* Type — editable for the same reason status and priority are: the
          classification is a first guess (often the assistant's) and gets
          corrected once someone reads the ticket. A read-only badge forced a
          delete-and-recreate. */}
      <SidebarField label={t('issueDrawer.type')}>
        <DropdownSelect
          value={issue.type}
          options={TYPE_OPTIONS}
          onChange={(v) => {
            if (v !== issue.type) onFieldUpdate('type', v);
          }}
          renderSelected={() => (
            <span className="flex items-center gap-1.5">
              <TypeIcon size={12} className={typeColor} />
              <span className="text-xs text-primary">
                {TYPE_CONFIG[issue.type]?.label || issue.type || 'Issue'}
              </span>
            </span>
          )}
        />
      </SidebarField>

      {/* Source */}
      <SidebarField label={t('issueDrawer.source')}>
        <span className="text-xs text-secondary capitalize px-1.5 py-0.5">{issue.source}</span>
      </SidebarField>

      {/* SLA */}
      <SidebarField label={t('sla.label')}>
        <div
          className={cn(
            'inline-flex rounded-full px-2 py-0.5 text-[10px] font-medium',
            sla.status === 'breached' && 'bg-red-500/15 text-red-400',
            sla.status === 'at_risk' && 'bg-amber-500/15 text-amber-400',
            sla.status === 'ok' && 'bg-blue-500/15 text-blue-300',
            sla.status === 'paused' && 'bg-violet-500/15 text-violet-300',
            sla.status === 'completed' && 'bg-emerald-500/15 text-emerald-400',
          )}
          title={sla.paused ? t('sla.paused.hint') : undefined}
        >
          {t(`sla.status.${sla.status}`)} · {t(sla.policy.labelKey)}
        </div>
      </SidebarField>

      {/* Milestone */}
      <MilestonePicker
        issue={issue}
        milestones={projectMilestones}
        showPicker={showMilestonePicker}
        setShowPicker={setShowMilestonePicker}
        onFieldUpdate={onFieldUpdate}
        t={t}
      />

      {/* Sprint */}
      <SidebarField label={t('issueDrawer.sprint')}>
        <div className="relative">
          <button
            onClick={() => setShowSprintPicker(!showSprintPicker)}
            className="flex items-center gap-1.5 rounded px-1.5 py-0.5 text-xs transition-colors hover:bg-surface-hover w-full text-left"
          >
            {issue.sprint_id ? (
              <span className="text-primary truncate">
                {projectSprints.find(s => s.id === issue.sprint_id)?.name || t('issueDrawer.unknownSprint')}
              </span>
            ) : (
              <span className="text-muted">{t('issueDrawer.noSprint')}</span>
            )}
          </button>
          {showSprintPicker && (
            <div className="absolute right-0 top-full z-20 mt-1 w-48 rounded-lg border border-border bg-surface py-1 shadow-xl max-h-40 overflow-y-auto">
              <button
                onClick={() => { onFieldUpdate('sprint_id', null); setShowSprintPicker(false); }}
                className="flex w-full items-center gap-2 px-3 py-1.5 text-xs text-secondary hover:bg-surface-hover"
              >
                {t('issueDrawer.noSprint')}
              </button>
              {projectSprints.map(s => (
                <button
                  key={s.id}
                  onClick={() => { onFieldUpdate('sprint_id', s.id); setShowSprintPicker(false); }}
                  className={cn(
                    'flex w-full items-center gap-2 px-3 py-1.5 text-xs transition-colors',
                    issue.sprint_id === s.id ? 'text-primary bg-surface-hover' : 'text-secondary hover:bg-surface-hover',
                  )}
                >
                  <span className={cn('h-2 w-2 rounded-full shrink-0',
                    s.status === 'active' ? 'bg-blue-500' : s.status === 'completed' ? 'bg-emerald-500' : 'bg-gray-400',
                  )} />
                  {s.name}
                  {issue.sprint_id === s.id && <span className="ml-auto text-accent">✓</span>}
                </button>
              ))}
            </div>
          )}
        </div>
      </SidebarField>

      {/* Estimate */}
      <SidebarField label={t('issueDrawer.estimate')}>
        <div className="relative">
          <button
            onClick={() => setShowEstimatePicker(!showEstimatePicker)}
            className="flex items-center gap-1.5 rounded px-1.5 py-0.5 text-xs transition-colors hover:bg-surface-hover w-full text-left"
          >
            {issue.estimate ? (
              <span className="text-primary font-mono">
                {{ 1: 'XS', 2: 'S', 3: 'M', 5: 'L', 8: 'XL' }[issue.estimate] || `${issue.estimate}pt`}
              </span>
            ) : (
              <span className="text-muted">{t('issueDrawer.noEstimate')}</span>
            )}
          </button>
          {showEstimatePicker && (
            <div className="absolute right-0 top-full z-20 mt-1 w-36 rounded-lg border border-border bg-surface py-1 shadow-xl">
              <button
                onClick={() => { onFieldUpdate('estimate', null); setShowEstimatePicker(false); }}
                className="flex w-full items-center px-3 py-1.5 text-xs text-secondary hover:bg-surface-hover"
              >
                {t('issueDrawer.noEstimate')}
              </button>
              {[{ v: 1, l: 'XS' }, { v: 2, l: 'S' }, { v: 3, l: 'M' }, { v: 5, l: 'L' }, { v: 8, l: 'XL' }].map(e => (
                <button
                  key={e.v}
                  onClick={() => { onFieldUpdate('estimate', e.v); setShowEstimatePicker(false); }}
                  className={cn(
                    'flex w-full items-center justify-between px-3 py-1.5 text-xs transition-colors',
                    issue.estimate === e.v ? 'text-primary bg-surface-hover' : 'text-secondary hover:bg-surface-hover',
                  )}
                >
                  <span className="font-mono">{e.l}</span>
                  <span className="text-muted">{e.v}pt</span>
                  {issue.estimate === e.v && <span className="text-accent">✓</span>}
                </button>
              ))}
            </div>
          )}
        </div>
      </SidebarField>

      {/* Divider */}
      <div className="border-t border-border" />

      {/* Assignees */}
      <div>
        <div className="flex items-center justify-between mb-1.5">
          <span className="text-[10px] text-muted uppercase tracking-wider font-medium flex items-center gap-1">
            <User size={10} />
            {t('issueDrawer.assignees')}
          </span>
          <button
            onClick={() => setShowAssigneePicker(!showAssigneePicker)}
            className="text-accent hover:text-accent-hover transition-colors"
          >
            <Plus size={12} />
          </button>
        </div>
        {issue.assignee_ids.length > 0 ? (
          <div className="flex flex-wrap gap-1">
            {issue.assignee_ids.map((id) => {
              const name = resolveUserName(id);
              return (
                <span
                  key={id}
                  className="inline-flex items-center gap-1 rounded-full bg-surface-hover border border-border px-2 py-0.5 text-[11px] text-secondary group/assignee"
                >
                  <div className="h-4 w-4 rounded-full bg-accent/20 flex items-center justify-center text-[7px] font-mono font-bold text-accent">
                    {name.slice(0, 2).toUpperCase()}
                  </div>
                  <span className="truncate max-w-[80px]">{name}</span>
                  <button
                    onClick={() => {
                      const next = issue.assignee_ids.filter((a) => a !== id);
                      onFieldUpdate('assignee_ids', next);
                    }}
                    className="text-muted hover:text-red-400 opacity-0 group-hover/assignee:opacity-100 transition-opacity"
                  >
                    <X size={10} />
                  </button>
                </span>
              );
            })}
          </div>
        ) : (
          <button
            onClick={() => setShowAssigneePicker(!showAssigneePicker)}
            className="text-[11px] text-muted hover:text-secondary transition-colors"
          >
            {t('issueDrawer.assigneeNone')}
          </button>
        )}
        {showAssigneePicker && (
          <div className="mt-1.5 rounded-lg border border-border bg-surface p-1.5 max-h-40 overflow-y-auto">
            {orgMembers.length > 0 ? orgMembers.map((m: any) => {
              const userId = m.user_id || m.publicUserData?.userId;
              if (!userId) return null;
              const isAssigned = issue.assignee_ids.includes(userId);
              const name = m.first_name
                ? `${m.first_name} ${m.last_name || ''}`.trim()
                : resolveUserName(userId);
              return (
                <button
                  key={userId}
                  onClick={() => {
                    const next = isAssigned
                      ? issue.assignee_ids.filter((a) => a !== userId)
                      : [...issue.assignee_ids, userId];
                    onFieldUpdate('assignee_ids', next);
                  }}
                  className={cn(
                    'flex items-center gap-1.5 w-full rounded-md px-2 py-1 text-[11px] transition-colors',
                    isAssigned
                      ? 'bg-accent/10 text-accent'
                      : 'text-secondary hover:bg-surface-hover',
                  )}
                >
                  <div className="h-4 w-4 rounded-full bg-surface-hover flex items-center justify-center text-[7px] font-mono font-bold">
                    {name.slice(0, 2).toUpperCase()}
                  </div>
                  <span className="flex-1 text-left truncate">{name}</span>
                  {isAssigned && <CheckCircle2 size={12} className="text-accent" />}
                </button>
              );
            }) : (
              <p className="text-[11px] text-muted px-2 py-1.5">{t('issueDrawer.noMembers')}</p>
            )}
          </div>
        )}
      </div>

      {/* Due Date */}
      <div>
        <span className="text-[10px] text-muted uppercase tracking-wider font-medium flex items-center gap-1 mb-1.5">
          <Calendar size={10} />
          {t('issueDrawer.dueDate')}
        </span>
        {editingDueDate || issue.due_date ? (
          <div className="flex items-center gap-1.5">
            <input
              type="date"
              value={issue.due_date ? issue.due_date.slice(0, 10) : ''}
              onChange={(e) => {
                const val = e.target.value;
                onFieldUpdate('due_date', val || null);
                if (!val) setEditingDueDate(false);
              }}
              aria-label={t('issueDrawer.dueDate') || 'Due date'}
              className="rounded-md border border-border bg-surface px-2 py-1 text-[11px] text-primary outline-none focus:border-accent transition-colors w-full"
            />
            {issue.due_date && (
              <button
                onClick={() => {
                  onFieldUpdate('due_date', null);
                  setEditingDueDate(false);
                }}
                className="text-muted hover:text-red-400 transition-colors shrink-0"
              >
                <X size={12} />
              </button>
            )}
          </div>
        ) : (
          <button
            onClick={() => setEditingDueDate(true)}
            className="text-[11px] text-muted hover:text-secondary transition-colors"
          >
            {t('issueDrawer.dueDateNone')}
          </button>
        )}
        {issue.due_date && (() => {
          const due = new Date(issue.due_date);
          const now = new Date();
          const diffDays = Math.ceil((due.getTime() - now.getTime()) / (1000 * 60 * 60 * 24));
          if (diffDays < 0) return <span className="text-[10px] text-red-400 mt-0.5 block">{t('issueDrawer.dueDateOverdue')}</span>;
          if (diffDays <= 3) return <span className="text-[10px] text-amber-400 mt-0.5 block">{t('issueDrawer.dueDateSoon', { days: diffDays })}</span>;
          return null;
        })()}
      </div>

      {/* Divider */}
      <div className="border-t border-border" />

      {/* Tags */}
      <div>
        <div className="flex items-center justify-between mb-1.5">
          <span className="text-[10px] text-muted uppercase tracking-wider font-medium flex items-center gap-1">
            <Tag size={10} />
            {t('issueDrawer.tags')}
          </span>
        </div>
        <div className="flex flex-wrap gap-1">
          {issue.tags.map((tag) => {
            const tagObj = projectTags.find((pt) => pt.name === tag);
            const color = tagObj?.color || '#6b7280';
            return (
              <span
                key={tag}
                className="rounded-full px-2 py-0.5 text-[10px] font-medium border cursor-pointer hover:opacity-80 transition-opacity"
                style={{
                  backgroundColor: `${color}20`,
                  borderColor: `${color}40`,
                  color: color,
                }}
                onClick={() => onToggleTag(tag)}
                title={t('issueDrawer.removeTag')}
              >
                <span className="inline-block h-1.5 w-1.5 rounded-full mr-1" style={{ backgroundColor: color }} />
                {tag} ×
              </span>
            );
          })}
          <button
            onClick={() => setShowTagPicker(!showTagPicker)}
            className="rounded-full border border-dashed border-border px-2 py-0.5 text-[10px] text-muted hover:border-accent hover:text-accent transition-colors"
          >
            <Plus size={8} className="inline mr-0.5" />
            {t('issueDrawer.addTag')}
          </button>
        </div>

        {showTagPicker && (
          <div className="mt-1.5 rounded-lg border border-border bg-surface p-1.5 max-h-40 overflow-y-auto">
            {projectTags
              .filter((pt) => !issue.tags.includes(pt.name))
              .map((tag) => (
                <button
                  key={tag.id}
                  onClick={() => {
                    onToggleTag(tag.name);
                    setShowTagPicker(false);
                  }}
                  className="flex w-full items-center gap-1.5 rounded-md px-2 py-1 text-[11px] text-secondary hover:bg-surface-hover transition-colors"
                >
                  <span
                    className="h-2.5 w-2.5 rounded-full shrink-0"
                    style={{ backgroundColor: tag.color }}
                  />
                  {tag.name}
                </button>
              ))}
            <div className="flex items-center gap-1.5 mt-1 pt-1 border-t border-border">
              <input
                type="text"
                value={newTagName}
                onChange={(e) => setNewTagName(e.target.value)}
                onKeyDown={(e) => {
                  if (e.key === 'Enter') onCreateAndAddTag();
                }}
                placeholder={t('issueDrawer.newTagPlaceholder')}
                aria-label={t('issueDrawer.newTagPlaceholder') || 'New tag name'}
                className="flex-1 bg-transparent text-[11px] text-primary outline-none placeholder-muted px-1.5 py-0.5"
              />
              <button
                onClick={onCreateAndAddTag}
                disabled={!newTagName.trim()}
                className="rounded-md px-2 py-0.5 text-[10px] bg-accent text-black font-medium disabled:opacity-40 hover:bg-accent-hover transition-colors"
              >
                {t('issueDrawer.createTag')}
              </button>
            </div>
          </div>
        )}
      </div>

      {/* Category */}
      {issue.category && issue.category.length > 0 && (
        <div>
          <span className="text-[10px] text-muted uppercase tracking-wider font-medium mb-1.5 block">
            {t('issueDrawer.category')}
          </span>
          <div className="flex flex-wrap gap-1">
            {issue.category.map((cat) => (
              <span
                key={cat}
                className="rounded-md bg-surface-hover border border-border px-2 py-0.5 text-[10px] text-secondary font-medium"
              >
                {cat}
              </span>
            ))}
          </div>
        </div>
      )}

      {/* Relations */}
      <div className="border-t border-border pt-3">
        <IssueRelations issueId={issue.id} />
      </div>
    </>
  );
}

/* ── Sidebar Field ────────────────────────────── */

function SidebarField({ label, children }: { label: string; children: React.ReactNode }) {
  return (
    <div>
      <span className="text-[10px] text-muted uppercase tracking-wider font-medium block mb-1">
        {label}
      </span>
      <div className="min-h-[24px] flex items-center">{children}</div>
    </div>
  );
}

/* ── Attachment Section ───────────────────────── */

interface AttachmentSectionProps {
  imageAttachments: Attachment[];
  nonImageAttachments: Attachment[];
  tableAttachments: Attachment[];
  pendingFiles: PendingFile[];
  isUploading: boolean;
  isDragging: boolean;
  onDragEnter: (e: React.DragEvent) => void;
  onDragOver: (e: React.DragEvent) => void;
  onDragLeave: (e: React.DragEvent) => void;
  onDrop: (e: React.DragEvent) => void;
  onFileUpload: (files: FileList | File[] | null) => void;
  onDeleteImage: (url: string) => void;
  onDeleteNonImage: (idx: number) => void;
  onRetryFile: (fileId: string) => void;
  onRemovePending: (fileId: string) => void;
  onLightbox: (idx: number) => void;
  onPreview: (att: Attachment) => void;
  t: (key: string, vars?: Record<string, string | number>) => string;
}

function AttachmentSection({
  imageAttachments,
  nonImageAttachments,
  tableAttachments,
  pendingFiles,
  isUploading: _isUploading,
  isDragging,
  onDragEnter,
  onDragOver,
  onDragLeave,
  onDrop,
  onFileUpload,
  onDeleteImage,
  onDeleteNonImage,
  onRetryFile,
  onRemovePending,
  onLightbox,
  onPreview,
  t,
}: AttachmentSectionProps) {
  const pendingImageFiles = pendingFiles.filter(
    (f) => f.mime.startsWith('image/') || f.previewUrl !== null,
  );
  const pendingNonImageFiles = pendingFiles.filter(
    (f) => !f.mime.startsWith('image/') && f.previewUrl === null,
  );

  return (
    <div
      onDragEnter={onDragEnter}
      onDragOver={onDragOver}
      onDragLeave={onDragLeave}
      onDrop={onDrop}
      className="relative"
    >
      <label className="flex items-center gap-1.5 text-[10px] text-muted mb-1.5 uppercase tracking-wider font-medium">
        <Paperclip size={10} />
        {t('issueDrawer.attachments')}
        {imageAttachments.length + nonImageAttachments.length > 0 && (
          <span className="text-[9px] text-muted/70 ml-0.5">
            ({imageAttachments.length + nonImageAttachments.length}/10)
          </span>
        )}
        <span className="text-[9px] text-muted/50 ml-1 normal-case tracking-normal">⌘V {t('issueDrawer.pasteHint')}</span>
      </label>

      {/* Drag overlay */}
      {isDragging && (
        <div className="absolute inset-0 z-20 rounded-lg border-2 border-dashed border-accent bg-accent/10 backdrop-blur-[2px] flex flex-col items-center justify-center gap-1.5 pointer-events-none"
          style={{ animation: 'pulse 1.5s ease-in-out infinite' }}
        >
          <Upload size={20} className="text-accent" />
          <span className="text-xs font-medium text-accent">{t('upload.dropZone')}</span>
        </div>
      )}

      {/* Image thumbnails grid (existing + pending) */}
      {(imageAttachments.length > 0 || pendingImageFiles.length > 0) && (
        <div className="grid grid-cols-3 gap-1.5 mb-1.5">
          {/* Existing saved images */}
          {imageAttachments.map((att, idx) => (
            <div key={`saved-${idx}`} className="group relative aspect-square rounded-md border border-border overflow-hidden hover:border-accent transition-colors">
              <button
                onClick={() => onLightbox(idx)}
                className="h-full w-full"
              >
                <img
                  src={att.url}
                  alt={att.name}
                  className="h-full w-full object-cover"
                  loading="lazy"
                  onError={(e) => {
                    const target = e.currentTarget;
                    target.style.display = 'none';
                    const placeholder = target.parentElement?.querySelector('.img-placeholder');
                    if (placeholder) (placeholder as HTMLElement).style.display = 'flex';
                  }}
                />
                <div className="img-placeholder hidden h-full w-full items-center justify-center bg-surface flex-col gap-1">
                  <Image size={16} className="text-muted" />
                  <span className="text-[9px] text-muted text-center px-1 truncate max-w-full">{att.name || 'Image'}</span>
                </div>
                <div className="absolute inset-0 bg-black/30 dark:bg-black/40 opacity-0 group-hover:opacity-100 transition-opacity flex items-center justify-center">
                  <Image size={14} className="text-white" />
                </div>
              </button>
              <button
                onClick={(e) => {
                  e.stopPropagation();
                  onDeleteImage(att.url);
                }}
                className="absolute top-0.5 right-0.5 rounded-full bg-black/60 p-0.5 text-white opacity-0 group-hover:opacity-100 transition-opacity hover:bg-red-500/80"
              >
                <X size={10} />
              </button>
              <span className="absolute bottom-0.5 left-0.5 rounded bg-black/60 px-1 py-0.5 text-[8px] text-white font-mono opacity-0 group-hover:opacity-100 transition-opacity">
                {att.size > 1024 * 1024 ? `${(att.size / (1024 * 1024)).toFixed(1)}MB` : `${Math.round(att.size / 1024)}KB`}
              </span>
            </div>
          ))}

          {/* Pending image uploads (optimistic preview) */}
          {pendingImageFiles.map((pf) => (
            <div key={pf.id} className="relative aspect-square rounded-md border border-border overflow-hidden">
              {/* Preview image */}
              {(pf.previewUrl || pf.dataUrl) && (
                <img
                  src={pf.dataUrl || pf.previewUrl || ''}
                  alt={pf.name}
                  className="h-full w-full object-cover"
                />
              )}
              {!pf.previewUrl && !pf.dataUrl && (
                <div className="h-full w-full flex items-center justify-center bg-surface">
                  <Image size={16} className="text-muted" />
                </div>
              )}

              {/* Status overlay */}
              {pf.status !== 'done' && (
                <div className="absolute inset-0 bg-black/40 flex flex-col items-center justify-center gap-1">
                  {pf.status === 'error' ? (
                    <>
                      <AlertCircle size={14} className="text-red-400" />
                      <button
                        onClick={() => onRetryFile(pf.id)}
                        className="flex items-center gap-0.5 rounded bg-white/20 px-1.5 py-0.5 text-[9px] text-white hover:bg-white/30 transition-colors"
                      >
                        <RotateCw size={8} />
                        {t('upload.retry')}
                      </button>
                      <button
                        onClick={() => onRemovePending(pf.id)}
                        className="rounded bg-red-500/60 px-1.5 py-0.5 text-[9px] text-white hover:bg-red-500/80 transition-colors"
                      >
                        <X size={8} />
                      </button>
                    </>
                  ) : (
                    <>
                      {/* Spinner */}
                      <div className="h-5 w-5 rounded-full border-2 border-white/30 border-t-white animate-spin" />
                      <span className="text-[9px] text-white/80 font-medium">
                        {pf.status === 'compressing' ? t('upload.compressing') : t('upload.saving')}
                      </span>
                    </>
                  )}
                </div>
              )}

              {/* Progress bar */}
              {pf.status !== 'done' && pf.status !== 'error' && (
                <div className="absolute bottom-0 left-0 right-0 h-0.5 bg-black/20">
                  <div
                    className="h-full bg-accent transition-all duration-300"
                    style={{ width: `${Math.round(pf.progress * 100)}%` }}
                  />
                </div>
              )}
            </div>
          ))}
        </div>
      )}

      {/* Non-image attachments (inline) — click to preview */}
      {nonImageAttachments.map((att, idx) => (
        <AttachmentRow
          key={`inline-${idx}`}
          att={att}
          onPreview={onPreview}
          onDelete={() => onDeleteNonImage(idx)}
        />
      ))}

      {/* S3-backed file attachments (read-only: preview + download) */}
      {tableAttachments.map((att, idx) => (
        <AttachmentRow
          key={`table-${idx}`}
          att={att}
          onPreview={onPreview}
        />
      ))}

      {/* Pending non-image files */}
      {pendingNonImageFiles.map((pf) => (
        <div key={pf.id} className="flex items-center gap-1.5 rounded-md bg-surface border border-border px-2 py-1.5 mb-1">
          <FileText size={10} className="text-secondary shrink-0" />
          <span className="text-[11px] text-secondary truncate flex-1">{pf.name}</span>
          {pf.status === 'error' ? (
            <button onClick={() => onRetryFile(pf.id)} className="text-[9px] text-accent hover:underline">
              {t('upload.retry')}
            </button>
          ) : pf.status !== 'done' ? (
            <div className="h-2.5 w-2.5 rounded-full border-2 border-accent border-t-transparent animate-spin shrink-0" />
          ) : null}
        </div>
      ))}

      {/* Upload area */}
      <label className={cn(
        'flex flex-col items-center justify-center gap-0.5 rounded-md border border-dashed p-2.5 text-[11px] cursor-pointer transition-all mt-1',
        'border-border text-muted hover:border-accent hover:text-accent',
      )}>
        <Upload size={14} />
        <span className="text-center">{t('issueDrawer.dropFiles')}</span>
        <span className="text-[9px] text-muted/50">{t('issueDrawer.uploadHint')}</span>
        <input
          type="file"
          multiple
          accept="*"
          className="hidden"
          aria-label={t('issueDrawer.dropFiles') || 'Upload files'}
          onChange={(e) => onFileUpload(e.target.files)}
        />
      </label>
    </div>
  );
}

/* ── Comment Section ──────────────────────────── */

interface CommentSectionProps {
  comments: Comment[];
  commentText: string;
  onCommentTextChange: (v: string) => void;
  onSubmit: () => void;
  isPending: boolean;
  /** Why the last send failed; the draft is kept so it can be retried. */
  error: string | null;
  members: OrgMember[];
  t: (key: string, vars?: Record<string, string | number>) => string;
  issueId: string;
  currentUserId?: string;
  isAdmin?: boolean;
  onEditComment: (commentId: string, body: string) => void;
  onDeleteComment: (commentId: string) => void;
}

function CommentSection({ comments, commentText, onCommentTextChange, onSubmit, isPending, error, members, t, issueId, currentUserId, isAdmin, onEditComment, onDeleteComment }: CommentSectionProps) {
  return (
    <div>
      <label className="flex items-center gap-1.5 text-[10px] text-muted mb-2 uppercase tracking-wider font-medium">
        <MessageSquare size={10} />
        {t('issueDrawer.commentCount', { count: comments.length })}
      </label>
      <div className="space-y-2">
        {comments.map((comment: Comment) => (
          comment.comment_type === 'approval_request' ? (
            <ApprovalCard key={comment.id} comment={comment} issueId={issueId} />
          ) : (
            <CommentCard
              key={comment.id}
              comment={comment}
              canEdit={!!currentUserId && comment.author_id === currentUserId}
              canDelete={(!!currentUserId && comment.author_id === currentUserId) || !!isAdmin}
              onEdit={(body) => onEditComment(comment.id, body)}
              onDelete={() => onDeleteComment(comment.id)}
              members={members}
              t={t}
            />
          )
        ))}
      </div>

      {/* Comment input */}
      <div className="mt-2 rounded-lg border border-border bg-surface p-2.5">
        <MentionTextarea
          value={commentText}
          onChange={onCommentTextChange}
          members={members}
          placeholder={t('issueDrawer.addCommentMention', { defaultValue: 'Add a comment… type @ to mention someone' })}
          ariaLabel={t('issueDrawer.addComment', { defaultValue: 'Write a comment' })}
          rows={2}
          className="w-full bg-transparent text-xs text-primary placeholder-muted outline-none resize-none"
          onSubmit={onSubmit}
        />
        {error && (
          <p role="alert" className="mt-1 flex items-start gap-1 text-[11px] text-red-400">
            <AlertCircle size={11} className="mt-px shrink-0" aria-hidden="true" />
            <span>{t('issueDrawer.commentError', { defaultValue: 'Comment not saved' })} — {error}</span>
          </p>
        )}
        <div className="flex items-center justify-between mt-1.5 pt-1.5 border-t border-border">
          <span className="text-[9px] text-muted">{t('issueDrawer.submitHint')}</span>
          <button
            onClick={onSubmit}
            disabled={!commentText.trim() || isPending}
            className="flex items-center gap-1 rounded-md bg-accent px-2.5 py-1 text-[11px] font-medium text-black hover:bg-accent-hover disabled:opacity-40 disabled:cursor-not-allowed transition-colors"
          >
            <Send size={10} />
            {isPending ? t('issueDrawer.sending') : t('issueDrawer.comment')}
          </button>
        </div>
      </div>
    </div>
  );
}

/* ── Dropdown Select ──────────────────────────── */

function DropdownSelect({
  value,
  options,
  onChange,
  renderSelected,
}: {
  value: string;
  options: { key: string; label: string; color: string }[];
  onChange: (key: string) => void;
  renderSelected: () => React.ReactNode;
}) {
  const [open, setOpen] = useState(false);
  const ref = useRef<HTMLDivElement>(null);

  useEffect(() => {
    if (!open) return;
    const handler = (e: MouseEvent) => {
      if (ref.current && isOutside(e, ref.current)) {
        setOpen(false);
      }
    };
    document.addEventListener('mousedown', handler);
    return () => document.removeEventListener('mousedown', handler);
  }, [open]);

  return (
    <div ref={ref} className="relative w-full">
      <button
        onClick={() => setOpen(!open)}
        aria-expanded={open}
        aria-haspopup="listbox"
        className="flex items-center gap-1 rounded-md px-1.5 py-0.5 hover:bg-surface-hover transition-colors w-full"
      >
        {renderSelected()}
        <ChevronDown size={10} className="text-muted ml-auto shrink-0" aria-hidden="true" />
      </button>
      {open && (
        <div role="listbox" className="absolute top-full left-0 z-10 mt-1 w-40 rounded-lg border border-border bg-surface py-0.5 shadow-xl">
          {options.map((opt) => (
            <button
              key={opt.key}
              role="option"
              aria-selected={value === opt.key}
              onClick={() => {
                onChange(opt.key);
                setOpen(false);
              }}
              className={cn(
                'flex w-full items-center gap-1.5 px-2.5 py-1.5 text-xs hover:bg-surface-hover transition-colors',
                value === opt.key ? 'text-primary' : 'text-secondary',
              )}
            >
              <span
                className="h-2 w-2 rounded-full shrink-0"
                style={{ backgroundColor: opt.color }}
                aria-hidden="true"
              />
              {opt.label}
            </button>
          ))}
        </div>
      )}
    </div>
  );
}

/* ── TLDR Card ────────────────────────────────── */

function TldrCard({ tldr }: { tldr: TLDR }) {
  const testColors: Record<string, string> = {
    passed: 'text-green-400',
    failed: 'text-red-400',
    skipped: 'text-yellow-400',
    none: 'text-muted',
  };

  return (
    <div className="rounded-md border border-border bg-surface p-2.5">
      <div className="flex items-center justify-between mb-1.5">
        <div className="flex items-center gap-1.5">
          <Bot size={12} className="text-accent" />
          <span className="text-[11px] font-medium text-primary">{tldr.agent_name}</span>
        </div>
        <span className="text-[9px] text-muted">{timeAgo(tldr.created_at)}</span>
      </div>
      <p className="text-xs text-primary/90 leading-relaxed mb-2">{tldr.summary}</p>
      <div className="flex items-center gap-2.5 text-[9px]">
        {tldr.files_changed.length > 0 && (
          <span className="flex items-center gap-0.5 text-secondary">
            <FileText size={9} />
            {tldr.files_changed.length} files
          </span>
        )}
        <span className={cn('flex items-center gap-0.5', testColors[tldr.tests_status])}>
          <TestTube2 size={9} />
          {tldr.tests_status}
        </span>
        {tldr.pr_url && (
          <a
            href={tldr.pr_url}
            target="_blank"
            rel="noopener noreferrer"
            className="flex items-center gap-0.5 text-accent hover:underline"
          >
            <GitPullRequest size={9} />
            PR
          </a>
        )}
      </div>
      {/* Handoff fields */}
      {tldr.decisions_made && tldr.decisions_made.length > 0 && (
        <div className="mt-2 pt-1.5 border-t border-border/50">
          <span className="text-[9px] font-semibold uppercase tracking-wider text-accent/70">Decisions</span>
          <ul className="mt-0.5 space-y-0.5">
            {tldr.decisions_made.map((d: string, i: number) => (
              <li key={i} className="text-[10px] text-secondary flex gap-1"><span className="text-accent/50">•</span>{d}</li>
            ))}
          </ul>
        </div>
      )}
      {tldr.edge_cases && tldr.edge_cases.length > 0 && (
        <div className="mt-1.5 pt-1.5 border-t border-border/50">
          <span className="text-[9px] font-semibold uppercase tracking-wider text-yellow-400/70">Edge Cases</span>
          <ul className="mt-0.5 space-y-0.5">
            {tldr.edge_cases.map((e: string, i: number) => (
              <li key={i} className="text-[10px] text-secondary flex gap-1"><span className="text-yellow-400/50">⚠</span>{e}</li>
            ))}
          </ul>
        </div>
      )}
      {tldr.context_updates && tldr.context_updates.length > 0 && (
        <div className="mt-1.5 pt-1.5 border-t border-border/50">
          <span className="text-[9px] font-semibold uppercase tracking-wider text-blue-400/70">Context Updates</span>
          <ul className="mt-0.5 space-y-0.5">
            {tldr.context_updates.map((c: string, i: number) => (
              <li key={i} className="text-[10px] text-secondary flex gap-1"><span className="text-blue-400/50">↑</span>{c}</li>
            ))}
          </ul>
        </div>
      )}
    </div>
  );
}

/* ── Comment Card ─────────────────────────────── */

function CommentCard({
  comment,
  canEdit = false,
  canDelete = false,
  onEdit,
  onDelete,
  members,
  t,
}: {
  comment: Comment;
  canEdit?: boolean;
  canDelete?: boolean;
  onEdit?: (body: string) => void;
  onDelete?: () => void;
  members: OrgMember[];
  t?: (key: string, vars?: Record<string, string | number>) => string;
}) {
  const [isEditing, setIsEditing] = useState(false);
  const [draft, setDraft] = useState(comment.body);

  const tr = (key: string, fallback: string) => {
    const v = t?.(key);
    return v && v !== key ? v : fallback;
  };

  const handleSave = () => {
    const next = draft.trim();
    if (!next || next === comment.body) {
      setIsEditing(false);
      setDraft(comment.body);
      return;
    }
    onEdit?.(next);
    setIsEditing(false);
  };

  const handleCancel = () => {
    setDraft(comment.body);
    setIsEditing(false);
  };

  const edited = comment.updated_at && comment.updated_at !== comment.created_at;

  return (
    <div className="group rounded-md border border-border bg-surface p-2.5">
      <div className="flex items-center justify-between mb-1.5">
        <div className="flex items-center gap-1.5">
          <div className="h-5 w-5 rounded-full bg-surface-hover flex items-center justify-center text-[8px] font-bold text-secondary">
            {comment.author_name.slice(0, 2).toUpperCase()}
          </div>
          <span className="text-[11px] font-medium text-primary">{comment.author_name}</span>
        </div>
        <div className="flex items-center gap-1.5">
          <span className="text-[9px] text-muted">
            {timeAgo(comment.created_at)}{edited ? ` · ${tr('issueDrawer.edited', 'edited')}` : ''}
          </span>
          {!isEditing && (canEdit || canDelete) && (
            <div className="flex items-center gap-1 opacity-0 group-hover:opacity-100 transition-opacity">
              {canEdit && (
                <button
                  type="button"
                  onClick={() => { setDraft(comment.body); setIsEditing(true); }}
                  className="text-muted hover:text-primary"
                  aria-label={tr('issueDrawer.editComment', 'Edit comment')}
                  title={tr('issueDrawer.editComment', 'Edit comment')}
                >
                  <Pencil size={11} />
                </button>
              )}
              {canDelete && (
                <button
                  type="button"
                  onClick={() => {
                    if (window.confirm(tr('issueDrawer.deleteCommentConfirm', 'Delete this comment?'))) onDelete?.();
                  }}
                  className="text-muted hover:text-danger"
                  aria-label={tr('issueDrawer.deleteComment', 'Delete comment')}
                  title={tr('issueDrawer.deleteComment', 'Delete comment')}
                >
                  <Trash2 size={11} />
                </button>
              )}
            </div>
          )}
        </div>
      </div>
      {isEditing ? (
        <div>
          <MentionTextarea
            value={draft}
            onChange={setDraft}
            members={members}
            onSubmit={handleSave}
            onEscape={handleCancel}
            ariaLabel={tr('issueDrawer.editComment', 'Edit comment')}
            rows={3}
            autoFocus
            className="w-full bg-transparent text-xs text-primary placeholder-muted outline-none resize-none border border-border rounded-md p-1.5"
          />
          <div className="flex items-center justify-end gap-1.5 mt-1.5">
            <button
              type="button"
              onClick={handleCancel}
              className="flex items-center gap-1 px-2 py-1 text-[10px] text-muted hover:text-primary"
            >
              <X size={11} /> {tr('issueDrawer.cancel', 'Cancel')}
            </button>
            <button
              type="button"
              onClick={handleSave}
              disabled={!draft.trim() || draft.trim() === comment.body}
              className="flex items-center gap-1 px-2 py-1 text-[10px] font-medium rounded-md bg-accent/10 text-accent hover:bg-accent/20 disabled:opacity-40 disabled:cursor-not-allowed"
            >
              <Check size={11} /> {tr('issueDrawer.save', 'Save')}
            </button>
          </div>
        </div>
      ) : (
        <p className="text-xs text-primary/90 leading-relaxed whitespace-pre-wrap">
          <CommentBody body={comment.body} members={members} />
        </p>
      )}
    </div>
  );
}

/** Comment text with `@[Name](user_xxx)` / `@user_xxx` shown as a name chip. */
function CommentBody({ body, members }: { body: string; members: OrgMember[] }) {
  return (
    <>
      {splitMentions(body).map((seg, i) => {
        if (seg.kind === 'text') return <span key={i}>{seg.text}</span>;
        const member = members.find((m) => m.user_id === seg.userId);
        const current = member ? `${member.first_name || ''} ${member.last_name || ''}`.trim() || member.email : '';
        const name = mentionChipLabel(current || seg.name || seg.userId.slice(0, 12));
        return (
          <span
            key={i}
            title={member?.email || undefined}
            className="rounded-md bg-accent/10 px-1 py-px font-medium text-accent"
          >
            @{name}
          </span>
        );
      })}
    </>
  );
}

/* ── Milestone Picker (with mini progress bars) ── */

function MilestonePicker({
  issue,
  milestones,
  showPicker,
  setShowPicker,
  onFieldUpdate,
  t,
}: {
  issue: Issue;
  milestones: Milestone[];
  showPicker: boolean;
  setShowPicker: (v: boolean) => void;
  onFieldUpdate: (field: string, value: unknown) => void;
  t: (key: string, vars?: Record<string, string | number>) => string;
}) {
  // Get all issues from the Zustand store to compute per-milestone progress
  const allIssues = useIssuesStore((s) => s.issues);
  const issuesList = useMemo(() => Object.values(allIssues), [allIssues]);

  const milestoneStats = useMemo(() => {
    const stats: Record<string, { done: number; total: number }> = {};
    for (const m of milestones) {
      const mIssues = issuesList.filter((i) => i.milestone_id === m.id);
      const done = mIssues.filter((i) => i.status === 'done').length;
      stats[m.id] = { done, total: mIssues.length };
    }
    return stats;
  }, [milestones, issuesList]);

  const currentMilestone = milestones.find((m) => m.id === issue.milestone_id);
  const currentStats = currentMilestone ? milestoneStats[currentMilestone.id] : null;

  return (
    <div>
      <span className="text-[10px] text-muted uppercase tracking-wider font-medium block mb-1">
        {t('milestones.assignMilestone')}
      </span>
      <div className="relative w-full">
        <button
          onClick={() => setShowPicker(!showPicker)}
          className="flex items-center gap-1.5 rounded-md px-1.5 py-0.5 hover:bg-surface-hover transition-colors w-full min-h-[24px]"
        >
          {currentMilestone ? (
            <div className="flex items-center gap-1.5 flex-1 min-w-0">
              <span
                className={cn(
                  'h-1.5 w-1.5 rounded-full shrink-0',
                  currentMilestone.status === 'active' ? 'bg-blue-500' : currentMilestone.status === 'completed' ? 'bg-emerald-500' : 'bg-gray-400',
                )}
              />
              <span className="text-xs text-primary truncate flex-1">{currentMilestone.name}</span>
              {currentStats && currentStats.total > 0 && (
                <span className="text-[9px] text-muted tabular-nums shrink-0">
                  {currentStats.done}/{currentStats.total}
                </span>
              )}
            </div>
          ) : (
            <span className="text-xs text-muted">{t('milestones.noneMilestone')}</span>
          )}
          <ChevronDown size={10} className="text-muted ml-auto shrink-0" />
        </button>
        {showPicker && (
          <div className="absolute top-full left-0 z-10 mt-1 w-52 rounded-lg border border-border bg-surface py-0.5 shadow-xl max-h-48 overflow-y-auto">
            {/* None option */}
            <button
              onClick={() => {
                onFieldUpdate('milestone_id', null);
                setShowPicker(false);
              }}
              className={cn(
                'flex w-full items-center gap-1.5 px-2.5 py-1.5 text-xs hover:bg-surface-hover transition-colors',
                !issue.milestone_id ? 'text-primary' : 'text-secondary',
              )}
            >
              {t('milestones.noneMilestone')}
            </button>
            {milestones.map((m) => {
              const stats = milestoneStats[m.id] || { done: 0, total: 0 };
              const pct = stats.total > 0 ? Math.round((stats.done / stats.total) * 100) : 0;
              const isSelected = issue.milestone_id === m.id;
              return (
                <button
                  key={m.id}
                  onClick={() => {
                    onFieldUpdate('milestone_id', m.id);
                    setShowPicker(false);
                  }}
                  className={cn(
                    'flex w-full items-center gap-1.5 px-2.5 py-2 text-xs hover:bg-surface-hover transition-colors',
                    isSelected ? 'text-primary bg-surface-hover/50' : 'text-secondary',
                  )}
                >
                  <span
                    className={cn(
                      'h-1.5 w-1.5 rounded-full shrink-0',
                      m.status === 'active' ? 'bg-blue-500' : m.status === 'completed' ? 'bg-emerald-500' : 'bg-gray-400',
                    )}
                  />
                  <div className="flex-1 min-w-0">
                    <div className="flex items-center justify-between">
                      <span className="truncate">{m.name}</span>
                      {isSelected && <CheckCircle2 size={11} className="text-accent shrink-0 ml-1" />}
                    </div>
                    {/* Mini progress bar */}
                    {stats.total > 0 && (
                      <div className="flex items-center gap-1.5 mt-0.5">
                        <div className="flex-1 h-1 rounded-full bg-surface-hover overflow-hidden">
                          <div
                            className={cn(
                              'h-full rounded-full transition-all',
                              pct === 100 ? 'bg-emerald-500' : 'bg-blue-500',
                            )}
                            style={{ width: `${pct}%` }}
                          />
                        </div>
                        <span className="text-[9px] text-muted tabular-nums shrink-0">
                          {stats.done}/{stats.total}
                        </span>
                      </div>
                    )}
                  </div>
                </button>
              );
            })}
          </div>
        )}
      </div>
    </div>
  );
}

/* ── Attachment helpers + universal viewer ─────── */

type AttachmentKind = 'image' | 'pdf' | 'html' | 'text' | 'other';

function attachmentKind(att: { name?: string; mime_type?: string; url?: string }): AttachmentKind {
  const mime = (att.mime_type || '').toLowerCase();
  const name = (att.name || '').toLowerCase();
  const url = (att.url || '').toLowerCase();
  const ext = name.includes('.') ? name.split('.').pop()! : '';
  if (
    mime.startsWith('image/') ||
    url.startsWith('data:image/') ||
    ['png', 'jpg', 'jpeg', 'gif', 'webp', 'svg', 'bmp', 'heic', 'heif', 'avif'].includes(ext)
  )
    return 'image';
  if (mime === 'application/pdf' || ext === 'pdf' || url.startsWith('data:application/pdf')) return 'pdf';
  if (mime === 'text/html' || ext === 'html' || ext === 'htm' || url.startsWith('data:text/html')) return 'html';
  if (mime.startsWith('text/') || ['txt', 'md', 'csv', 'json', 'log'].includes(ext)) return 'text';
  return 'other';
}

function formatAttachmentSize(bytes: number): string {
  if (!bytes) return '';
  return bytes > 1024 * 1024 ? `${(bytes / (1024 * 1024)).toFixed(1)}MB` : `${Math.round(bytes / 1024)}KB`;
}

function AttachmentRow({
  att,
  onPreview,
  onDelete,
}: {
  att: Attachment;
  onPreview: (att: Attachment) => void;
  onDelete?: () => void;
}) {
  const kind = attachmentKind(att);
  const Icon = kind === 'pdf' ? FileText : kind === 'html' ? FileCode2 : kind === 'image' ? Image : FileIcon;
  const canPreview = kind !== 'other';
  return (
    <div className="group flex items-center gap-1.5 rounded-md bg-surface border border-border px-2 py-1.5 mb-1">
      <Icon size={11} className="text-secondary shrink-0" />
      <button
        type="button"
        onClick={() =>
          canPreview ? onPreview(att) : window.open(att.url, '_blank', 'noopener,noreferrer')
        }
        className="text-[11px] text-secondary truncate flex-1 text-left hover:text-accent transition-colors"
        title={att.name}
      >
        {att.name}
      </button>
      {att.size > 0 && (
        <span className="text-[9px] text-muted shrink-0">{formatAttachmentSize(att.size)}</span>
      )}
      {canPreview && (
        <button
          type="button"
          onClick={() => onPreview(att)}
          aria-label="Preview"
          className="text-muted hover:text-accent opacity-0 group-hover:opacity-100 transition-opacity shrink-0"
        >
          <Eye size={11} />
        </button>
      )}
      <a
        href={att.url}
        download={att.name}
        target="_blank"
        rel="noopener noreferrer"
        onClick={(e) => e.stopPropagation()}
        aria-label="Download"
        className="text-muted hover:text-accent opacity-0 group-hover:opacity-100 transition-opacity shrink-0"
      >
        <Download size={11} />
      </a>
      {onDelete && (
        <button
          type="button"
          onClick={onDelete}
          aria-label="Delete"
          className="text-muted hover:text-red-400 opacity-0 group-hover:opacity-100 transition-opacity shrink-0"
        >
          <X size={11} />
        </button>
      )}
    </div>
  );
}

function AttachmentViewer({
  attachment,
  onClose,
}: {
  attachment: Attachment;
  onClose: () => void;
}) {
  const kind = attachmentKind(attachment);
  useEffect(() => {
    const handler = (e: KeyboardEvent) => {
      if (e.key === 'Escape') onClose();
    };
    document.addEventListener('keydown', handler);
    return () => document.removeEventListener('keydown', handler);
  }, [onClose]);

  return (
    <div
      className="fixed inset-0 z-[100] flex items-center justify-center bg-black/90 backdrop-blur-sm p-4 sm:p-8"
      onClick={onClose}
      role="dialog"
      aria-modal="true"
      aria-label={`Attachment viewer: ${attachment.name}`}
    >
      {/* Toolbar — pushed below the notch/Dynamic Island in standalone PWA. */}
      <div
        className="absolute top-[max(0.75rem,env(safe-area-inset-top))] left-1/2 -translate-x-1/2 z-10 flex max-w-[calc(100vw-6rem)] items-center gap-3 rounded-xl bg-black/70 backdrop-blur-sm px-4 py-2"
        onClick={(e) => e.stopPropagation()}
      >
        <span className="text-xs text-white/90 truncate max-w-[240px]">{attachment.name}</span>
        <a
          href={attachment.url}
          download={attachment.name}
          target="_blank"
          rel="noopener noreferrer"
          className="rounded-md bg-white/10 px-2 py-1 text-[10px] text-white hover:bg-white/20 transition-colors flex items-center gap-1"
        >
          <Download size={11} /> Download
        </a>
        {(kind === 'html' || kind === 'pdf') && (
          <a
            href={attachment.url}
            target="_blank"
            rel="noopener noreferrer"
            className="rounded-md bg-white/10 px-2 py-1 text-[10px] text-white hover:bg-white/20 transition-colors flex items-center gap-1"
          >
            <Eye size={11} /> Open tab
          </a>
        )}
      </div>

      {/* The close target must clear the notch and be thumb-sized (44px): at
          `top-4 right-4` it slid under the Dynamic Island in standalone PWA,
          which is why going back from a preview was hard to tap. */}
      <button
        onClick={onClose}
        aria-label="Close viewer"
        className="absolute top-[max(1rem,env(safe-area-inset-top))] right-[max(1rem,env(safe-area-inset-right))] z-20 flex min-h-[44px] min-w-[44px] items-center justify-center rounded-full bg-black/60 text-white hover:bg-black/80 transition-colors"
      >
        <X size={20} aria-hidden="true" />
      </button>

      <div
        className="w-full h-full max-w-5xl max-h-[86dvh] mt-[max(3.5rem,calc(env(safe-area-inset-top)+3.5rem))] rounded-lg overflow-hidden bg-white shadow-2xl flex items-center justify-center"
        onClick={(e) => e.stopPropagation()}
      >
        {kind === 'image' ? (
          <img
            src={attachment.url}
            alt={attachment.name}
            className="max-h-full max-w-full object-contain"
          />
        ) : kind === 'pdf' ? (
          <iframe src={attachment.url} title={attachment.name} className="w-full h-full border-0" />
        ) : kind === 'html' || kind === 'text' ? (
          // Sandboxed: external/user-supplied HTML must not run scripts or access the app origin.
          <iframe
            src={attachment.url}
            title={attachment.name}
            sandbox=""
            referrerPolicy="no-referrer"
            className="w-full h-full border-0 bg-white"
          />
        ) : (
          <div className="flex flex-col items-center gap-3 p-10 text-center">
            <FileIcon size={40} className="text-gray-400" />
            <p className="text-sm text-gray-600 break-all">{attachment.name}</p>
            <p className="text-xs text-gray-400">Aperçu indisponible pour ce type de fichier.</p>
            <a
              href={attachment.url}
              download={attachment.name}
              target="_blank"
              rel="noopener noreferrer"
              className="rounded-md bg-gray-900 px-3 py-1.5 text-xs text-white hover:bg-gray-700 transition-colors flex items-center gap-1.5"
            >
              <Download size={13} /> Télécharger
            </a>
          </div>
        )}
      </div>
    </div>
  );
}

/* ── Image Lightbox ────────────────────────────── */

function ImageLightbox({
  images,
  currentIndex,
  onClose,
  onNavigate,
  onAnnotate,
}: {
  images: { url: string; name: string }[];
  currentIndex: number;
  onClose: () => void;
  onNavigate: (index: number) => void;
  onAnnotate?: (index: number) => void;
}) {
  useEffect(() => {
    const handler = (e: KeyboardEvent) => {
      if (e.key === 'Escape') onClose();
      if (e.key === 'ArrowLeft' && currentIndex > 0) onNavigate(currentIndex - 1);
      if (e.key === 'ArrowRight' && currentIndex < images.length - 1) onNavigate(currentIndex + 1);
    };
    document.addEventListener('keydown', handler);
    return () => document.removeEventListener('keydown', handler);
  }, [currentIndex, images.length, onClose, onNavigate]);

  return (
    <div
      className="fixed inset-0 z-[100] flex items-center justify-center bg-black/90 backdrop-blur-sm"
      onClick={onClose}
      role="dialog"
      aria-modal="true"
      aria-label={`Image viewer: ${images[currentIndex]?.name || 'Image'}`}
    >
      <button
        onClick={onClose}
        aria-label="Close image viewer"
        className="absolute z-10 top-[max(1rem,env(safe-area-inset-top))] right-[max(1rem,env(safe-area-inset-right))] rounded-full bg-black/60 p-3 min-w-[44px] min-h-[44px] flex items-center justify-center text-white hover:bg-black/80 transition-colors"
      >
        <X size={20} aria-hidden="true" />
      </button>

      {currentIndex > 0 && (
        <button
          onClick={(e) => {
            e.stopPropagation();
            onNavigate(currentIndex - 1);
          }}
          aria-label="Previous image"
          className="absolute z-10 left-[max(0.5rem,env(safe-area-inset-left))] top-1/2 -translate-y-1/2 flex min-h-[44px] min-w-[44px] items-center justify-center rounded-full bg-black/60 text-white hover:bg-black/80 transition-colors"
        >
          ←
        </button>
      )}
      {currentIndex < images.length - 1 && (
        <button
          onClick={(e) => {
            e.stopPropagation();
            onNavigate(currentIndex + 1);
          }}
          aria-label="Next image"
          className="absolute z-10 right-[max(0.5rem,env(safe-area-inset-right))] top-1/2 -translate-y-1/2 flex min-h-[44px] min-w-[44px] items-center justify-center rounded-full bg-black/60 text-white hover:bg-black/80 transition-colors"
        >
          →
        </button>
      )}

      {/* dvh, not vh: on iOS the visual viewport shrinks with the browser UI,
          and vh would push the image under the toolbar / bottom action bar. */}
      <img
        src={images[currentIndex].url}
        alt={images[currentIndex].name}
        className="max-h-[80dvh] max-w-[90vw] object-contain rounded-lg shadow-2xl"
        onClick={(e) => e.stopPropagation()}
        onError={(e) => {
          e.currentTarget.src = '';
          e.currentTarget.alt = 'Image expired or unavailable';
          e.currentTarget.className = 'max-h-[40dvh] max-w-[60vw] flex items-center justify-center bg-surface rounded-lg p-8 text-muted text-sm';
        }}
      />

      {/* Bottom inset keeps the action bar above the iOS home indicator. */}
      <div
        className="absolute z-10 bottom-[max(1rem,env(safe-area-inset-bottom))] left-1/2 -translate-x-1/2 flex max-w-[calc(100vw-2rem)] items-center gap-3 rounded-xl bg-black/70 backdrop-blur-sm px-3 py-2"
        onClick={(e) => e.stopPropagation()}
      >
        <span className="text-xs text-white/80 truncate max-w-[110px] sm:max-w-[200px]">{images[currentIndex].name}</span>
        <span className="shrink-0 text-xs text-white/60">{currentIndex + 1} / {images.length}</span>
        {onAnnotate && (
          <button
            onClick={() => onAnnotate(currentIndex)}
            aria-label="Annotate image"
            className="flex min-h-[44px] shrink-0 items-center rounded-md bg-accent/90 px-3 text-[11px] font-medium text-black hover:bg-accent transition-colors"
          >
            ✏️ Annotate
          </button>
        )}
        <a
          href={images[currentIndex].url}
          download={images[currentIndex].name}
          aria-label="Download image"
          className="flex min-h-[44px] shrink-0 items-center rounded-md bg-white/10 px-3 text-[11px] text-white hover:bg-white/20 transition-colors"
        >
          ↓ Download
        </a>
      </div>
    </div>
  );
}

/* ── Sub-Issues Section ────────────────────────── */

function SubIssuesSection({
  parentIssue,
  childIssues,
  projectId,
  t,
}: {
  parentIssue: Issue;
  childIssues: Issue[];
  projectId: string;
  t: (key: string, vars?: Record<string, string | number>) => string;
}) {
  const [showAddForm, setShowAddForm] = useState(false);
  const [newTitle, setNewTitle] = useState('');
  const apiClient = useApi();
  const queryClient = useQueryClient();

  const createMutation = useMutation({
    mutationFn: () =>
      apiClient.issues.create({
        project_id: projectId,
        title: newTitle,
        parent_id: parentIssue.id,
        type: parentIssue.type,
      }),
    onSuccess: () => {
      queryClient.invalidateQueries({ queryKey: ['issues', projectId] });
      queryClient.invalidateQueries({ queryKey: ['project-board'] });
      queryClient.invalidateQueries({ queryKey: ['all-issues'] });
      setNewTitle('');
      setShowAddForm(false);
    },
  });

  const doneCount = childIssues.filter(i => i.status === 'done').length;
  const total = childIssues.length;

  return (
    <div className="mt-4">
      <div className="flex items-center justify-between mb-2">
        <h4 className="text-xs font-semibold text-secondary uppercase tracking-wider">
          {t('issueDrawer.subIssues')}
          {total > 0 && (
            <span className="ml-1.5 text-muted font-normal">
              {doneCount}/{total}
            </span>
          )}
        </h4>
        <button
          onClick={() => setShowAddForm(!showAddForm)}
          className="rounded p-1 text-secondary hover:text-primary hover:bg-surface-hover transition-colors"
        >
          <Plus size={14} />
        </button>
      </div>

      {total > 0 && (
        <div className="h-1.5 rounded-full bg-surface-hover overflow-hidden mb-2">
          <div
            className="h-full bg-emerald-500 transition-all"
            style={{ width: `${total > 0 ? (doneCount / total) * 100 : 0}%` }}
          />
        </div>
      )}

      {childIssues.length > 0 && (
        <div className="space-y-0.5 mb-2">
          {childIssues.map(child => (
            <div key={child.id} className="flex items-center gap-2 rounded-lg px-2 py-1 text-xs hover:bg-surface-hover">
              <span className={cn('h-2 w-2 rounded-full shrink-0',
                child.status === 'done' ? 'bg-emerald-500' :
                child.status === 'in_progress' ? 'bg-amber-500' :
                child.status === 'cancelled' ? 'bg-red-500' : 'bg-gray-400'
              )} />
              <span className="text-muted font-mono text-[10px]">{child.display_id}</span>
              <span className="text-primary truncate flex-1">{child.title}</span>
            </div>
          ))}
        </div>
      )}

      {showAddForm && (
        <div className="flex items-center gap-2 mt-1">
          <input
            type="text"
            value={newTitle}
            onChange={e => setNewTitle(e.target.value)}
            placeholder={t('issueDrawer.subIssuePlaceholder')}
            className="flex-1 rounded-lg border border-border bg-bg px-2 py-1.5 text-xs text-primary placeholder-secondary focus:border-accent focus:outline-none"
            autoFocus
            onKeyDown={e => {
              if (e.key === 'Enter' && newTitle.trim()) createMutation.mutate();
              if (e.key === 'Escape') setShowAddForm(false);
            }}
          />
          <button
            onClick={() => newTitle.trim() && createMutation.mutate()}
            disabled={!newTitle.trim() || createMutation.isPending}
            className="rounded-lg bg-accent px-2 py-1.5 text-xs font-medium text-black hover:bg-accent-hover disabled:opacity-40"
          >
            {t('issueDrawer.addSubIssue')}
          </button>
        </div>
      )}
    </div>
  );
}
