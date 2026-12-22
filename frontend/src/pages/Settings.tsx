import { useState, useCallback } from 'react';
import { Link } from 'react-router-dom';
import { useOrganization } from '@clerk/clerk-react';
import { useQuery, useMutation, useQueryClient } from '@tanstack/react-query';
import { KeyRound, Plus, Trash2, Copy, Eye, EyeOff, CheckCircle2, AlertTriangle, Globe, UserPlus, Link2, Mail, GraduationCap } from 'lucide-react';
import { useApi } from '@/hooks/useApi';
import { useTranslation } from '@/hooks/useTranslation';
import { timeAgo } from '@/lib/utils';
import { IntegrationsTab } from '@/components/settings/IntegrationsTab';
import { NotificationPreferencesSection } from '@/components/settings/NotificationPreferencesSection';
import { NotificationSummaryCard } from '@/components/settings/NotificationSummaryCard';
import { OrgNotificationRolesSection } from '@/components/settings/OrgNotificationRolesSection';
import { OrganizationAccessProfile } from '@/components/settings/OrganizationAccessProfile';
import { createOnboardingTour } from '@/lib/onboarding';
import { ApiError } from '@/lib/api';
import type { ApiKey } from '@/lib/types';

export function Settings() {
  const { t } = useTranslation();

  const handleReplayTour = useCallback(() => {
    const tourDriver = createOnboardingTour(t);
    tourDriver.drive();
  }, [t]);

  return (
    <div className="p-4 md:p-6 space-y-8">
      <div>
        <h1 className="text-xl md:text-2xl font-bold text-primary">{t('settings.title')}</h1>
        <p className="mt-1 text-sm text-secondary">
          {t('settings.description')}
        </p>
      </div>

      {/* Invite Section */}
      <InviteSection />

      {/* Language Section */}
      <LanguageSection />

      {/* Replay Onboarding Tour */}
      <div className="rounded-xl border border-border bg-surface p-4 md:p-6">
        <div className="flex items-center justify-between">
          <div className="flex items-center gap-3">
            <GraduationCap size={20} className="text-accent" />
            <div>
              <h2 className="text-sm font-semibold text-primary uppercase tracking-wider">
                {t('settings.replayTour')}
              </h2>
            </div>
          </div>
          <button
            onClick={handleReplayTour}
            className="flex items-center gap-2 rounded-lg bg-accent px-4 py-2 text-sm font-medium text-black hover:bg-accent-hover transition-colors"
          >
            {t('settings.replayTour')}
          </button>
        </div>
      </div>

      {/* Notification Preferences (per-user) */}
      <NotificationPreferencesSection />

      {/* What the person receives, per project (BAA-39) */}
      <NotificationSummaryCard />

      {/* Integrations Section */}
      <IntegrationsTab />

      {/* Public Agent Runs (Org gate) */}
      <PublicAgentRunsSection />

      {/* Notification roles, defined once for the org */}
      <OrgNotificationRolesSection />

      {/* API Keys Section */}
      <ApiKeysSection />

      {/* Clerk Organization Profile */}
      <div className="rounded-xl border border-border bg-surface p-4 md:p-6">
        <h2 className="text-sm font-semibold text-primary uppercase tracking-wider mb-4">
          {t('settings.organization')}
        </h2>
        <OrganizationAccessProfile
          appearance={{
            elements: {
              rootBox: 'w-full',
              card: 'bg-transparent shadow-none',
            },
          }}
        />
      </div>
    </div>
  );
}

