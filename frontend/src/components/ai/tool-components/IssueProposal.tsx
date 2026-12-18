import { useEffect, useMemo, useState } from 'react';
import { useQuery } from '@tanstack/react-query';
import { Sparkles, Check, X, Pencil, ChevronRight, AlertCircle } from 'lucide-react';
import { cn } from '@/lib/utils';
import { useApi } from '@/hooks/useApi';
import { Input } from '@/components/ui/input';
import { Textarea } from '@/components/ui/textarea';
import { Button } from '@/components/ui/button';
import { Badge } from '@/components/ui/badge';
import {
  Select,
  SelectContent,
  SelectGroup,
  SelectItem,
  SelectLabel,
  SelectTrigger,
  SelectValue,
} from '@/components/ui/select';
import { MarkdownRenderer } from '@/components/shared/MarkdownRenderer';
import { parseTicketMarkdown, splitTicketPoints } from '@/lib/ticket-markdown';
import type { DynamicToolUIPart } from 'ai';
import { IssueProposalAttachments, type ProposalAttachment } from './IssueProposalAttachments';

interface ProposalInput {
  project_id?: string;
  project_name?: string;
  project_prefix?: string;
  title?: string;
  description?: string;
  type?: 'bug' | 'feature' | 'improvement' | 'question';
  priority?: 'urgent' | 'high' | 'medium' | 'low';
  tags?: string[];
  category?: string[];
}

interface IssueProposalProps {
  part: DynamicToolUIPart;
  addToolOutput: (opts: { tool: string; toolCallId: string; output: unknown }) => void;
  inBatch?: boolean;
}

const TYPE_OPTIONS = ['bug', 'feature', 'improvement', 'question'] as const;
const PRIORITY_OPTIONS = ['urgent', 'high', 'medium', 'low'] as const;

const TYPE_LABELS: Record<(typeof TYPE_OPTIONS)[number], string> = {
  bug: 'Bug',
  feature: 'Évolution',
  improvement: 'Amélioration',
  question: 'Question',
};

const PRIORITY_LABELS: Record<(typeof PRIORITY_OPTIONS)[number], string> = {
  urgent: 'Urgent',
  high: 'Haute',
  medium: 'Moyenne',
  low: 'Basse',
};

const PRIORITY_STYLE: Record<string, string> = {
  urgent: 'bg-red-500/15 text-red-500 border-red-500/30',
  high: 'bg-orange-500/15 text-orange-500 border-orange-500/30',
  medium: 'bg-amber-500/15 text-amber-500 border-amber-500/30',
  low: 'bg-emerald-500/15 text-emerald-500 border-emerald-500/30',
};

const TYPE_STYLE: Record<string, string> = {
  bug: 'bg-red-500/15 text-red-500 border-red-500/30',
  feature: 'bg-violet-500/15 text-violet-500 border-violet-500/30',
  improvement: 'bg-blue-500/15 text-blue-500 border-blue-500/30',
  question: 'bg-surface-hover text-secondary border-border',
};

function shortOrg(orgId: string): string {
  if (orgId.startsWith('org_')) return orgId.slice(4, 10);
  return orgId.slice(0, 8);
}

