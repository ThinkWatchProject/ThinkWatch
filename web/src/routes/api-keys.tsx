import { useMemo, useState } from 'react';
import { useTranslation } from 'react-i18next';
import { useQuery, useQueryClient } from '@tanstack/react-query';
import { useNavigate } from '@tanstack/react-router';
import Decimal from 'decimal.js';
import { Card, CardContent } from '@/components/ui/card';
import { Button } from '@/components/ui/button';
import { Badge } from '@/components/ui/badge';
import {
  Table,
  TableBody,
  TableCell,
  TableHead,
  TableHeader,
  TableRow,
} from '@/components/ui/table';
import { Tabs, TabsList, TabsTrigger } from '@/components/ui/tabs';
import {
  Plus,
  Ban,
  RotateCw,
  Pencil,
  KeyRound,
  AlertCircle,
  BarChart3,
  ScrollText,
  Tag,
} from 'lucide-react';
import { Alert, AlertDescription } from '@/components/ui/alert';
import { api, hasPermission } from '@/lib/api';
import { Skeleton } from '@/components/ui/skeleton';
import { toast } from 'sonner';
import { PageHeader } from '@/components/layout/page-header';
import { FilterBar, type FilterField } from '@/components/filters/filter-bar';
import { useApiKeyUsageSummary, type ApiKeyUsageSummary } from '@/hooks/use-analytics-filters';
import {
  CreateApiKeyDialog,
  EditApiKeyDialog,
  RotateApiKeyDialog,
  DeleteApiKeyDialog,
  type ApiKey,
} from './api-key-dialogs';
import { useKeyDialogCatalogs } from './api-key-catalogs';

interface PaginatedResponse<T> {
  data: T[];
  total: number;
  page: number;
  per_page: number;
}

const COMPACT_NUMBER = new Intl.NumberFormat('en', {
  notation: 'compact',
  maximumFractionDigits: 1,
});

function formatCompactCost(raw: string): string {
  const d = new Decimal(raw);
  if (d.isZero()) return '$0';
  if (d.lessThan(new Decimal('0.01'))) return `$${d.toFixed(4)}`;
  return `$${d.toFixed(2)}`;
}

function daysUntilExpiry(expiresAt: string | null): number | null {
  if (!expiresAt) return null;
  const diff = new Date(expiresAt).getTime() - Date.now();
  return diff / (1000 * 60 * 60 * 24);
}

function StatusBadge({ apiKey }: { apiKey: ApiKey }) {
  const { t } = useTranslation();

  if (apiKey.disabled_reason) {
    const labelMap: Record<string, string> = {
      expired: t('apiKeys.expired'),
      inactive: t('common.inactive'),
      rotated: t('apiKeys.rotated'),
      revoked: t('apiKeys.revoked'),
    };
    return (
      <Badge variant="destructive">
        {labelMap[apiKey.disabled_reason] ?? apiKey.disabled_reason}
      </Badge>
    );
  }

  if (!apiKey.is_active) {
    return <Badge variant="destructive">{t('apiKeys.revoked')}</Badge>;
  }

  return <Badge variant="default">{t('common.active')}</Badge>;
}