function InviteSection() {
  const { t } = useTranslation();
  const { organization } = useOrganization();
  const apiClient = useApi();
  const queryClient = useQueryClient();
  const [email, setEmail] = useState('');
  const [role, setRole] = useState('org:member');
  const [copiedId, setCopiedId] = useState<string | null>(null);
  const [error, setError] = useState('');

  // Fetch pending invitations
  const { data: pendingInvites = [] } = useQuery({
    queryKey: ['invites', organization?.id],
    queryFn: () => apiClient.invites.list(),
    enabled: !!organization,
  });

  const inviteMutation = useMutation({
    mutationFn: (data: { email_address: string; role?: string }) =>
      apiClient.invites.create(data),
    onSuccess: () => {
      setEmail('');
      setError('');
      queryClient.invalidateQueries({ queryKey: ['invites'] });
    },
    onError: (err: Error) => {
      setError(err.message || t('settings.invite.error'));
    },
  });

  const handleInvite = (e: React.FormEvent) => {
    e.preventDefault();
    if (!email.trim()) return;
    inviteMutation.mutate({ email_address: email.trim(), role });
  };

  const handleCopy = (url: string, id: string) => {
    navigator.clipboard.writeText(url);
    setCopiedId(id);
    setTimeout(() => setCopiedId(null), 2000);
  };

  if (!organization) return null;

  return (
    <div className="rounded-xl border border-border bg-surface p-4 md:p-6">
      <div className="flex items-center gap-2 mb-4">
        <UserPlus size={16} className="text-accent" />
        <h2 className="text-sm font-semibold text-primary uppercase tracking-wider">
          {t('settings.invite.title')}
        </h2>
      </div>

      <p className="text-sm text-secondary mb-4">
        {t('settings.invite.description', { org: organization.name })}
      </p>

      {/* Send new invite */}
      <form onSubmit={handleInvite} className="flex flex-col sm:flex-row gap-2">
        <div className="flex-1 flex gap-2">
          <input
            type="email"
            value={email}
            onChange={(e) => setEmail(e.target.value)}
            placeholder={t('settings.invite.emailPlaceholder')}
            className="flex-1 bg-bg border border-border rounded-lg px-3 py-2 text-sm text-primary placeholder-muted outline-none focus:border-accent transition-colors"
            required
          />
          <select
            value={role}
            onChange={(e) => setRole(e.target.value)}
            className="bg-bg border border-border rounded-lg px-3 py-2 text-sm text-primary outline-none focus:border-accent"
          >
            <option value="org:member">{t('settings.invite.member')}</option>
            <option value="org:admin">{t('settings.invite.admin')}</option>
          </select>
        </div>
        <button
          type="submit"
          disabled={inviteMutation.isPending || !email.trim()}
          className="flex items-center justify-center gap-2 bg-accent text-black px-4 py-2 rounded-lg text-sm font-semibold hover:bg-accent/90 transition-colors disabled:opacity-50"
        >
          <Mail size={14} />
          {inviteMutation.isPending ? t('settings.invite.sending') : t('settings.invite.send')}
        </button>
      </form>

      {/* Error */}
      {error && (
        <div className="mt-3 flex items-center gap-2 text-sm text-red-400">
          <AlertTriangle size={14} />
          {error}
        </div>
      )}

      {/* Pending invitations list */}
      {pendingInvites.length > 0 && (
        <div className="mt-5">
          <h3 className="text-xs font-semibold text-secondary uppercase tracking-wider mb-3">
            {t('settings.invite.pending')} ({pendingInvites.length})
          </h3>
          <div className="space-y-2">
            {pendingInvites.map((inv) => (
              <div
                key={inv.id}
                className="flex flex-col sm:flex-row sm:items-center gap-2 sm:gap-3 p-3 rounded-lg border border-border bg-bg"
              >
                {/* Email + role */}
                <div className="flex-1 min-w-0">
                  <p className="text-sm text-primary truncate">{inv.email_address}</p>
                  <p className="text-xs text-muted">
                    {inv.role === 'org:admin' ? t('settings.invite.admin') : t('settings.invite.member')}
                    {' · '}{t('settings.invite.pendingStatus')}
                  </p>
                </div>

                {/* Copy link button */}
                {(inv.short_url || inv.url) && (
                  <button
                    type="button"
                    onClick={() => handleCopy(inv.short_url || inv.url!, inv.id)}
                    className="flex items-center gap-1.5 px-3 py-1.5 rounded-lg border border-border text-xs font-medium text-secondary hover:text-primary hover:border-accent transition-colors shrink-0"
                  >
                    {copiedId === inv.id ? (
                      <>
                        <CheckCircle2 size={13} className="text-green-400" />
                        {t('settings.invite.copied')}
                      </>
                    ) : (
                      <>
                        <Link2 size={13} />
                        {t('settings.invite.copyLink')}
                      </>
                    )}
                  </button>
                )}
              </div>
            ))}
          </div>
          <p className="mt-2 text-xs text-muted">
            {t('settings.invite.linkHint')}
          </p>
        </div>
      )}
    </div>
  );
}

