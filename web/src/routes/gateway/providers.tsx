import { PROVIDER_PRESETS } from './provider-presets';
import { useEffect, useState } from 'react';
import { useTranslation } from 'react-i18next';
import { useNavigate } from '@tanstack/react-router';
import { useMutation, useQuery, useQueryClient } from '@tanstack/react-query';
import { Card, CardContent } from '@/components/ui/card';
import { Button } from '@/components/ui/button';
import { Tabs, TabsContent, TabsList, TabsTrigger } from '@/components/ui/tabs';
import { StatusIndicator } from '@/components/ui/status-indicator';
import { ProviderTypeBadge } from '@/components/ui/provider-type-badge';
import {
  Table,
  TableBody,
  TableCell,
  TableHead,
  TableHeader,
  TableRow,
} from '@/components/ui/table';
import { Plus, Trash2, Pencil, Plug, AlertCircle, Download, RefreshCw, Activity, MoreHorizontal } from 'lucide-react';
import { Alert, AlertDescription } from '@/components/ui/alert';
import { Badge } from '@/components/ui/badge';
import { Progress } from '@/components/ui/progress';
import {
  DropdownMenu,
  DropdownMenuContent,
  DropdownMenuItem,
  DropdownMenuSeparator,
  DropdownMenuTrigger,
} from '@/components/ui/dropdown-menu';
import { api, apiDelete, apiPost, hasPermission } from '@/lib/api';
import { DEMO_PROVIDERS, DEMO_STATUS, isDevDemoMode } from '@/lib/dev-demo';
import { ConfirmDialog } from '@/components/confirm-dialog';
import { DataTablePagination } from '@/components/data-table-pagination';
import { PageHeader } from '@/components/layout/page-header';
import { useNow } from '@/hooks/use-now';
import { openLiveSocket } from '@/lib/live-socket';
import { useClientPagination } from '@/hooks/use-client-pagination';
import { Skeleton } from '@/components/ui/skeleton';
import { toast } from 'sonner';
import { formatCoreMsg } from './core-msg';
import { chatgptPlanLabel, type Provider, type ProviderStatusSummary } from './provider-types';
import { CreateProviderDialog } from './provider-dialogs';
import { EditProviderDialog } from './provider-dialogs';
import { ProviderProbeDialog } from './provider-probe-dialog';
import { ModelDataPanel } from './model-data';
import { ProviderProxies } from './provider-proxies';

const liveStatusKey = ['admin', 'providers', 'status-summary', 'live'] as const;

function RefreshStatus({ providerId, subscription }: { providerId: string; subscription: boolean }) {
  const { t } = useTranslation();
  const client = useQueryClient();
  const refresh = useMutation({
    mutationFn: () => apiPost<ProviderStatusSummary>(`/api/admin/providers/${providerId}/refresh-status`, {}),
    onSuccess: async (next) => {
      const pending = client.isFetching({ queryKey: liveStatusKey });
      if (pending) await client.cancelQueries({ queryKey: liveStatusKey });
      client.setQueryData<ProviderStatusSummary[]>(liveStatusKey, (rows) =>
        rows?.map((row) => row.provider_id === providerId
          && (row.fetched_at_ms ?? 0) <= (next.fetched_at_ms ?? 0) ? next : row));
      if (!next.balance && !next.subscription?.windows.length) {
        toast.info(t(subscription ? 'providers.quotaUnavailable' : 'providers.balanceUnavailable'));
      }
      if (pending || !client.getQueryData(liveStatusKey)) {
        await client.invalidateQueries({ queryKey: liveStatusKey });
      }
    },
    onError: (error) => toast.error(error.message || t('common.operationFailed')),
  });
  const label = t('providers.accountStatus.refresh');
  return (
    <Button variant="ghost" size="icon-xs" title={label} aria-label={label}
      disabled={refresh.isPending} onClick={() => refresh.mutate()}>
      <RefreshCw className={refresh.isPending ? 'animate-spin' : undefined} />
    </Button>
  );
}