function ExpiryCell({ apiKey }: { apiKey: ApiKey }) {
  const { t } = useTranslation();
  const effectiveExpiry =
    apiKey.expires_at && apiKey.grace_period_ends_at
      ? new Date(apiKey.expires_at) < new Date(apiKey.grace_period_ends_at)
        ? apiKey.expires_at
        : apiKey.grace_period_ends_at
      : apiKey.expires_at ?? apiKey.grace_period_ends_at;

  if (!effectiveExpiry) return <span>{t('apiKeys.never')}</span>;

  const days = daysUntilExpiry(effectiveExpiry);
  const dateStr = new Date(effectiveExpiry).toLocaleDateString();
  const inGrace = !!apiKey.grace_period_ends_at && effectiveExpiry === apiKey.grace_period_ends_at;

  const graceTag = inGrace ? (
    <Badge className="bg-amber-500/15 text-amber-700 dark:text-amber-400 border-amber-500/30 text-[10px] px-1 py-0">
      {t('apiKeys.gracePeriod')}
    </Badge>
  ) : null;

  if (days !== null && days < 0) {
    return (
      <span className="flex items-center gap-1.5">
        {dateStr}
        {graceTag}
        <Badge variant="destructive" className="text-[10px] px-1 py-0">
          {t('apiKeys.expired')}
        </Badge>
      </span>
    );
  }

  if (days !== null && days < 1) {
    return (
      <span className="flex items-center gap-1.5">
        {dateStr}
        {graceTag}
        <Badge variant="destructive" className="text-[10px] px-1 py-0">
          &lt;1d
        </Badge>
      </span>
    );
  }

  if (days !== null && days < 7) {
    return (
      <span className="flex items-center gap-1.5">
        {dateStr}
        {graceTag}
        <Badge className="bg-yellow-500/15 text-yellow-700 dark:text-yellow-400 border-yellow-500/30 text-[10px] px-1 py-0">
          {Math.ceil(days)}d
        </Badge>
      </span>
    );
  }

  return (
    <span className="flex items-center gap-1.5">
      {dateStr}
      {graceTag}
    </span>
  );
}

function UsageSummaryCell({
  summary,
  loading,
  onClick,
}: {
  summary: ApiKeyUsageSummary | undefined;
  loading: boolean;
  onClick: () => void;
}) {
  const { t } = useTranslation();

  if (loading) {
    return <Skeleton className="h-4 w-28" />;
  }
  if (!summary || summary.request_count === 0) {
    return <span className="text-xs text-muted-foreground/60">—</span>;
  }

  return (
    <button
      type="button"
      onClick={onClick}
      title={t('apiKeys.viewUsage')}
      className="inline-flex items-center gap-1.5 rounded px-1.5 py-0.5 text-left font-mono text-xs tabular-nums text-foreground transition-colors hover:bg-accent hover:text-primary"
    >
      <span>{t('apiKeys.usageRequests', { count: summary.request_count })}</span>
      <span className="text-muted-foreground/50">·</span>
      <span className="text-muted-foreground">
        {COMPACT_NUMBER.format(summary.total_tokens)} tok
      </span>
      <span className="text-muted-foreground/50">·</span>
      <span className="font-medium">{formatCompactCost(summary.total_cost)}</span>
    </button>
  );
}