function LanguageSection() {
  const { t, i18n } = useTranslation();

  const handleLanguageChange = (lang: string) => {
    i18n.changeLanguage(lang);
  };

  return (
    <div className="rounded-xl border border-border bg-surface p-4 md:p-6">
      <div className="flex items-center gap-3 mb-4">
        <Globe size={20} className="text-accent" />
        <div>
          <h2 className="text-sm font-semibold text-primary uppercase tracking-wider">
            {t('settings.language')}
          </h2>
          <p className="text-xs text-secondary mt-0.5">
            {t('settings.languageDesc')}
          </p>
        </div>
      </div>
      <select
        value={i18n.language}
        onChange={(e) => handleLanguageChange(e.target.value)}
        className="w-full max-w-xs rounded-lg border border-border bg-bg px-3 py-2.5 text-sm text-primary focus:border-accent focus:outline-none transition-colors"
      >
        <option value="en">English</option>
        <option value="fr">Français</option>
      </select>
    </div>
  );
}

function ApiKeysSection() {
  const { t } = useTranslation();
  const apiClient = useApi();
  const queryClient = useQueryClient();
  const [showCreate, setShowCreate] = useState(false);
  const [newKeyName, setNewKeyName] = useState('');
  const [newKeySecret, setNewKeySecret] = useState<string | null>(null);
  const [copied, setCopied] = useState(false);

  const { data: apiKeys = [], isLoading, error } = useQuery({
    queryKey: ['api-keys'],
    queryFn: () => apiClient.apiKeys.list(),
    retry: false,
  });

  const createMutation = useMutation({
    mutationFn: (name: string) => apiClient.apiKeys.create({ name }),
    onSuccess: (data) => {
      setNewKeySecret(data.key);
      setNewKeyName('');
      queryClient.invalidateQueries({ queryKey: ['api-keys'] });
    },
  });

  const deleteMutation = useMutation({
    mutationFn: (id: string) => apiClient.apiKeys.delete(id),
    onSuccess: () => {
      queryClient.invalidateQueries({ queryKey: ['api-keys'] });
    },
  });

  const handleCreate = (e: React.FormEvent) => {
    e.preventDefault();
    if (!newKeyName.trim()) return;
    createMutation.mutate(newKeyName.trim());
  };

  const handleCopy = async (text: string) => {
    await navigator.clipboard.writeText(text);
    setCopied(true);
    setTimeout(() => setCopied(false), 2000);
  };

  // If the API keys endpoint returns a 404/error, the backend might not support it yet
  const endpointAvailable = !error;

  return (
    <div className="rounded-xl border border-border bg-surface p-4 md:p-6">
      <div className="flex items-center justify-between mb-6">
        <div className="flex items-center gap-3">
          <KeyRound size={20} className="text-accent" />
          <div>
            <h2 className="text-sm font-semibold text-primary uppercase tracking-wider">
              {t('settings.apiKeys')}
            </h2>
            <p className="text-xs text-secondary mt-0.5">
              {t('settings.apiKeysDesc')}
            </p>
          </div>
        </div>
      </div>

      {/* New Key Created Banner + Curl Examples */}
      {newKeySecret && (
        <div className="mb-6 space-y-4">
          <div className="rounded-lg border border-amber-500/30 bg-amber-500/10 p-4">
            <div className="flex items-start gap-3">
              <AlertTriangle size={20} className="text-amber-400 shrink-0 mt-0.5" />
              <div className="flex-1 min-w-0">
                <p className="text-sm font-medium text-amber-200">
                  {t('settings.copyWarning')}
                </p>
                <div className="mt-2 flex flex-col sm:flex-row items-stretch sm:items-center gap-2">
                  <code className="flex-1 rounded-md bg-bg px-3 py-2 text-xs font-mono text-primary border border-border truncate min-w-0">
                    {newKeySecret}
                  </code>
                  <button
                    onClick={() => handleCopy(newKeySecret)}
                    className="shrink-0 rounded-md bg-surface-hover p-2 text-secondary hover:text-primary transition-colors"
                  >
                    {copied ? <CheckCircle2 size={16} className="text-green-400" /> : <Copy size={16} />}
                  </button>
                </div>
                <button
                  onClick={() => setNewKeySecret(null)}
                  className="mt-2 text-xs text-amber-400 hover:underline"
                >
                  {t('settings.dismiss')}
                </button>
              </div>
            </div>
          </div>

          {/* Quick Start Curl Examples */}
          <div className="rounded-lg border border-accent/20 bg-accent/5 p-4">
            <h3 className="text-xs font-semibold text-accent mb-3 flex items-center gap-2">
              🚀 {t('settings.quickStart')}
            </h3>
            <div className="space-y-3 text-[11px] font-mono">
              <div>
                <p className="text-secondary mb-1 font-sans text-xs">{t('settings.qs.listProjects')}</p>
                <code className="block rounded bg-bg border border-border p-2 text-primary whitespace-pre-wrap break-all">
                  {`curl -s https://api.baaton.dev/api/v1/projects \\\n  -H "Authorization: Bearer ${newKeySecret}"`}
                </code>
              </div>
              <div>
                <p className="text-secondary mb-1 font-sans text-xs">{t('settings.qs.createIssue')}</p>
                <code className="block rounded bg-bg border border-border p-2 text-primary whitespace-pre-wrap break-all">
                  {`curl -s -X POST https://api.baaton.dev/api/v1/issues \\\n  -H "Authorization: Bearer ${newKeySecret}" \\\n  -H "Content-Type: application/json" \\\n  -d '{"project_id":"YOUR_PROJECT_ID","title":"Bug report","issue_type":"bug","priority":"high"}'`}
                </code>
              </div>
              <div>
                <p className="text-secondary mb-1 font-sans text-xs">{t('settings.qs.agentSkill')}</p>
                <code className="block rounded bg-bg border border-border p-2 text-primary whitespace-pre-wrap break-all">
                  {`# Add to your agent's SKILL.md or .env:\nBAATON_API_KEY=${newKeySecret}\nBAATON_BASE_URL=https://api.baaton.dev/api/v1`}
                </code>
              </div>
              <div>
                <p className="text-secondary mb-1 font-sans text-xs">{t('settings.qs.fullDocs')}</p>
                <code className="block rounded bg-bg border border-border p-2 text-primary whitespace-pre-wrap break-all">
                  {`curl -s https://api.baaton.dev/api/v1/public/docs`}
                </code>
              </div>
            </div>
            <Link to="/docs" className="inline-flex items-center gap-1 mt-3 text-xs text-accent hover:underline">
              {t('settings.qs.viewDocs')} →
            </Link>
          </div>
        </div>
      )}

      {/* Create Form */}
      {showCreate ? (
        <form onSubmit={handleCreate} className="mb-6 flex flex-col sm:flex-row sm:items-end gap-3">
          <div className="flex-1">
            <label className="block text-xs text-secondary mb-1.5">{t('settings.keyName')}</label>
            <input
              type="text"
              value={newKeyName}
              onChange={(e) => setNewKeyName(e.target.value)}
              placeholder={t('settings.keyNamePlaceholder')}
              className="w-full rounded-lg border border-border bg-bg px-3 py-2.5 text-sm text-primary placeholder-secondary focus:border-accent focus:outline-none transition-colors"
              autoFocus
            />
          </div>
          <button
            type="submit"
            disabled={!newKeyName.trim() || createMutation.isPending}
            className="rounded-lg bg-accent px-4 py-2.5 text-sm font-medium text-black hover:bg-accent-hover disabled:opacity-40 disabled:cursor-not-allowed transition-colors"
          >
            {createMutation.isPending ? t('settings.creatingKey') : t('settings.createKey')}
          </button>
          <button
            type="button"
            onClick={() => { setShowCreate(false); setNewKeyName(''); }}
            className="rounded-lg px-3 py-2.5 text-sm text-secondary hover:text-primary transition-colors"
          >
            {t('settings.cancel')}
          </button>
        </form>
      ) : (
        <button
          onClick={() => setShowCreate(true)}
          className="mb-6 flex items-center gap-2 rounded-lg border border-dashed border-border px-4 py-2.5 text-sm text-secondary hover:border-accent hover:text-accent transition-colors w-full justify-center min-h-[44px]"
        >
          <Plus size={16} />
          {t('settings.generateKey')}
        </button>
      )}

      {/* Existing Keys List */}
      {!endpointAvailable ? (
        <div className="text-center py-6 text-xs text-secondary">
          <p>{t('settings.noKeysEndpoint')}</p>
          <p className="mt-1">{t('settings.noKeysEndpointHint')}</p>
        </div>
      ) : isLoading ? (
        <div className="text-center py-6 text-sm text-secondary">{t('settings.loadingKeys')}</div>
      ) : apiKeys.length === 0 ? (
        <div className="text-center py-6 text-xs text-secondary">
          {t('settings.noKeys')}
        </div>
      ) : (
        <div className="space-y-2">
          {apiKeys.map((key) => (
            <ApiKeyRow
              key={key.id}
              apiKey={key}
              onDelete={() => {
                if (confirm(t('settings.revokeConfirm', { name: key.name }))) {
                  deleteMutation.mutate(key.id);
                }
              }}
            />
          ))}
        </div>
      )}

      {/* Usage info */}
      <div className="mt-6 rounded-lg border border-border bg-bg p-4 overflow-x-auto">
        <h3 className="text-xs font-semibold text-primary mb-2">{t('settings.usage')}</h3>
        <div className="space-y-2 text-xs text-secondary font-mono whitespace-nowrap">
          <p>{t('settings.usageComment')}</p>
          <p className="text-primary">curl -H &quot;Authorization: Bearer baa_your_key_here&quot; \</p>
          <p className="text-primary pl-4">https://api.baaton.dev/api/v1/projects</p>
        </div>
      </div>
    </div>
  );
}