function ProposalPoints({ text, muted = false }: { text: string; muted?: boolean }) {
  const { items, ordered } = splitTicketPoints(text);
  const cls = muted ? 'text-secondary' : 'text-primary';
  if (items.length <= 1) {
    return (
      <p className={cn('text-[12px] font-normal leading-[1.45] whitespace-pre-line', cls)}>
        {items[0] ?? text}
      </p>
    );
  }
  return (
    <ul className="space-y-0.5">
      {items.map((item, idx) => (
        <li
          key={idx}
          className={cn(
            'grid grid-cols-[15px_1fr] gap-1 items-baseline text-[12px] font-normal leading-[1.45]',
            cls,
          )}
        >
          <span
            className={
              ordered
                ? 'font-mono text-[10.5px] text-muted tabular-nums'
                : 'text-muted/70 text-center text-[11px]'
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

export default function IssueProposal({ part, addToolOutput, inBatch }: IssueProposalProps) {
  const input = (part.input ?? {}) as ProposalInput;
  const apiClient = useApi();

  const { data: projects = [] } = useQuery({
    queryKey: ['projects-all-orgs'],
    queryFn: () => apiClient.projects.list({ all: true }),
    staleTime: 60_000,
  });

  const [projectId, setProjectId] = useState<string>(input.project_id || '');
  useEffect(() => {
    if (!projectId || projects.length === 0) return;
    const UUID_RE = /^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/i;
    if (UUID_RE.test(projectId)) return;
    const raw = projectId.trim();
    const rawUpper = raw.toUpperCase();
    const byPrefix = projects.find(p => (p.prefix || '').toUpperCase() === rawUpper);
    if (byPrefix) { setProjectId(byPrefix.id); return; }
    const byName = projects.find(p => (p.name || '').toLowerCase() === raw.toLowerCase());
    if (byName) { setProjectId(byName.id); return; }
    const byNameHint = projects.find(p => (p.name || '').toLowerCase().includes(raw.toLowerCase()));
    if (byNameHint) setProjectId(byNameHint.id);
  }, [projects, projectId]);

  const [title, setTitle] = useState(input.title || '');
  const [description, setDescription] = useState(input.description || '');
  const [type, setType] = useState<(typeof TYPE_OPTIONS)[number]>(
    (input.type as (typeof TYPE_OPTIONS)[number]) || 'improvement',
  );
  const [priority, setPriority] = useState<(typeof PRIORITY_OPTIONS)[number]>(
    (input.priority as (typeof PRIORITY_OPTIONS)[number]) || 'medium',
  );
  const [attachments, setAttachments] = useState<ProposalAttachment[]>([]);
  const [editing, setEditing] = useState(false);

  const parsed = useMemo(() => parseTicketMarkdown(description), [description]);

  if (part.state === 'output-available') {
    const output = part.output as { approved: boolean; finalValues?: { title?: string } } | undefined;
    if (output?.approved) {
      return (
        <div className="flex items-center gap-2 rounded-xl border border-emerald-500/20 bg-emerald-500/5 px-3 py-2">
          <Check size={14} className="text-emerald-500 shrink-0" />
          <span className="text-[12px] font-medium text-emerald-500">Approuvé</span>
          <span className="text-[12px] text-muted truncate">{output.finalValues?.title ?? title}</span>
        </div>
      );
    }
    return (
      <div className="flex items-center gap-2 rounded-xl border border-border bg-surface px-3 py-2">
        <X size={14} className="text-muted shrink-0" />
        <span className="text-[12px] text-muted">Proposition annulée</span>
      </div>
    );
  }

  if (part.state !== 'input-available') return null;

  const selectedProject = projects.find(p => p.id === projectId);
  const currentPrefix = selectedProject?.prefix ?? input.project_prefix ?? '?';

  const projectsByOrg = (() => {
    const groups = new Map<string, typeof projects>();
    for (const p of projects) {
      const list = groups.get(p.org_id) ?? [];
      list.push(p);
      groups.set(p.org_id, list);
    }
    return Array.from(groups.entries());
  })();

  const handleApprove = () => {
    addToolOutput({
      tool: 'propose_issue',
      toolCallId: part.toolCallId,
      output: {
        approved: true,
        finalValues: {
          project_id: projectId,
          title: title.trim(),
          description,
          type,
          priority,
          tags: input.tags ?? [],
          category: input.category ?? [],
          status: 'backlog',
          attachments: attachments.map(a => ({
            url: a.url,
            name: a.name,
            size: a.size,
            mime_type: a.mime_type,
          })),
        },
      },
    });
  };

  const handleCancel = () => {
    addToolOutput({
      tool: 'propose_issue',
      toolCallId: part.toolCallId,
      output: { approved: false },
    });
  };

  const cyclePriority = () => {
    const idx = PRIORITY_OPTIONS.indexOf(priority);
    setPriority(PRIORITY_OPTIONS[(idx + 1) % PRIORITY_OPTIONS.length]);
  };

  const isMultiOrg = projectsByOrg.length > 1;
  const titleMissing = !title.trim();
  const projectMissing = !projectId || !projects.find(p => p.id === projectId);
  const canApprove = !titleMissing && !projectMissing;
  const showForm = editing || titleMissing || projectMissing;

  return (
    <div className="rounded-xl border border-border bg-surface overflow-hidden relative">
      <div className="absolute left-0 top-0 bottom-0 w-[3px] bg-amber-500" />

      {/* Header */}
      <div className="px-3.5 py-2.5 flex items-center gap-2 border-b border-border/60">
        <Sparkles size={13} className="text-amber-500 shrink-0" />
        <span className="text-[10px] font-semibold text-muted uppercase tracking-wider">
          Nouvelle issue
        </span>
        <Badge variant="secondary" className="h-5 font-mono text-[10px] tabular-nums">
          {currentPrefix}
        </Badge>
        <button
          type="button"
          onClick={() => setEditing(v => !v)}
          className={cn(
            'ml-auto inline-flex items-center gap-1 rounded-md border px-2 py-1 text-[11px] font-medium transition-colors active:scale-[0.98] focus:outline-none focus-visible:ring-2 focus-visible:ring-amber-500/30',
            showForm
              ? 'border-amber-500/40 bg-amber-500/10 text-amber-500'
              : 'border-border bg-surface-hover/50 text-secondary hover:text-primary',
          )}
        >
          {showForm ? <Check size={11} /> : <Pencil size={11} />}
          <span>{showForm ? 'Aperçu' : 'Modifier'}</span>
        </button>
      </div>

      {/* Body */}
      <div className="px-3.5 py-3 space-y-2.5">
        {!showForm ? (
          <>
            {/* Interactive Type + Priority pills */}
            <div className="flex flex-wrap items-center gap-1.5">
              <div className="flex flex-wrap items-center gap-1" role="radiogroup" aria-label="Type">
                {TYPE_OPTIONS.map(t => (
                  <button
                    key={t}
                    type="button"
                    role="radio"
                    aria-checked={type === t}
                    onClick={() => setType(t)}
                    className={cn(
                      'rounded-full px-2.5 py-0.5 text-[11px] font-medium border transition-colors active:scale-[0.98] focus:outline-none focus-visible:ring-2 focus-visible:ring-amber-500/30',
                      type === t ? TYPE_STYLE[t] : 'border-border text-muted hover:text-primary',
                    )}
                  >
                    {TYPE_LABELS[t]}
                  </button>
                ))}
              </div>
              <button
                type="button"
                onClick={cyclePriority}
                title="Cliquer pour changer la priorité"
                className={cn(
                  'ml-auto rounded-full px-2.5 py-0.5 text-[11px] font-medium border transition-colors active:scale-[0.98] focus:outline-none focus-visible:ring-2 focus-visible:ring-amber-500/30',
                  PRIORITY_STYLE[priority],
                )}
              >
                {PRIORITY_LABELS[priority]}
              </button>
            </div>

            {/* Title */}
            <button
              type="button"
              onClick={() => setEditing(true)}
              className="block w-full text-left text-[13.5px] font-semibold text-primary leading-snug hover:text-amber-500 transition-colors"
            >
              {title}
            </button>

            {/* Layer 0: Direction A (Editorial Linear, compact left rail) */}
            {parsed.isStructured && (parsed.currentText || parsed.expectedText) ? (
              <div className="space-y-2">
                {parsed.currentText && (
                  <div className="border-l-2 border-border pl-2.5">
                    <div className="text-[10px] font-medium uppercase tracking-wider text-muted mb-0.5">
                      {parsed.currentLabel}
                    </div>
                    <ProposalPoints text={parsed.currentText} muted />
                  </div>
                )}
                {parsed.expectedText && (
                  <div className="border-l-2 border-accent pl-2.5">
                    <div className="text-[10px] font-medium uppercase tracking-wider text-accent mb-0.5">
                      {parsed.expectedLabel}
                    </div>
                    <ProposalPoints text={parsed.expectedText} />
                  </div>
                )}
              </div>
            ) : description.trim() ? (
              <div className="text-[12px] font-normal text-primary">
                <MarkdownRenderer content={description} />
              </div>
            ) : null}

            {/* Blocking open questions (only when present) */}
            {parsed.openQuestions.length > 0 && (
              <div className="rounded-md border border-amber-500/25 bg-amber-500/5 px-2.5 py-1.5 text-[11.5px]">
                <div className="flex items-center gap-1.5 text-[10px] font-medium uppercase tracking-wider text-amber-600 dark:text-amber-400 mb-0.5">
                  <AlertCircle size={11} />
                  <span>À arbitrer ({parsed.openQuestions.length})</span>
                </div>
                <ul className="list-disc pl-4 space-y-0.5 font-normal text-secondary">
                  {parsed.openQuestions.map((q, i) => (
                    <li key={i}>{q}</li>
                  ))}
                </ul>
              </div>
            )}

            {/* Layer 1: Flat hairline details disclosure */}
            {parsed.detailsMarkdown && (
              <div className="border-t border-border">
                <details className="group">
                  <summary className="flex items-center gap-1.5 py-1.5 px-0.5 text-[11.5px] font-medium text-secondary cursor-pointer select-none list-none [&::-webkit-details-marker]:hidden hover:text-primary transition-colors focus:outline-none focus-visible:ring-1 focus-visible:ring-accent/40 rounded-sm">
                    <ChevronRight size={12} className="text-muted transition-transform group-open:rotate-90 shrink-0" />
                    <span>Détails &amp; dossier dev</span>
                    <span className="ml-auto text-[10.5px] font-normal text-muted tabular-nums">
                      {parsed.detailsCount} {parsed.detailsCount > 1 ? 'points' : 'point'}
                    </span>
                  </summary>
                  <div className="pb-2 pl-4">
                    <MarkdownRenderer content={parsed.detailsMarkdown} />
                  </div>
                </details>
              </div>
            )}
          </>
        ) : (
          /* Edit mode: Project + Title + Type/Priority + ONE unified Markdown block */
          <div className="space-y-3">
            <div>
              <label className="block text-[10px] font-medium text-muted uppercase tracking-wide mb-1">
                Projet {projectMissing && <span className="text-red-500 normal-case">— requis</span>}
              </label>
              <Select value={projectId} onValueChange={setProjectId}>
                <SelectTrigger className={cn('w-full h-9 text-[13px]', projectMissing && 'border-red-500/50')}>
                  <SelectValue placeholder={projects.length === 0 ? 'Chargement…' : 'Sélectionner un projet'} />
                </SelectTrigger>
                <SelectContent>
                  {isMultiOrg ? (
                    projectsByOrg.map(([orgId, orgProjects]) => (
                      <SelectGroup key={orgId}>
                        <SelectLabel className="text-[10px] font-medium text-muted uppercase tracking-wide">
                          Org {shortOrg(orgId)}
                        </SelectLabel>
                        {orgProjects.map(p => (
                          <SelectItem key={p.id} value={p.id} className="text-[13px]">
                            <span className="font-medium">{p.name}</span>
                            <span className="ml-2 font-mono text-[11px] text-muted">{p.prefix}</span>
                          </SelectItem>
                        ))}
                      </SelectGroup>
                    ))
                  ) : (
                    projects.map(p => (
                      <SelectItem key={p.id} value={p.id} className="text-[13px]">
                        <span className="font-medium">{p.name}</span>
                        <span className="ml-2 font-mono text-[11px] text-muted">{p.prefix}</span>
                      </SelectItem>
                    ))
                  )}
                </SelectContent>
              </Select>
            </div>

            <div>
              <label className="block text-[10px] font-medium text-muted uppercase tracking-wide mb-1">
                Titre {titleMissing && <span className="text-red-500 normal-case">— requis</span>}
              </label>
              <Input
                value={title}
                onChange={e => setTitle(e.target.value)}
                placeholder="Écran : fait précis"
                className={cn('h-9 text-[13px]', titleMissing && 'border-red-500/50')}
              />
            </div>

            <div className="grid grid-cols-1 sm:grid-cols-2 gap-2.5">
              <div>
                <label className="block text-[10px] font-medium text-muted uppercase tracking-wide mb-1">
                  Type
                </label>
                <div className="flex flex-wrap gap-1" role="radiogroup" aria-label="Type">
                  {TYPE_OPTIONS.map(t => (
                    <button
                      key={t}
                      type="button"
                      role="radio"
                      aria-checked={type === t}
                      onClick={() => setType(t)}
                      className={cn(
                        'rounded-full px-2.5 py-1 text-[11px] font-medium border transition-colors',
                        type === t ? TYPE_STYLE[t] : 'border-border text-muted hover:text-primary',
                      )}
                    >
                      {TYPE_LABELS[t]}
                    </button>
                  ))}
                </div>
              </div>
              <div>
                <label className="block text-[10px] font-medium text-muted uppercase tracking-wide mb-1">
                  Priorité
                </label>
                <div className="flex flex-wrap gap-1" role="radiogroup" aria-label="Priorité">
                  {PRIORITY_OPTIONS.map(p => (
                    <button
                      key={p}
                      type="button"
                      role="radio"
                      aria-checked={priority === p}
                      onClick={() => setPriority(p)}
                      className={cn(
                        'rounded-full px-2.5 py-1 text-[11px] font-medium border transition-colors',
                        priority === p ? PRIORITY_STYLE[p] : 'border-border text-muted hover:text-primary',
                      )}
                    >
                      {PRIORITY_LABELS[p]}
                    </button>
                  ))}
                </div>
              </div>
            </div>

            <div>
              <label className="block text-[10px] font-medium text-muted uppercase tracking-wide mb-1">
                Description (Markdown)
              </label>
              <Textarea
                value={description}
                onChange={e => setDescription(e.target.value)}
                rows={Math.min(18, Math.max(7, description.split('\n').length + 1))}
                placeholder="**Constaté** — …&#10;**Attendu** — …&#10;&#10;## Détails&#10;…"
                className="font-mono text-[12px] leading-relaxed resize-y"
              />
            </div>
          </div>
        )}

        {/* Attachments — always 1-click accessible */}
        <IssueProposalAttachments attachments={attachments} onChange={setAttachments} />

        {((input.category && input.category.length > 0) || (input.tags && input.tags.length > 0)) && (
          <div className="flex flex-wrap gap-1">
            {input.category?.map(c => (
              <Badge key={c} variant="outline" className="h-5 text-[10px]">
                {c}
              </Badge>
            ))}
            {input.tags?.map(t => (
              <Badge key={t} variant="secondary" className="h-5 text-[10px]">
                #{t}
              </Badge>
            ))}
          </div>
        )}
      </div>

      {!inBatch && (
        <div className="flex items-center justify-between gap-2 px-3.5 py-2 border-t border-border bg-surface-hover/30">
          <span className="text-[11px] text-muted">
            {!canApprove ? (
              <span className="text-red-500">Complétez les champs requis</span>
            ) : (
              <span>Prêt à créer</span>
            )}
          </span>
          <div className="flex items-center gap-2">
            <Button onClick={handleCancel} variant="secondary" size="sm">
              <X size={12} />
              Annuler
            </Button>
            <Button
              onClick={handleApprove}
              disabled={!canApprove}
              size="sm"
              className="bg-amber-500 text-black hover:bg-amber-400"
            >
              <Check size={12} />
              Approuver
            </Button>
          </div>
        </div>
      )}
    </div>
  );
}