function formatQuotaRefreshIn(resetsAtMs: number | null | undefined, now: number): string | null {
  if (!resetsAtMs) return null;
  const remainingMs = Math.max(0, resetsAtMs - now);
  const totalMinutes = Math.ceil(remainingMs / 60_000);
  if (totalMinutes < 60) return `${totalMinutes}m`;
  const hours = Math.floor(totalMinutes / 60);
  const minutes = totalMinutes % 60;
  if (hours < 24) return minutes ? `${hours}h ${minutes}m` : `${hours}h`;
  const days = Math.floor(hours / 24);
  const restHours = hours % 24;
  return restHours ? `${days}d ${restHours}h` : `${days}d`;
}

export function ProvidersPage() {
  const { t, i18n } = useTranslation();
  const navigate = useNavigate();
  const queryClient = useQueryClient();
  const demoMode = isDevDemoMode();
  const now = useNow(5000);
  const [tab, setTab] = useState('providers');
  const providersQuery = useQuery({
    queryKey: ['admin', 'providers', demoMode ? 'demo' : 'live'],
    queryFn: ({ signal }) => demoMode ? Promise.resolve(DEMO_PROVIDERS) : api<Provider[]>('/api/admin/providers', { signal }),
  });
  const statusQuery = useQuery({
    queryKey: demoMode ? ['admin', 'providers', 'status-summary', 'demo'] : liveStatusKey,
    queryFn: ({ signal }) => demoMode ? Promise.resolve(DEMO_STATUS) : api<ProviderStatusSummary[]>('/api/admin/providers/status-summary', { signal }),
    refetchInterval: demoMode ? false : 30_000,
  });
  useEffect(() => {
    if (demoMode || tab !== 'providers') return;
    // Coalesce bursts, but always read once more if an update arrived
    // while the previous summary was in flight.
    let reading = false;
    let dirty = false;
    let stopped = false;
    async function readLatest() {
      if (reading) {
        dirty = true;
        return;
      }
      reading = true;
      do {
        dirty = queryClient.isFetching({ queryKey: liveStatusKey }) > 0;
        await queryClient.refetchQueries({ queryKey: liveStatusKey, type: 'active' }, { cancelRefetch: false });
      } while (dirty && !stopped);
      reading = false;
    }
    const close = openLiveSocket({
      ticketPath: '/api/admin/providers/ws-ticket',
      onMessage: (event) => {
        if (event && typeof event === 'object' && 'type' in event && event.type === 'providers_changed') {
          void readLatest();
        }
      },
    });
    return () => {
      stopped = true;
      close();
    };
  }, [demoMode, tab, queryClient]);
  const statusById = new Map((statusQuery.data ?? []).map((item) => [item.provider_id, item]));
  const providers = providersQuery.data ?? [];
  const loading = providersQuery.isPending;
  const error = providersQuery.error?.message ?? '';
  const pager = useClientPagination(providers, 20);
  const invalidateProviders = async () => {
    await Promise.all([
      queryClient.invalidateQueries({ queryKey: ['admin', 'providers'] }),
      queryClient.invalidateQueries({ queryKey: ['admin', 'providers', 'status-summary'] }),
    ]);
  };
  const [createDialogOpen, setCreateDialogOpen] = useState(false);
  const [createProxyOpen, setCreateProxyOpen] = useState(false);

  // Edit state
  const [editDialogOpen, setEditDialogOpen] = useState(false);
  const [editProvider, setEditProvider] = useState<Provider | null>(null);
  const [probeProvider, setProbeProvider] = useState<Provider | null>(null);
  const [deleteTargetId, setDeleteTargetId] = useState<string | null>(null);
  const [rechecking, setRechecking] = useState<string | null>(null);

  const handleDelete = async (id: string) => {
    if (demoMode) {
      toast.info('演示模式不会删除数据');
      return;
    }
    try {
      await apiDelete(`/api/admin/providers/${id}`);
      setDeleteTargetId(null);
      toast.success(t('common.deleteSuccess'));
      await invalidateProviders();
    } catch (err) {
      toast.error(err instanceof Error ? err.message : t('common.operationFailed'));
    }
  };

  /// Re-probe every model this provider exposes, overwriting what we
  /// previously concluded. Verdicts never expire and nothing polls the
  /// upstream, so this is how an operator says "I enabled that model on
  /// your side, look again".
  const recheckModels = async (providerId: string) => {
    if (demoMode) {
      toast.info('演示模式不会执行写入或刷新请求');
      return;
    }
    setRechecking(providerId);
    try {
      const res = await apiPost<{
        checked: number;
        available: number;
        unavailable: { upstream: string; reason: string }[];
      }>(`/api/admin/providers/${providerId}/recheck-models`, {});
      toast.success(
        t('providers.recheckDone', { available: res.available, checked: res.checked }),
        res.unavailable.length
          ? {
              description: t('providers.recheckUnavailable', {
                count: res.unavailable.length,
                models: res.unavailable
                  .slice(0, 5)
                  .map((m) => m.upstream)
                  .join(', '),
              }),
              duration: 10000,
            }
          : undefined,
      );
    } catch (err) {
      toast.error(err instanceof Error ? err.message : t('common.operationFailed'));
    } finally {
      setRechecking(null);
    }
  };

  const openEditDialog = (p: Provider) => {
    if (demoMode) {
      toast.info('演示数据不可编辑');
      return;
    }
    setEditProvider(p);
    setEditDialogOpen(true);
  };

  const providerPanel = (
    <>
      {error && (
        <Alert variant="destructive" className="mb-4">
          <AlertCircle className="h-4 w-4" />
          <AlertDescription>{error}</AlertDescription>
        </Alert>
      )}

      <Card className="flex flex-col min-h-0 flex-1 py-0 gap-0">
        <CardContent className="p-0 overflow-auto flex-1 [&>[data-slot=table-container]]:overflow-visible">
          {loading ? (
            <div className="space-y-3">
              {[...Array(3)].map((_, i) => (
                <div key={i} className="flex items-center gap-4">
                  <Skeleton className="h-4 w-32" />
                  <Skeleton className="h-5 w-16 rounded-full" />
                  <Skeleton className="h-4 w-48" />
                  <Skeleton className="h-5 w-14 rounded-full" />
                  <Skeleton className="h-4 w-20" />
                </div>
              ))}
            </div>
          ) : providers.length === 0 ? (
            <div className="flex h-full flex-col items-center justify-center text-center">
              <Plug className="h-10 w-10 text-muted-foreground mb-3" />
              <p className="text-sm text-muted-foreground">{t('providers.noProviders')}</p>
              <p className="text-xs text-muted-foreground mt-1">{t('providers.noProvidersHint')}</p>
            </div>
          ) : (
            <Table>
              <TableHeader className="sticky top-0 z-10 bg-card [&_tr]:border-b shadow-[inset_0_-1px_0_var(--border)]">
                <TableRow>
                  <TableHead className="w-1/4 text-xs">{t('common.name')}</TableHead>
                  <TableHead className="w-[35%] text-xs">{t('providers.accountStatus.providerColumn')}</TableHead>
                  <TableHead className="w-2/5 text-xs">{t('providers.accountStatus.quotaColumn')}</TableHead>
                  <TableHead className="text-xs">{t('common.status')}</TableHead>
                  <TableHead className="text-xs">{t('providers.created')}</TableHead>
                  <TableHead className="w-10" />
                </TableRow>
              </TableHeader>
              <TableBody>
                {pager.paginated.map((p) => {
                  const summary = statusById.get(p.id);
                  const depleted = p.is_active && summary?.quota_exhausted;
                  const meta = summary?.account_meta ?? p.config_json?.account_meta;
                  const planName = chatgptPlanLabel(meta?.plan);
                  const windows = summary?.subscription?.windows ?? [];
                  const tightest = windows
                    .filter((w) => w.resets_at_ms == null || w.resets_at_ms > now)
                    .reduce<(typeof windows)[number] | undefined>(
                      (acc, cur) => !acc || cur.used_percent > acc.used_percent ? cur : acc, undefined,
                    );
                  const resetIn = formatQuotaRefreshIn(tightest?.resets_at_ms, now);
                  const updated = summary?.fetched_at_ms ? t('providers.accountStatus.updated', {
                    time: new Date(summary.fetched_at_ms).toLocaleString(i18n.language),
                  }) : undefined;
                  const hasSubscription = p.provider_type === 'chatgpt' || p.config_json?.signed_in || p.config_json?.preset === 'zai';
                  const canRefresh = p.is_active && !demoMode && p.provider_type !== 'bedrock'
                    && (hasSubscription || p.config_json?.options?.balance !== 'off');
                  const numFmt = new Intl.NumberFormat(i18n.language, { maximumFractionDigits: 4 });
                  return (
                  <TableRow key={p.id}>
                    <TableCell className="font-medium">{p.display_name || p.name}</TableCell>
                    <TableCell>
                      <div className="flex flex-col gap-1.5">
                        <div className="flex items-center gap-1.5">
                          {p.provider_type === 'chatgpt' ? (
                            <Badge
                              variant="secondary"
                              className="bg-violet-500/10 px-2 py-1 text-xs text-violet-600 dark:text-violet-400"
                            >
                              {t('providers.chatgptAccount')}
                            </Badge>
                          ) : (
                            PROVIDER_PRESETS.find((preset) => preset.id === p.config_json?.preset)?.label
                              ? <Badge variant="secondary" className="text-xs">{PROVIDER_PRESETS.find((preset) => preset.id === p.config_json?.preset)?.label}</Badge>
                              : <ProviderTypeBadge type={p.provider_type} />
                          )}
                          {planName && (
                            <Badge variant="secondary" className="px-1.5 py-0 text-[10px]">
                              {planName}
                            </Badge>
                          )}
                          {meta?.needs_login && (
                            <Badge variant="destructive" className="px-1.5 py-0 text-[10px]">
                              {t('providers.accountStatus.needsLogin')}
                            </Badge>
                          )}
                        </div>
                        {meta?.email && (
                          <span className="w-0 min-w-full truncate text-xs text-muted-foreground" title={meta.email}>
                            {meta.email}
                          </span>
                        )}
                      </div>
                    </TableCell>
                    <TableCell className="relative pr-10 text-xs" title={updated}>
                      {canRefresh && (
                        <div className="absolute right-2 top-1/2 -translate-y-1/2 text-muted-foreground">
                          <RefreshStatus providerId={p.id} subscription={Boolean(hasSubscription)} />
                        </div>
                      )}
                      <div className="flex min-w-48 flex-col gap-1 whitespace-normal">
                        {tightest && (
                          <div className="flex flex-col gap-1">
                            <div className="flex flex-wrap items-center justify-between gap-x-2 gap-y-1 text-[11px]">
                              <span>{tightest.window} · {Math.round(tightest.used_percent)}%</span>
                              {resetIn && (
                                <span className="text-muted-foreground">
                                  {t('providers.quotaRefreshIn', { time: resetIn })}
                                </span>
                              )}
                              {(summary?.subscription?.reset_credits ?? 0) > 0 && (
                                <Badge variant="outline" className="px-1 py-0 text-[10px]">
                                  {t('providers.resetCredits.available', { count: summary?.subscription?.reset_credits ?? 0 })}
                                </Badge>
                              )}
                            </div>
                            <Progress
                              aria-label={tightest.window}
                              className="h-1.5"
                              value={Math.min(100, Math.max(0, tightest.used_percent))}
                            />
                          </div>
                        )}
                        {summary?.balance?.wallet && (
                          <span className="text-muted-foreground">
                            {t('providers.balanceWallet', {
                              amount: numFmt.format(summary.balance.wallet.amount),
                              unit: summary.balance.wallet.currency,
                            })}
                          </span>
                        )}
                        {!summary?.balance?.wallet && summary?.balance?.quota && (
                          <span className="text-muted-foreground">
                            {t('providers.balanceQuota', {
                              quota: `${numFmt.format(summary.balance.quota.used)} / ${numFmt.format(summary.balance.quota.limit)} ${summary.balance.quota.unit}`,
                            })}
                          </span>
                        )}
                        {!summary?.balance?.wallet && !summary?.balance?.quota && (summary?.balance?.windows?.length ?? 0) > 0 && (
                          <span className="text-muted-foreground">
                            {summary!.balance!.windows!.map((w) => `${w.window} · ${numFmt.format(w.used)} / ${numFmt.format(w.limit)} ${w.unit}`).join(' · ')}
                          </span>
                        )}
                        {!summary?.balance?.wallet
                          && !summary?.balance?.quota
                          && !(summary?.balance?.windows?.length)
                          && summary?.balance?.spent && (
                          <span className="text-muted-foreground">
                            {t('providers.balanceSpent', {
                              amount: numFmt.format(summary.balance.spent.amount),
                              unit: summary.balance.spent.currency,
                            })}
                            {' · '}
                            {t(`providers.balancePeriod.${summary.balance.spent.period}`)}
                          </span>
                        )}
                        {summary?.balance?.error && (
                          <Badge
                            variant="destructive"
                            className="w-fit text-[10px] px-1.5 py-0"
                            title={formatCoreMsg(summary.balance.error, t)}
                          >
                            {t('providers.accountStatus.balanceReadFailed')}
                          </Badge>
                        )}
                        {!tightest
                          && !summary?.balance?.wallet
                          && !summary?.balance?.quota
                          && !(summary?.balance?.windows?.length)
                          && !summary?.balance?.spent
                          && !summary?.balance?.error && (
                          <span className="text-muted-foreground">—</span>
                        )}
                      </div>
                    </TableCell>
                    <TableCell>
                      <StatusIndicator
                        status={depleted ? 'down' : p.is_active ? 'healthy' : 'inactive'}
                        label={depleted ? t('providers.accountStatus.exhausted') : p.is_active ? t('common.active') : t('common.inactive')}
                        showLabel
                      />
                    </TableCell>
                    <TableCell className="text-xs text-muted-foreground">
                      {new Date(p.created_at).toLocaleDateString()}
                    </TableCell>
                    <TableCell>
                      <div className="flex items-center justify-end gap-1">
                        <Button
                          variant="ghost"
                          size="icon-sm"
                          onClick={() => openEditDialog(p)}
                          title={t('common.edit')}
                          aria-label={t('common.edit')}
                          disabled={!hasPermission('providers:update')}
                        >
                          <Pencil className="h-4 w-4" />
                        </Button>
                        <DropdownMenu>
                          <DropdownMenuTrigger asChild>
                            <Button
                              variant="ghost"
                              size="icon-sm"
                              title={t('providers.actions.more')}
                              aria-label={t('providers.actions.more')}
                            >
                              <MoreHorizontal className="h-4 w-4" />
                            </Button>
                          </DropdownMenuTrigger>
                          <DropdownMenuContent align="end" className="w-48">
                            <DropdownMenuItem onClick={() => setProbeProvider(p)} disabled={!p.is_active}>
                              <Activity className="mr-2 h-4 w-4" />
                              {t('providers.actions.probe')}
                            </DropdownMenuItem>
                            <DropdownMenuItem
                              onClick={() => void navigate({ to: '/gateway/models', search: { import: p.id } })}
                              disabled={!hasPermission('models:write')}
                            >
                              <Download className="mr-2 h-4 w-4" />
                              {t('providers.actions.import')}
                            </DropdownMenuItem>
                            <DropdownMenuItem
                              onClick={() => void recheckModels(p.id)}
                              disabled={!hasPermission('models:write') || rechecking === p.id}
                            >
                              <RefreshCw className={`mr-2 h-4 w-4 ${rechecking === p.id ? 'animate-spin' : ''}`} />
                              {t('providers.actions.recheck')}
                            </DropdownMenuItem>
                            <DropdownMenuSeparator />
                            <DropdownMenuItem
                              variant="destructive"
                              onClick={() => setDeleteTargetId(p.id)}
                              disabled={!hasPermission('providers:delete')}
                            >
                              <Trash2 className="mr-2 h-4 w-4" />
                              {t('common.delete')}
                            </DropdownMenuItem>
                          </DropdownMenuContent>
                        </DropdownMenu>
                      </div>
                    </TableCell>
                  </TableRow>
                  );
                })}
              </TableBody>
            </Table>
          )}
        </CardContent>
        <div data-slot="card-footer" className="border-t">
          <DataTablePagination
            total={pager.total}
            page={pager.page}
            pageSize={pager.pageSize}
            onPageChange={pager.setPage}
            onPageSizeChange={pager.setPageSize}
          />
        </div>
      </Card>

      <CreateProviderDialog
        open={createDialogOpen}
        onOpenChange={setCreateDialogOpen}
        onSuccess={invalidateProviders}
      />

      <EditProviderDialog
        open={editDialogOpen}
        onOpenChange={setEditDialogOpen}
        provider={editProvider}
        onSuccess={invalidateProviders}
      />

      <ProviderProbeDialog
        open={probeProvider !== null}
        onOpenChange={(open) => { if (!open) setProbeProvider(null); }}
        provider={probeProvider}
      />

      <ConfirmDialog
        open={deleteTargetId !== null}
        onOpenChange={(open) => { if (!open) setDeleteTargetId(null); }}
        title={t('common.delete')}
        description={t('providers.deleteConfirm')}
        variant="destructive"
        confirmLabel={t('common.delete')}
        onConfirm={() => { if (deleteTargetId) handleDelete(deleteTargetId); }}
      />
    </>
  );

  return (
    <Tabs value={tab} onValueChange={setTab} className="flex-1 min-h-0">
      <PageHeader
        title={t('providers.title')}
        description={t('providers.subtitle')}
        className="mb-2"
        actions={
          tab === 'providers' ? (
            <Button
              disabled={!hasPermission('providers:create')}
              onClick={() => setCreateDialogOpen(true)}
            >
              <Plus className="h-4 w-4" />
              {t('providers.addProvider')}
            </Button>
          ) : tab === 'proxies' && hasPermission('settings:write') ? (
            <Button onClick={() => setCreateProxyOpen(true)}>
              <Plus className="h-4 w-4" />
              {t('providers.proxies.add')}
            </Button>
          ) : undefined
        }
      />
      <TabsList>
        <TabsTrigger value="providers">{t('providers.title')}</TabsTrigger>
        <TabsTrigger value="proxies">{t('providers.outboundProxy')}</TabsTrigger>
        {hasPermission('providers:read') && !demoMode && (
          <TabsTrigger value="model-data">{t('modelData.title')}</TabsTrigger>
        )}
      </TabsList>
      <TabsContent value="model-data" className="min-h-0 overflow-auto">
        {tab === 'model-data' && hasPermission('providers:read') && !demoMode && <ModelDataPanel />}
      </TabsContent>
      <TabsContent value="providers" className="data-[state=active]:flex flex-col min-h-0">
        {providerPanel}
      </TabsContent>
      <TabsContent value="proxies" className="data-[state=active]:flex flex-col min-h-0">
        <ProviderProxies createOpen={createProxyOpen} onCreateOpenChange={setCreateProxyOpen} />
      </TabsContent>
    </Tabs>
  );
}