function ApiKeyRow({ apiKey, onDelete }: { apiKey: ApiKey; onDelete: () => void }) {
  const { t } = useTranslation();
  const [showPrefix, setShowPrefix] = useState(false);

  return (
    <div className="flex items-center justify-between rounded-lg border border-border bg-bg px-4 py-3 min-h-[44px]">
      <div className="flex items-center gap-3 min-w-0">
        <KeyRound size={16} className="text-secondary shrink-0" />
        <div className="min-w-0">
          <p className="text-sm font-medium text-primary truncate">{apiKey.name}</p>
          <div className="flex items-center gap-2 mt-0.5">
            <button
              onClick={() => setShowPrefix(!showPrefix)}
              className="text-[10px] font-mono text-secondary hover:text-primary transition-colors flex items-center gap-1"
            >
              {showPrefix ? (
                <>
                  <EyeOff size={10} />
                  {apiKey.key_prefix}…
                </>
              ) : (
                <>
                  <Eye size={10} />
                  ••••••••
                </>
              )}
            </button>
            <span className="text-[10px] text-secondary">
              · {t('settings.created', { time: timeAgo(apiKey.created_at) })}
            </span>
            {apiKey.last_used_at && (
              <span className="text-[10px] text-secondary hidden sm:inline">
                · {t('settings.used', { time: timeAgo(apiKey.last_used_at) })}
              </span>
            )}
          </div>
        </div>
      </div>
      <button
        onClick={onDelete}
        className="rounded-md p-1.5 text-secondary hover:bg-red-500/10 hover:text-red-400 transition-all shrink-0"
      >
        <Trash2 size={14} />
      </button>
    </div>
  );
}

