import { useState, type ComponentProps } from 'react';
import { OrganizationProfile, useAuth, useOrganization } from '@clerk/clerk-react';
import { useMutation, useQuery, useQueryClient } from '@tanstack/react-query';
import { Shield } from 'lucide-react';
import { useApi } from '@/hooks/useApi';
import { useTranslation } from '@/hooks/useTranslation';

type MemberAccess = {
  user_id: string;
  role: string;
  display_name: string;
  identifier: string;
  suspended_at: string | null;
  clerk_detached: boolean;
};

const buttonClass = 'shrink-0 rounded-md border border-border px-3 py-1.5 text-xs font-medium text-primary transition-colors hover:bg-surface-hover focus-visible:ring-2 focus-visible:ring-accent/50 active:scale-[0.98] disabled:opacity-50';

export function OrganizationAccessProfile(props: ComponentProps<typeof OrganizationProfile>) {
  const { t } = useTranslation();
  const { membership } = useOrganization();
  const canManageAccess = membership?.role === 'org:admin' || membership?.role === 'org:owner';
  return (
    <OrganizationProfile {...props}>
      {canManageAccess && (
        <OrganizationProfile.Page
          label={t('settings.memberAccess.title', { defaultValue: 'Member access' })}
          url="member-access"
          labelIcon={<Shield size={16} />}
        >
          <MemberAccessPage />
        </OrganizationProfile.Page>
      )}
    </OrganizationProfile>
  );
}

function MemberAccessPage() {
  const { organization } = useOrganization();
  return organization ? <MemberAccessList key={organization.id} orgId={organization.id} /> : null;
}

function MemberAccessList({ orgId }: { orgId: string }) {
  const { t } = useTranslation();
  const { userId } = useAuth();
  const api = useApi();
  const queryClient = useQueryClient();
  const queryKey = ['member-access', orgId];
  const path = `/orgs/${encodeURIComponent(orgId)}/member-access`;
  const [search, setSearch] = useState('');
  const [confirmation, setConfirmation] = useState<string | null>(null);

  const members = useQuery({ queryKey, queryFn: () => api.get<MemberAccess[]>(path) });
  const change = useMutation({
    mutationFn: ({ id, suspended }: { id: string; suspended: boolean }) =>
      api.patch<void>(`${path}/${encodeURIComponent(id)}`, { suspended }),
    onSettled: async () => {
      setConfirmation(null);
      await Promise.all([
        queryClient.invalidateQueries({ queryKey }),
        queryClient.invalidateQueries({ queryKey: ['org-members'] }),
      ]);
    },
  });
  const term = search.trim().toLowerCase();
  const visible = (members.data ?? []).filter((member) =>
    [member.display_name, member.identifier].some((value) => value.toLowerCase().includes(term)),
  );

  return (
    <section className="space-y-4 text-primary">
      <div>
        <h2 className="text-base font-semibold">{t('settings.memberAccess.title', { defaultValue: 'Member access' })}</h2>
        <p className="mt-1 text-sm text-secondary">{t('settings.memberAccess.description', { defaultValue: 'Suspend a member’s access to this workspace without deleting their work. Reactivate it at any time.' })}</p>
      </div>
      {members.isPending && (
        <div className="h-24 animate-pulse rounded-lg border border-border bg-surface" aria-busy="true" />
      )}
      {members.isError && (
        <div className="flex items-center justify-between gap-3 text-sm text-secondary" role="alert">
          {t('settings.memberAccess.loadError', { defaultValue: 'Could not load members.' })}
          <button type="button" className={buttonClass} onClick={() => void members.refetch()}>
            {t('settings.memberAccess.retry', { defaultValue: 'Retry' })}
          </button>
        </div>
      )}
      {change.isError && (
        <p role="alert" className="text-sm text-destructive">{t('settings.memberAccess.changeError', { defaultValue: 'Could not complete the access change. Check the status below and retry.' })}</p>
      )}
      {members.data && (
        <>
          <input
            type="search"
            value={search}
            onChange={(event) => setSearch(event.target.value)}
            aria-label={t('settings.memberAccess.search', { defaultValue: 'Search members' })}
            placeholder={t('settings.memberAccess.search', { defaultValue: 'Search members' })}
            className="w-full rounded-md border border-border bg-bg px-3 py-2 text-sm outline-none focus-visible:ring-2 focus-visible:ring-accent/50"
          />
          {visible.length === 0 ? (
            <p className="text-sm text-secondary">{t('settings.memberAccess.empty', { defaultValue: 'No matching members.' })}</p>
          ) : (
            <ul className="divide-y divide-border rounded-xl border border-border bg-surface">
              {visible.map((member) => {
                const suspended = member.suspended_at !== null;
                const pending = suspended && !member.clerk_detached;
                const canSuspend = member.role === 'org:member' && member.user_id !== userId;
                return (
                  <li key={member.user_id} className="space-y-2 px-3 py-2.5">
                    <div className="flex flex-wrap items-center justify-between gap-2">
                      <div className="min-w-0 flex-1">
                        <div className="truncate text-sm font-medium">{member.display_name || member.identifier}</div>
                        {member.display_name && <div className="truncate text-xs text-muted">{member.identifier}</div>}
                      </div>
                      {suspended && (
                        <span className="rounded-full bg-amber-500/10 px-2 py-0.5 text-xs text-accent">
                          {pending
                            ? t('settings.memberAccess.syncPending', { defaultValue: 'Clerk sync required' })
                            : t('settings.memberAccess.suspended', { defaultValue: 'Suspended' })}
                        </span>
                      )}
                      {canSuspend && !suspended && confirmation !== member.user_id && (
                        <button type="button" className={buttonClass} disabled={change.isPending} onClick={() => {
                          change.reset();
                          setConfirmation(member.user_id);
                        }}>
                          {t('settings.memberAccess.suspend', { defaultValue: 'Suspend' })}
                        </button>
                      )}
                      {pending && (
                        <button type="button" className={buttonClass} disabled={change.isPending} onClick={() => change.mutate({ id: member.user_id, suspended: true })}>
                          {t('settings.memberAccess.retry', { defaultValue: 'Retry' })}
                        </button>
                      )}
                      {suspended && (
                        <button type="button" className={buttonClass} disabled={change.isPending} onClick={() => change.mutate({ id: member.user_id, suspended: false })}>
                          {t('settings.memberAccess.reactivate', { defaultValue: 'Reactivate' })}
                        </button>
                      )}
                    </div>
                    {confirmation === member.user_id && !suspended && (
                      <div className="flex flex-wrap items-center gap-2">
                        <p className="w-full text-xs text-secondary">{t('settings.memberAccess.confirmation', { defaultValue: 'This member and their API keys will lose access to this workspace.' })}</p>
                        <button type="button" className={buttonClass} disabled={change.isPending} onClick={() => change.mutate({ id: member.user_id, suspended: true })}>
                          {t('settings.memberAccess.confirm', { defaultValue: 'Confirm suspension' })}
                        </button>
                        <button type="button" className={buttonClass} disabled={change.isPending} onClick={() => setConfirmation(null)}>
                          {t('settings.memberAccess.cancel', { defaultValue: 'Cancel' })}
                        </button>
                      </div>
                    )}
                  </li>
                );
              })}
            </ul>
          )}
        </>
      )}
    </section>
  );
}