export function ApiKeysPage() {
  const { t } = useTranslation();
  const navigate = useNavigate();
  const queryClient = useQueryClient();
  const [tab, setTab] = useState('active');
  const [search, setSearch] = useState('');
  const [costCenterFilter, setCostCenterFilter] = useState('');

  const canViewUsage =
    hasPermission('analytics:read_own') ||
    hasPermission('analytics:read_team') ||
    hasPermission('analytics:read_all');
  const canViewLogs = hasPermission('logs:read_all');

  const [createDialogOpen, setCreateDialogOpen] = useState(false);
  const [editDialogOpen, setEditDialogOpen] = useState(false);
  const [editingKey, setEditingKey] = useState<ApiKey | null>(null);
  const [rotateDialogOpen, setRotateDialogOpen] = useState(false);
  const [rotatingKey, setRotatingKey] = useState<ApiKey | null>(null);
  const [revokeTargetId, setRevokeTargetId] = useState<string | null>(null);

  const liveKeysQuery = useQuery({
    queryKey: ['keys'],
    queryFn: ({ signal }) => api<PaginatedResponse<ApiKey>>('/api/keys', { signal }),
  });
  const archivedKeysQuery = useQuery({
    queryKey: ['keys', { archived: true }],
    queryFn: ({ signal }) =>
      api<PaginatedResponse<ApiKey>>('/api/keys?archived=true', { signal }),
    enabled: tab === 'inactive',
  });
  const { summaryByKeyId, isLoading: usageSummaryLoading } = useApiKeyUsageSummary(
    '30d',
    canViewUsage,
  );

  const keys = useMemo(() => {
    const live = liveKeysQuery.data?.data ?? [];
    if (tab !== 'inactive') return live;
    const byId = new Map<string, ApiKey>();
    for (const k of live) byId.set(k.id, k);
    for (const k of archivedKeysQuery.data?.data ?? []) byId.set(k.id, k);
    return [...byId.values()];
  }, [liveKeysQuery.data, archivedKeysQuery.data, tab]);
  const loading = liveKeysQuery.isPending || (tab === 'inactive' && archivedKeysQuery.isPending);
  const error =
    (liveKeysQuery.error ?? (tab === 'inactive' ? archivedKeysQuery.error : null))?.message ?? '';

  const { modelsByProvider, mcpToolsByServer, costCenterOptions, handleCostCenterAdded } =
    useKeyDialogCatalogs(true);

  const filterFields = useMemo<FilterField[]>(
    () => [
      {
        key: 'cost_center',
        label: t('apiKeys.costCenter'),
        icon: <Tag className="h-3.5 w-3.5" />,
        value: costCenterFilter,
        onChange: setCostCenterFilter,
        options: costCenterOptions.map((cc) => ({ value: cc, label: cc })),
      },
    ],
    [costCenterFilter, costCenterOptions, t],
  );

  const filteredKeys = useMemo(() => {
    const tabFiltered =
      tab === 'expiring'
        ? keys.filter((k) => {
            if (!k.is_active || !k.expires_at) return false;
            const days = daysUntilExpiry(k.expires_at);
            return days !== null && days >= 0 && days < 7;
          })
        : tab === 'inactive'
          ? keys.filter((k) => !k.is_active || !!k.disabled_reason)
          : keys.filter((k) => k.is_active && !k.disabled_reason);

    const q = search.trim().toLowerCase();
    return tabFiltered.filter((k) => {
      if (costCenterFilter && k.cost_center !== costCenterFilter) return false;
      if (!q) return true;
      return (
        k.name.toLowerCase().includes(q) ||
        k.key_prefix.toLowerCase().includes(q) ||
        (k.cost_center ?? '').toLowerCase().includes(q)
      );
    });
  }, [keys, tab, search, costCenterFilter]);

  const openEditDialog = (k: ApiKey) => {
    setEditingKey(k);
    setEditDialogOpen(true);
  };

  const openRotateDialog = (k: ApiKey) => {
    setRotatingKey(k);
    setRotateDialogOpen(true);
  };

  const invalidateKeys = () => queryClient.invalidateQueries({ queryKey: ['keys'] });

  const handleRevokeSuccess = () => {
    setRevokeTargetId(null);
    toast.success(t('common.deleteSuccess'));
    void invalidateKeys();
  };

  return (
    <div className="flex flex-col flex-1 min-h-0">
      <PageHeader
        title={t('apiKeys.title')}
        description={t('apiKeys.subtitle')}
        className="mb-4"
        actions={
          hasPermission('api_keys:create') ? (
            <Button onClick={() => setCreateDialogOpen(true)}>
              <Plus className="h-4 w-4" />
              {t('apiKeys.createKey')}
            </Button>
          ) : undefined
        }
      />

      {error && (
        <Alert variant="destructive" className="mb-4">
          <AlertCircle className="h-4 w-4" />
          <AlertDescription>{error}</AlertDescription>
        </Alert>
      )}

      <CreateApiKeyDialog
        open={createDialogOpen}
        onOpenChange={setCreateDialogOpen}
        onSuccess={invalidateKeys}
        modelsByProvider={modelsByProvider}
        mcpToolsByServer={mcpToolsByServer}
        costCenterOptions={costCenterOptions}
        onCostCenterAdded={handleCostCenterAdded}
      />

      <EditApiKeyDialog
        open={editDialogOpen}
        onOpenChange={setEditDialogOpen}
        onSuccess={invalidateKeys}
        apiKey={editingKey}
        modelsByProvider={modelsByProvider}
        mcpToolsByServer={mcpToolsByServer}
        costCenterOptions={costCenterOptions}
        onCostCenterAdded={handleCostCenterAdded}
      />

      <RotateApiKeyDialog
        open={rotateDialogOpen}
        onOpenChange={setRotateDialogOpen}
        onSuccess={invalidateKeys}
        apiKey={rotatingKey}
      />

      <DeleteApiKeyDialog
        open={revokeTargetId !== null}
        onOpenChange={(open) => {
          if (!open) setRevokeTargetId(null);
        }}
        onSuccess={handleRevokeSuccess}
        keyId={revokeTargetId}
      />

      <div className="mb-4 flex flex-wrap items-center justify-between gap-2">
        <Tabs value={tab} onValueChange={setTab}>
          <TabsList>
            <TabsTrigger value="active">{t('common.active')}</TabsTrigger>
            <TabsTrigger value="expiring">{t('apiKeys.expiringSoon')}</TabsTrigger>
            <TabsTrigger value="inactive">{t('apiKeys.inactiveTab')}</TabsTrigger>
          </TabsList>
        </Tabs>

        {keys.length > 0 && (
          <FilterBar
            search={{
              value: search,
              onChange: setSearch,
              placeholder: t('apiKeys.searchPlaceholder'),
              className: 'w-52 sm:w-56',
            }}
            fields={filterFields}
          />
        )}
      </div>

      <Card className="flex flex-col min-h-0 flex-1 py-0 gap-0">
        <CardContent className="p-0 overflow-auto flex-1 [&>[data-slot=table-container]]:overflow-visible">
          {loading ? (
            <div className="space-y-3 p-4">
              {[...Array(3)].map((_, i) => (
                <div key={i} className="flex items-center gap-4">
                  <Skeleton className="h-4 w-28" />
                  <Skeleton className="h-4 w-20 font-mono" />
                  <Skeleton className="h-4 w-16" />
                  <Skeleton className="h-4 w-12" />
                  <Skeleton className="h-4 w-20" />
                  <Skeleton className="h-5 w-14 rounded-full" />
                  <Skeleton className="h-4 w-20" />
                </div>
              ))}
            </div>
          ) : filteredKeys.length === 0 ? (
            <div className="flex h-full flex-col items-center justify-center text-center">
              <KeyRound className="h-10 w-10 text-muted-foreground mb-3" />
              <p className="text-sm text-muted-foreground">
                {keys.length === 0 ? t('apiKeys.noKeys') : t('common.noData')}
              </p>
              {keys.length === 0 && (
                <>
                  <p className="text-xs text-muted-foreground mt-1">{t('apiKeys.noKeysHint')}</p>
                  {hasPermission('api_keys:create') && (
                    <Button
                      onClick={() => setCreateDialogOpen(true)}
                      size="sm"
                      className="mt-4"
                    >
                      <Plus className="h-4 w-4" />
                      {t('apiKeys.createKey')}
                    </Button>
                  )}
                </>
              )}
            </div>
          ) : (
            <Table>
              <TableHeader className="sticky top-0 z-10 bg-card [&_tr]:border-b shadow-[inset_0_-1px_0_var(--border)]">
                <TableRow>
                  <TableHead>{t('common.name')}</TableHead>
                  <TableHead>{t('apiKeys.keyPrefix')}</TableHead>
                  <TableHead className="hidden md:table-cell">{t('apiKeys.surfaces')}</TableHead>
                  <TableHead className="hidden lg:table-cell">{t('apiKeys.expires')}</TableHead>
                  <TableHead>{t('common.status')}</TableHead>
                  {canViewUsage && (
                    <TableHead className="hidden xl:table-cell">
                      {t('apiKeys.usage30d')}
                    </TableHead>
                  )}
                  <TableHead className="hidden lg:table-cell">{t('common.createdAt')}</TableHead>
                  <TableHead className="w-40" />
                </TableRow>
              </TableHeader>
              <TableBody>
                {filteredKeys.map((k) => {
                  const summary =
                    (k.lineage_id ? summaryByKeyId.get(k.lineage_id) : undefined) ??
                    summaryByKeyId.get(k.id);
                  return (
                    <TableRow key={k.id}>
                      <TableCell className="font-medium">{k.name}</TableCell>
                      <TableCell>
                        <code className="rounded bg-muted px-1.5 py-0.5 text-xs">
                          {k.key_prefix}
                        </code>
                      </TableCell>
                      <TableCell className="hidden md:table-cell">
                        <div className="flex flex-wrap gap-1">
                          {(k.surfaces ?? []).map((s) => (
                            <Badge key={s} variant="outline" className="text-[10px]">
                              {t(`apiKeys.surfaceShort_${s}` as const)}
                            </Badge>
                          ))}
                        </div>
                      </TableCell>
                      <TableCell className="hidden lg:table-cell text-xs text-muted-foreground">
                        <ExpiryCell apiKey={k} />
                      </TableCell>
                      <TableCell>
                        <StatusBadge apiKey={k} />
                      </TableCell>
                      {canViewUsage && (
                        <TableCell className="hidden xl:table-cell">
                          <UsageSummaryCell
                            summary={summary}
                            loading={usageSummaryLoading}
                            onClick={() =>
                              void navigate({
                                to: '/analytics/usage',
                                search: { api_key_id: k.id },
                              })
                            }
                          />
                        </TableCell>
                      )}
                      <TableCell className="hidden lg:table-cell text-xs text-muted-foreground">
                        {new Date(k.created_at).toLocaleDateString()}
                      </TableCell>
                      <TableCell>
                        <div className="flex items-center gap-1">
                          {canViewUsage && (
                            <Button
                              variant="ghost"
                              size="icon-sm"
                              onClick={() =>
                                void navigate({
                                  to: '/analytics/usage',
                                  search: { api_key_id: k.id },
                                })
                              }
                              title={t('apiKeys.viewUsage')}
                              aria-label={t('apiKeys.viewUsage')}
                            >
                              <BarChart3 className="h-4 w-4" />
                            </Button>
                          )}
                          {canViewLogs && (
                            <Button
                              variant="ghost"
                              size="icon-sm"
                              onClick={() =>
                                void navigate({
                                  to: '/logs',
                                  search: { category: 'gateway', q: `api_key_id:${k.id}` },
                                })
                              }
                              title={t('apiKeys.viewLogs')}
                              aria-label={t('apiKeys.viewLogs')}
                            >
                              <ScrollText className="h-4 w-4" />
                            </Button>
                          )}
                          <Button
                            variant="ghost"
                            size="icon-sm"
                            onClick={() => openEditDialog(k)}
                            title={t('common.edit')}
                            aria-label={t('common.edit')}
                          >
                            <Pencil className="h-4 w-4" />
                          </Button>
                          {k.is_active && k.disabled_reason !== 'rotated' && (
                            <Button
                              variant="ghost"
                              size="icon-sm"
                              onClick={() => openRotateDialog(k)}
                              title={t('apiKeys.rotate')}
                              aria-label={t('apiKeys.rotate')}
                            >
                              <RotateCw className="h-4 w-4" />
                            </Button>
                          )}
                          {k.is_active && (
                            <Button
                              variant="ghost"
                              size="icon-sm"
                              onClick={() => setRevokeTargetId(k.id)}
                              title={t('common.revoke')}
                              aria-label={t('common.revoke')}
                            >
                              <Ban className="h-4 w-4" />
                            </Button>
                          )}
                        </div>
                      </TableCell>
                    </TableRow>
                  );
                })}
              </TableBody>
            </Table>
          )}
        </CardContent>
      </Card>
    </div>
  );
}