export default Settings;

function PublicAgentRunsSection() {
  const { t } = useTranslation();
  const { organization } = useOrganization();
  const apiClient = useApi();
  const [enabled, setEnabled] = useState<boolean | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [saving, setSaving] = useState(false);

  // Best-effort GET: backend may not expose /orgs/:id yet. Fall back to the
  // optimistic UI (default false) — the PATCH echo will reconcile state.
  const orgId = organization?.id ?? null;
  useQuery({
    queryKey: ['org-settings', orgId],
    enabled: !!orgId,
    retry: false,
    staleTime: 60_000,
    queryFn: async () => {
      try {
        const data = await apiClient.orgs.get(orgId!);
        setEnabled(Boolean(data.agent_runs_public_enabled));
        return data;
      } catch (err) {
        if (err instanceof ApiError && (err.status === 404 || err.status === 405)) {
          // No GET endpoint yet — start from a safe default and let the user toggle.
          setEnabled((curr) => (curr === null ? false : curr));
          return null;
        }
        throw err;
      }
    },
  });

  if (!organization) return null;

  const current = enabled ?? false;

  const handleToggle = async () => {
    if (saving || !orgId) return;
    const next = !current;
    setEnabled(next);
    setError(null);
    setSaving(true);
    try {
      const updated = await apiClient.orgs.updateSettings(orgId, {
        agent_runs_public_enabled: next,
      });
      setEnabled(Boolean(updated.agent_runs_public_enabled ?? next));
    } catch {
      setEnabled(!next);
      setError(t('settings.org.allowPublicRuns.saveError', {
        defaultValue: 'Could not save org setting',
      }));
    } finally {
      setSaving(false);
    }
  };

  return (
    <div className="rounded-xl border border-border bg-surface p-4 md:p-6">
      <div className="flex items-start justify-between gap-4">
        <div className="flex items-start gap-3 min-w-0">
          <Globe size={20} className="text-accent shrink-0 mt-0.5" />
          <div className="min-w-0">
            <h2 className="text-sm font-semibold text-primary uppercase tracking-wider">
              {t('settings.org.allowPublicRuns.title', {
                defaultValue: 'Allow public agent runs',
              })}
            </h2>
            <p className="text-xs text-secondary mt-1 leading-relaxed">
              {t('settings.org.allowPublicRuns.desc', {
                defaultValue:
                  'Members can publish individual agent runs as shareable receipts at r.baaton.dev.',
              })}
            </p>
            {error && (
              <p className="mt-2 text-[11px] text-red-400">{error}</p>
            )}
          </div>
        </div>

        <button
          type="button"
          role="switch"
          aria-checked={current}
          onClick={handleToggle}
          disabled={saving}
          className={`relative inline-flex h-6 w-11 shrink-0 items-center rounded-full transition-colors focus:outline-none focus:ring-2 focus:ring-amber-500/30 disabled:opacity-50 ${
            current ? 'bg-accent' : 'bg-border'
          }`}
        >
          <span
            className={`inline-block h-5 w-5 transform rounded-full bg-bg shadow transition-transform ${
              current ? 'translate-x-5' : 'translate-x-0.5'
            }`}
          />
        </button>
      </div>
    </div>
  );
}
