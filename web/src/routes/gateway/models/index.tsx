import { useEffect, useMemo, useState } from 'react';
import { useTranslation } from 'react-i18next';
import { keepPreviousData, skipToken, useQuery, useQueryClient } from '@tanstack/react-query';
import i18n from '@/i18n';
import { useResetOnChange } from '@/hooks/use-reset-on-change';
import { useSearch, useNavigate } from '@tanstack/react-router';
import { Card, CardContent } from '@/components/ui/card';
import { Button } from '@/components/ui/button';
import { Checkbox } from '@/components/ui/checkbox';
import {
  Table,
  TableBody,
  TableHead,
  TableHeader,
  TableRow,
} from '@/components/ui/table';
import {
  AlertCircle,
  Brain,
  ChevronRight,
  CircleDot,
  Compass,
  FlaskConical,
  Layers,
  Plus,
  Settings2,
  Tag,
  Trash2,
} from 'lucide-react';
import { Tabs, TabsContent, TabsList, TabsTrigger } from '@/components/ui/tabs';
import { Alert, AlertDescription } from '@/components/ui/alert';
import { Badge } from '@/components/ui/badge';
import { Skeleton } from '@/components/ui/skeleton';
import { ConfirmDialog } from '@/components/confirm-dialog';
import { DataTablePagination } from '@/components/data-table-pagination';
import { PageHeader } from '@/components/layout/page-header';
import { FilterBar, type FilterField } from '@/components/filters/filter-bar';
import { api, apiDelete, apiPatch, apiPost, hasPermission } from '@/lib/api';
import { fetchAllPaginated } from '@/lib/paginated-fetch';
import { cn } from '@/lib/utils';
import { toast } from 'sonner';
import {
  AFFINITY_MODES,
  AUTO_TARGETS,
  ROUTING_STRATEGIES,
  type AffinityMode,
  type BreakerState,
  type ModelRow,
  type ModelStatus,
  type PlatformPricing,
  type RouteHealth,
  type RouteHealthEntry,
  type RouteHistoryBucket,
  type RouteHistoryResponse,
  type RouteRow,
  type RoutingStrategy,
} from './types';
import { ModelRowCell } from './ModelRowCell';
import { AliasRowCell } from './AliasRowCell';
import { AliasEditorDialog, type AliasDialogMode } from './AliasEditorDialog';
import { BatchImportDialog } from './BatchImportDialog';
import { ModelDetailSheet } from './ModelDetailSheet';
import { ModelEditorDialog } from './ModelEditorDialog';
import { RouteEditorDialog } from './RouteEditorDialog';
import { RoutingRulesPanel } from './RoutingRulesPanel';
import { RoutingDryRunDialog } from './RoutingDryRunDialog';
import { WebToolsPanel } from './WebToolsPanel';
import {
  aliasesReferencingModel,
  DISCOVERY_QUERY_KEY,
  fetchModelDiscovery,
  findOrphanProfiles,
  saveModelDiscovery,
  summarizeModelSpec,
  withDeletedAlias,
  withUpdatedRouteProfile,
  type ModelDiscoveryConfig,
  type OrphanProfileEntry,
} from './discovery';
import { getSettingValue, type SettingEntry } from '@/routes/admin/settings/types';
// Re-export the constants/types that other routes import from
// `'./models'` (e.g. RoutingModeSection consumes AUTO_TARGETS +
// RoutingStrategy). They live in `./models/types` now, but the
// public surface stays here so call sites don't have to update.
export {
  AFFINITY_MODES,
  AUTO_TARGETS,
  ROUTING_STRATEGIES,
};
export type {
  AffinityMode,
  BreakerState,
  ModelRow,
  RouteHealth,
  RouteHealthEntry,
  RouteHistoryBucket,
  RouteHistoryResponse,
  RoutingStrategy,
};

// `Provider` reused from provider-types so models.tsx and providers.tsx
// can't drift apart. We previously declared a narrow local interface
// with only id/name/display_name/provider_type which silently ignored
// later additions to the canonical shape (e.g. region, config_json).
import type { Provider } from '../provider-types';

const NO_MODELS: ModelRow[] = [];
const NO_PROVIDERS: Provider[] = [];
const NO_ROUTE_HEALTH: Record<string, RouteHealthEntry> = {};
const NO_DISCOVERY: ModelDiscoveryConfig = {};
const NO_ROUTES: RouteRow[] = [];

type CatalogKindFilter = '' | 'model' | 'alias';
type ModelsPageTab = 'models' | 'rules' | 'web-tools';

const routesKey = (modelId: string) => ['admin', 'models', modelId, 'routes'];

function healthByRoute(list: RouteHealthEntry[]): Record<string, RouteHealthEntry> {
  const m: Record<string, RouteHealthEntry> = {};
  for (const e of list) m[e.route_id] = e;
  return m;
}

// 读取全局默认路由策略（GET /api/admin/settings 按分类返回 Record<string, SettingEntry[]>）
function defaultRoutingStrategy(
  data: Record<string, SettingEntry[]>,
): RoutingStrategy | undefined {
  const v = getSettingValue(data, 'gateway', 'default_routing_strategy');
  if (
    typeof v === 'string' &&
    ['weighted', 'latency', 'health', 'latency_health'].includes(v)
  ) {
    return v as RoutingStrategy;
  }
  return undefined;
}

/* ---------- component ---------- */

export function ModelsPage() {
  const { t } = useTranslation();
  // Reads `?import=<providerId>` to auto-open the batch import dialog
  // on this provider — sent by the "Import Models" shortcut on the
  // Providers page. Typed via the route's `validateSearch`.
  const routeSearch = useSearch({ from: '/gateway/models' });
  const navigate = useNavigate();

  const queryClient = useQueryClient();

  // Model list state
  const [search, setSearch] = useState('');
  const [debouncedSearch, setDebouncedSearch] = useState('');
  const [statusFilter, setStatusFilter] = useState<'' | ModelStatus>('');
  const [kindFilter, setKindFilter] = useState<CatalogKindFilter>('');
  const [page, setPage] = useState(1);
  const [pageSize, setPageSize] = useState(50);
  const modelsQuery = useQuery({
    queryKey: [
      'admin',
      'models',
      { page, page_size: pageSize, q: debouncedSearch, status: statusFilter },
    ],
    queryFn: ({ signal }) => {
      const params = new URLSearchParams({ page: String(page), page_size: String(pageSize) });
      if (debouncedSearch) params.set('q', debouncedSearch);
      if (statusFilter) params.set('status', statusFilter);
      return api<{ items: ModelRow[]; total: number }>(`/api/admin/models?${params}`, {
        signal,
      });
    },
    // Keep the total — and so the pager and the cleanup count — steady
    // while another page loads. The rows still give way to the skeleton;
    // see `loading`.
    placeholderData: keepPreviousData,
  });
  const models = modelsQuery.data?.items ?? NO_MODELS;
  const totalModels = modelsQuery.data?.total ?? 0;
  const loading = modelsQuery.isPending || modelsQuery.isPlaceholderData;
  const error = modelsQuery.error?.message ?? '';
  /// Refetch the page on screen. Other cached pages are already stale
  /// and refetch when they are next shown.
  const invalidateModels = () =>
    queryClient.invalidateQueries({
      queryKey: [
        'admin',
        'models',
        { page, page_size: pageSize, q: debouncedSearch, status: statusFilter },
      ],
      exact: true,
    });

  // Providers — static lookup for the route editor + batch import.
  // Non-critical: the routes list still works without the lookup.
  const providersQuery = useQuery({
    queryKey: ['admin', 'providers'],
    queryFn: ({ signal }) => api<Provider[]>('/api/admin/providers', { signal }),
  });
  const providers = providersQuery.data ?? NO_PROVIDERS;

  // Platform baseline pricing — powers the "estimated cost" preview
  // shown inline under the weight fields. Non-critical — the cost
  // preview just won't render without it.
  const pricingQuery = useQuery({
    queryKey: ['admin', 'platform-pricing'],
    queryFn: ({ signal }) => api<PlatformPricing>('/api/admin/platform-pricing', { signal }),
  });
  const pricing = pricingQuery.data ?? null;

  // Delete-all-unrouted confirmation
  const [cleanupOpen, setCleanupOpen] = useState(false);
  const [cleanupRunning, setCleanupRunning] = useState(false);

  // Multi-select state for the bulk-delete action.
  // Stores model `id` (UUID), not `model_id`, since the bulk-delete
  // endpoint takes UUIDs to match the existing single-delete contract.
  const [selectedIds, setSelectedIds] = useState<Set<string>>(new Set());
  const [bulkDeleteOpen, setBulkDeleteOpen] = useState(false);
  const [bulkDeleting, setBulkDeleting] = useState(false);
  const [activeTab, setActiveTab] = useState<ModelsPageTab>('models');
  const [createRuleOpen, setCreateRuleOpen] = useState(false);
  const [dryRunOpen, setDryRunOpen] = useState(false);
  const [aliasDialog, setAliasDialog] = useState<AliasDialogMode | null>(null);
  const [deleteAliasName, setDeleteAliasName] = useState<string | null>(null);
  const [orphansExpanded, setOrphansExpanded] = useState(false);
  const [removingOrphanKey, setRemovingOrphanKey] = useState<string | null>(null);
  const [webConfigOpen, setWebConfigOpen] = useState(false);
  const [webTestOpen, setWebTestOpen] = useState(false);

  // 模型发现配置（别名 + 上游路由能力覆盖），通过 models:read / models:write 专用端点读写。
  const discoveryQuery = useQuery({
    queryKey: DISCOVERY_QUERY_KEY,
    queryFn: ({ signal }) => fetchModelDiscovery(signal),
    enabled: hasPermission('models:read'),
  });
  const discovery = discoveryQuery.data ?? NO_DISCOVERY;
  const handleDiscoverySaved = async (next: ModelDiscoveryConfig) => {
    queryClient.setQueryData(DISCOVERY_QUERY_KEY, next);
  };

  // Global default routing strategy. Falls back to `latency_health` when caller
  // lacks settings:read or the endpoint is unavailable.
  const settingsQuery = useQuery({
    queryKey: ['admin', 'settings'],
    enabled: hasPermission('settings:read'),
    queryFn: ({ signal }) =>
      api<Record<string, SettingEntry[]>>('/api/admin/settings', {
        signal,
      }),
    select: defaultRoutingStrategy,
  });
  const globalStrategy: RoutingStrategy = settingsQuery.data ?? 'latency_health';

  // Detail drawer: which model_id is open, and its lazily-loaded routes.
  const [detailModelId, setDetailModelId] = useState<string | null>(null);
  const routesQuery = useQuery({
    queryKey: ['admin', 'models', detailModelId, 'routes'],
    queryFn: detailModelId
      ? ({ signal }) =>
          api<RouteRow[]>(`/api/admin/models/${encodeURIComponent(detailModelId)}/routes`, {
            signal,
          }).catch((err: unknown) => {
            if (!signal.aborted) {
              toast.error(err instanceof Error ? err.message : i18n.t('common.error'));
            }
            throw err;
          })
      : skipToken,
  });
  const invalidateRoutes = async (modelId: string): Promise<void> => {
    await Promise.all([
      queryClient.invalidateQueries({ queryKey: routesKey(modelId) }),
      queryClient.invalidateQueries({ queryKey: ['admin', 'model-routes', 'all'] }),
    ]);
  };
  /// Per-route live health (state + EWMA latency), keyed by route_id.
  /// Only fetched while the detail drawer is open, and polled on a 5s
  /// cadence so the badge / latency column reflects what the breaker is
  /// actually using to make selection decisions: the tracker is the same
  /// Redis-backed view the breaker reads at selection time. Silent on
  /// failure — health is observability only.
  const routeHealthQuery = useQuery({
    queryKey: ['admin', 'models', detailModelId, 'route-health'],
    queryFn: detailModelId
      ? ({ signal }) =>
          api<RouteHealthEntry[]>(
            `/api/admin/models/${encodeURIComponent(detailModelId)}/route-health`,
            { signal },
          )
      : skipToken,
    select: healthByRoute,
    refetchInterval: 5000,
  });
  const routeHealth = routeHealthQuery.data ?? NO_ROUTE_HEALTH;

  // Model create/edit
  // Model edit/create — ModelEditorDialog owns form state + saving;
  // here we just track which mode it's in.
  const [modelEditor, setModelEditor] = useState<{ open: boolean; model: ModelRow | null }>({
    open: false,
    model: null,
  });
  const [deleteModel, setDeleteModel] = useState<ModelRow | null>(null);

  // Route create (one-off via "+ Add Provider") / edit — RouteEditorDialog
  // owns form state + remote-model fetch cache; we just pin which
  // route or target model the dialog is keyed to.
  const [routeEditor, setRouteEditor] = useState<{
    open: boolean;
    route: RouteRow | null;
    targetModel: ModelRow | null;
  }>({ open: false, route: null, targetModel: null });
  const [deleteRoute, setDeleteRoute] = useState<RouteRow | null>(null);

  // 仅当存在别名、存在能力覆盖或打开路由编辑器时拉取全量路由，用于：
  // 1) 准确计算别名跨分页目标的活跃状态与提供商；
  // 2) 提示同上游模型覆盖的跨模型共享；
  // 3) 发现未关联任何现有路由的历史孤儿能力覆盖。
  const hasDiscoveryEntries =
    Object.keys(discovery.aliases ?? {}).length > 0 ||
    Object.keys(discovery.profiles ?? {}).length > 0;
  const allRoutesQuery = useQuery({
    queryKey: ['admin', 'model-routes', 'all'],
    enabled: hasPermission('models:read') && (hasDiscoveryEntries || routeEditor.open),
    queryFn: () => fetchAllPaginated<RouteRow>('/api/admin/model-routes', 200, 'items'),
  });
  const allRoutes = allRoutesQuery.data ?? NO_ROUTES;

  // Batch import — BatchImportDialog owns its 2-step flow. We track
  // just open/initial-provider here so deeplink `?import=<pid>` can
  // pre-select.
  const [batchImport, setBatchImport] = useState<{
    open: boolean;
    initialProviderId: string | null;
  }>({ open: false, initialProviderId: null });

  // Deeplink handler: when landed with `?import=<providerId>` and the
  // provider list has finished loading, auto-open the batch dialog
  // pre-selected. Strip the param after firing so reopening the
  // dialog manually doesn't get re-triggered by a refresh.
  //
  // Opening the dialog follows from the URL and the provider list, so it
  // happens during render; only stripping the param is an effect. The
  // tracker starts empty rather than at the first value, because the
  // provider list can already be cached on the very first render.
  const importProviderId =
    routeSearch.import && providers.some((p) => p.id === routeSearch.import)
      ? routeSearch.import
      : null;
  const [seenImportProviderId, setSeenImportProviderId] = useState<string | null>(null);
  if (importProviderId !== seenImportProviderId) {
    setSeenImportProviderId(importProviderId);
    if (importProviderId) setBatchImport({ open: true, initialProviderId: importProviderId });
  }
  useEffect(() => {
    if (!importProviderId) return;
    void navigate({
      to: '/gateway/models',
      search: { import: undefined },
      replace: true,
    });
  }, [importProviderId, navigate]);

  useEffect(() => {
    const h = setTimeout(() => setDebouncedSearch(search.trim()), 250);
    return () => clearTimeout(h);
  }, [search]);

  useResetOnChange(debouncedSearch, () => setPage(1));

  // Drop selection whenever the visible page changes — selected IDs
  // could otherwise persist across pages where the user can no longer
  // see what they're about to delete.
  useResetOnChange(
    `${page}\u0000${pageSize}\u0000${debouncedSearch}\u0000${statusFilter}`,
    () => setSelectedIds(new Set()),
  );


  /* ---------- detail drawer ---------- */

  const openDetail = (modelId: string) => setDetailModelId(modelId);

  /* ---------- model CRUD ---------- */

  const openCreateModel = () => setModelEditor({ open: true, model: null });
  const openEditModel = (m: ModelRow) => setModelEditor({ open: true, model: m });

  const confirmCleanup = async () => {
    setCleanupRunning(true);
    try {
      const res = await apiDelete<{ deleted: number }>('/api/admin/models/unrouted');
      toast.success(t('models.cleanupDone', { count: res.deleted }));
      setCleanupOpen(false);
      await invalidateModels();
    } catch (err) {
      toast.error(err instanceof Error ? err.message : t('common.error'));
    } finally {
      setCleanupRunning(false);
    }
  };

  const bulkSetEnabled = async (enabled: boolean) => {
    if (selectedIds.size === 0) return;
    try {
      const res = await apiPost<{ updated: number }>(
        '/api/admin/models/bulk-set-enabled',
        { ids: Array.from(selectedIds), enabled },
      );
      toast.success(
        enabled
          ? t('models.batchEnabled', { count: res.updated })
          : t('models.batchDisabled', { count: res.updated }),
      );
      setSelectedIds(new Set());
      await invalidateModels();
    } catch (err) {
      toast.error(err instanceof Error ? err.message : t('common.error'));
    }
  };

  const confirmBulkDelete = async () => {
    if (selectedIds.size === 0) return;
    setBulkDeleting(true);
    try {
      const res = await apiPost<{ deleted: number }>('/api/admin/models/bulk-delete', {
        ids: Array.from(selectedIds),
      });
      toast.success(t('models.bulkDeleted', { count: res.deleted }));
      setSelectedIds(new Set());
      setBulkDeleteOpen(false);
      await invalidateModels();
    } catch (err) {
      toast.error(err instanceof Error ? err.message : t('common.error'));
    } finally {
      setBulkDeleting(false);
    }
  };

  const confirmDeleteModel = async () => {
    if (!deleteModel) return;
    try {
      await apiDelete(`/api/admin/models/${deleteModel.id}`);
      toast.success(t('models.toast.deleted'));
      setDeleteModel(null);
      setDetailModelId(null);
      await invalidateModels();
      await queryClient.invalidateQueries({ queryKey: ['admin', 'model-routes', 'all'] });
    } catch (err) {
      toast.error(err instanceof Error ? err.message : t('common.error'));
    }
  };

  const confirmDeleteAlias = async () => {
    if (!deleteAliasName) return;
    try {
      const next = withDeletedAlias(discovery, deleteAliasName);
      const saved = await saveModelDiscovery(next, discovery);
      toast.success(t('models.aliases.deletedToast', { alias: deleteAliasName }));
      setDeleteAliasName(null);
      await handleDiscoverySaved(saved);
    } catch (err) {
      toast.error(err instanceof Error ? err.message : t('common.error'));
    }
  };

  const removeOrphanProfile = async (entry: OrphanProfileEntry) => {
    const key = `${entry.providerId}\u0000${entry.upstreamModel}`;
    setRemovingOrphanKey(key);
    try {
      const next = withUpdatedRouteProfile(discovery, entry.providerId, entry.upstreamModel, null);
      const saved = await saveModelDiscovery(next, discovery);
      toast.success(t('models.capability.orphanRemoved'));
      await handleDiscoverySaved(saved);
    } catch (err) {
      toast.error(err instanceof Error ? err.message : t('common.error'));
    } finally {
      setRemovingOrphanKey(null);
    }
  };

  /* ---------- route CRUD ---------- */

  const openAddRoute = (model: ModelRow) =>
    setRouteEditor({ open: true, route: null, targetModel: model });
  const openEditRoute = (route: RouteRow) =>
    setRouteEditor({ open: true, route, targetModel: null });

  /// Flip every route on a model on/off in one shot. Post-batch-import
  /// users land with a pile of `enabled = false` routes; this is how
  /// they go live without clicking each switch individually.
  const setAllRoutesEnabled = async (modelId: string, enabled: boolean) => {
    const list = queryClient.getQueryData<RouteRow[]>(routesKey(modelId));
    if (!list || list.length === 0) return;
    const ids = list
      .filter((r) => r.enabled !== enabled)
      .map((r) => r.id);
    if (ids.length === 0) return;
    try {
      await apiPost('/api/admin/model-routes/batch-update', { ids, enabled });
      toast.success(
        enabled
          ? t('models.batchEnabled', { count: ids.length })
          : t('models.batchDisabled', { count: ids.length }),
      );
      await invalidateRoutes(modelId);
      await invalidateModels();
    } catch (err) {
      toast.error(err instanceof Error ? err.message : t('common.error'));
    }
  };

  /// Persist the model's routing-strategy override. `null` clears the
  /// override (model falls back to global default).
  const updateModelStrategy = async (modelId: string, strategy: RoutingStrategy | null) => {
    const m = models.find((x) => x.model_id === modelId);
    if (!m) return;
    try {
      await apiPatch(`/api/admin/models/${m.id}`, { routing_strategy: strategy });
      // Refresh the model row so the cached `routing_strategy` field
      // reflects the new value next time the drawer opens.
      await invalidateModels();
    } catch (err) {
      toast.error(err instanceof Error ? err.message : t('common.error'));
    }
  };

  /// Batch-update many route weights in one transaction. Used by the
  /// TrafficBar drag handle on release and the "even split" reset.
  ///
  /// Optimistic — we update `routesByModel` immediately so the UI
  /// reflects the dropped position with zero round-trip flicker, then
  /// fire the PATCH. Refetch only on failure to roll back to the
  /// authoritative state (rare; toast tells the admin what happened).
  const batchUpdateWeights = async (
    modelId: string,
    updates: { id: string; weight: number }[],
  ) => {
    if (updates.length === 0) return;
    // Cancel any refetch in flight first, so it can't land after the
    // optimistic write and put the old weights back.
    void queryClient.cancelQueries({ queryKey: routesKey(modelId) });
    const byId = new Map(updates.map((u) => [u.id, u.weight]));
    queryClient.setQueryData<RouteRow[]>(routesKey(modelId), (list) =>
      list?.map((r) => (byId.has(r.id) ? { ...r, weight: byId.get(r.id)! } : r)),
    );
    try {
      await apiPatch('/api/admin/model-routes/batch-weights', { updates });
    } catch (err) {
      toast.error(err instanceof Error ? err.message : t('common.error'));
      void invalidateRoutes(modelId);
    }
  };


  const confirmDeleteRoute = async () => {
    if (!deleteRoute) return;
    try {
      await apiDelete(`/api/admin/model-routes/${deleteRoute.id}`);
      toast.success(t('models.routeDeleted'));
      const modelId = deleteRoute.model_id;
      setDeleteRoute(null);
      await invalidateRoutes(modelId);
    } catch (err) {
      toast.error(err instanceof Error ? err.message : t('common.error'));
    }
  };

  /* ---------- helpers ---------- */

  const providerLabel = (id: string): string => {
    const p = providers.find((p) => p.id === id);
    return p?.display_name || p?.name || id;
  };

  // Tri-state for the header checkbox: every visible row picked = `true`,
  // some picked = `'indeterminate'`, none picked = `false`.
  const allSelected = models.length > 0 && models.every((m) => selectedIds.has(m.id));
  const someSelected = !allSelected && models.some((m) => selectedIds.has(m.id));
  const headerCheckState: boolean | 'indeterminate' = allSelected
    ? true
    : someSelected
      ? 'indeterminate'
      : false;

  const toggleSelectAll = () => {
    setSelectedIds((prev) => {
      const next = new Set(prev);
      if (allSelected) for (const m of models) next.delete(m.id);
      else for (const m of models) next.add(m.id);
      return next;
    });
  };

  const toggleSelect = (id: string) => {
    setSelectedIds((prev) => {
      const next = new Set(prev);
      if (next.has(id)) next.delete(id);
      else next.add(id);
      return next;
    });
  };

  const catalogFilterFields = useMemo<FilterField[]>(
    () => [
      {
        key: 'kind',
        label: t('models.filterKind'),
        icon: <Layers className="h-3.5 w-3.5" />,
        value: kindFilter,
        onChange: (val) => {
          setKindFilter(val as CatalogKindFilter);
          setPage(1);
        },
        options: [
          { value: 'model', label: t('models.kind.model') },
          { value: 'alias', label: t('models.kind.alias') },
        ],
      },
      {
        key: 'status',
        label: t('models.filterStatus'),
        icon: <CircleDot className="h-3.5 w-3.5" />,
        value: statusFilter,
        onChange: (val) => {
          setStatusFilter(val as '' | ModelStatus);
          setPage(1);
        },
        options: [
          { value: 'active', label: t('models.status.active') },
          { value: 'disabled', label: t('models.status.disabled') },
          { value: 'unrouted', label: t('models.status.unrouted') },
        ],
      },
    ],
    [kindFilter, statusFilter, t],
  );

  // 为每个别名汇总真实目标路由状态与去重提供商名称。
  const aliasEntries = useMemo(() => {
    const aliasesMap = discovery.aliases ?? {};
    const activeRoutesByModel = new Map<string, Set<string>>();
    for (const r of allRoutes) {
      if (!r.enabled) continue;
      let set = activeRoutesByModel.get(r.model_id);
      if (!set) {
        set = new Set();
        activeRoutesByModel.set(r.model_id, set);
      }
      set.add(r.provider_id);
    }
    const modelById = new Map(models.map((m) => [m.model_id, m]));
    const q = debouncedSearch.toLowerCase();

    return Object.entries(aliasesMap)
      .sort(([a], [b]) => a.localeCompare(b))
      .map(([name, alias]) => {
        let activeTargetCount = 0;
        const providerNames = new Set<string>();
        for (const target of alias.targets) {
          const fromAll = activeRoutesByModel.get(target);
          if (fromAll && fromAll.size > 0) {
            activeTargetCount += 1;
            for (const pid of fromAll) {
              const found = providers.find((p) => p.id === pid);
              providerNames.add(found?.display_name || found?.name || pid);
            }
          } else {
            const localRow = modelById.get(target);
            if (localRow && localRow.enabled_route_count > 0) {
              activeTargetCount += 1;
              for (const pname of localRow.providers) providerNames.add(pname);
            }
          }
        }
        return {
          name,
          alias,
          activeTargetCount,
          providers: [...providerNames],
        };
      })
      .filter((item) => {
        if (kindFilter === 'model') return false;
        if (kindFilter === '' && page !== 1) return false;
        if (statusFilter === 'unrouted') return false;
        if (statusFilter === 'active' && item.activeTargetCount === 0) return false;
        if (statusFilter === 'disabled' && item.activeTargetCount > 0) return false;
        if (q) {
          const hitName = item.name.toLowerCase().includes(q);
          const hitTarget = item.alias.targets.some((target) => target.toLowerCase().includes(q));
          if (!hitName && !hitTarget) return false;
        }
        return true;
      });
  }, [allRoutes, debouncedSearch, discovery.aliases, kindFilter, models, page, providers, statusFilter]);

  const visibleModels = kindFilter === 'alias' ? NO_MODELS : models;

  // 仅当全量路由已加载完毕时检测是否存在未关联任何路由的历史孤儿能力覆盖。
  const orphanProfiles = useMemo(() => {
    if (!allRoutesQuery.isSuccess) return [];
    return findOrphanProfiles(discovery, allRoutes);
  }, [allRoutes, allRoutesQuery.isSuccess, discovery]);

  /* ---------- render ---------- */

  return (
    <Tabs value={activeTab} onValueChange={(v) => setActiveTab(v as ModelsPageTab)} className="flex flex-col flex-1 min-h-0">
      <PageHeader
        title={t('models.title')}
        description={t('models.subtitle')}
        className="mb-2"
        actions={
          activeTab === 'web-tools' ? (
            <>
              <Button
                variant="outline"
                onClick={() => setWebTestOpen(true)}
                disabled={!hasPermission('models:write')}
              >
                <FlaskConical className="h-4 w-4" />
                {t('models.webTools.testButton')}
              </Button>
              <Button
                onClick={() => setWebConfigOpen(true)}
                disabled={!hasPermission('models:write')}
              >
                <Settings2 className="h-4 w-4" />
                {t('models.webTools.configureButton')}
              </Button>
            </>
          ) : (
            <>
              <Button
                variant="outline"
                onClick={() => setDryRunOpen(true)}
                disabled={!hasPermission('models:read')}
              >
                <Compass className="h-4 w-4" />
                {t('models.dryRun.button')}
              </Button>
              {activeTab === 'models' ? (
                <>
                  <Button
                    variant="outline"
                    onClick={() => setAliasDialog({ kind: 'create' })}
                    disabled={!hasPermission('models:write')}
                  >
                    <Tag className="h-4 w-4" />
                    {t('models.aliases.addButton')}
                  </Button>
                  <Button
                    variant="outline"
                    onClick={() => setBatchImport({ open: true, initialProviderId: null })}
                    disabled={providers.length === 0 || !hasPermission('models:write')}
                  >
                    <Plus className="h-4 w-4" />
                    {t('models.addRoutes')}
                  </Button>
                  <Button
                    onClick={openCreateModel}
                    disabled={!hasPermission('models:write')}
                  >
                    <Plus className="h-4 w-4" />
                    {t('models.addModel')}
                  </Button>
                </>
              ) : (
                <Button
                  onClick={() => setCreateRuleOpen(true)}
                  disabled={!hasPermission('models:write')}
                >
                  <Plus className="h-4 w-4" />
                  {t('models.rules.add')}
                </Button>
              )}
            </>
          )
        }
      />

      <TabsList className="mb-3 self-start">
        <TabsTrigger value="models">{t('models.tabs.catalog')}</TabsTrigger>
        <TabsTrigger value="rules">{t('models.tabs.rules')}</TabsTrigger>
        <TabsTrigger value="web-tools">{t('models.tabs.webTools')}</TabsTrigger>
      </TabsList>

      <TabsContent value="models" className="data-[state=active]:flex flex-1 min-h-0 flex-col">

      {error && (
        <Alert variant="destructive" className="mb-4">
          <AlertCircle className="h-4 w-4" />
          <AlertDescription>{error}</AlertDescription>
        </Alert>
      )}

      {providersQuery.isFetched && providers.length === 0 && !loading && (
        <Alert className="mb-4">
          <AlertCircle className="h-4 w-4" />
          <AlertDescription>{t('models.noProvidersHint')}</AlertDescription>
        </Alert>
      )}

      <FilterBar
        className="mb-4"
        search={{
          value: search,
          onChange: setSearch,
          placeholder: t('models.searchPlaceholder'),
          className: 'max-w-sm sm:w-72',
        }}
        fields={catalogFilterFields}
        trailing={
          selectedIds.size > 0 ? (
            <>
              <Button
                variant="outline"
                size="sm"
                className="h-8"
                onClick={() => bulkSetEnabled(true)}
                disabled={!hasPermission('models:write')}
              >
                {t('models.bulkEnableAction', { count: selectedIds.size })}
              </Button>
              <Button
                variant="outline"
                size="sm"
                className="h-8"
                onClick={() => bulkSetEnabled(false)}
                disabled={!hasPermission('models:write')}
              >
                {t('models.bulkDisableAction', { count: selectedIds.size })}
              </Button>
              <Button
                variant="destructive"
                size="sm"
                className="h-8"
                onClick={() => setBulkDeleteOpen(true)}
                disabled={!hasPermission('models:write')}
              >
                <Trash2 className="h-3.5 w-3.5" />
                {t('models.bulkDeleteAction', { count: selectedIds.size })}
              </Button>
            </>
          ) : statusFilter === 'unrouted' && totalModels > 0 ? (
            <Button
              variant="outline"
              size="sm"
              className="h-8"
              onClick={() => setCleanupOpen(true)}
              disabled={!hasPermission('models:write')}
            >
              <Trash2 className="h-3.5 w-3.5" />
              {t('models.cleanupAction', { count: totalModels })}
            </Button>
          ) : undefined
        }
      />

      {/* Models table */}
      <Card className="flex flex-col min-h-0 flex-1 py-0 gap-0">
        {/* Override the shared Table's `overflow-x-auto` wrapper to
            `overflow-visible` so the sticky `<thead>` resolves to
            this CardContent's scroll context — otherwise the wrapper
            acts as the sticky containing block and the header scrolls
            away with the body. */}
        <CardContent className="p-0 overflow-auto flex-1 [&>[data-slot=table-container]]:overflow-visible">
          {loading && aliasEntries.length === 0 ? (
            <div className="space-y-4 p-4">
              {[...Array(3)].map((_, i) => (
                <Skeleton key={i} className="h-12 w-full" />
              ))}
            </div>
          ) : aliasEntries.length === 0 && visibleModels.length === 0 ? (
            <div className="flex h-full flex-col items-center justify-center text-center">
              <Brain className="mb-3 h-10 w-10 text-muted-foreground" />
              <p className="text-sm text-muted-foreground">
                {kindFilter === 'alias' ? t('models.aliases.empty') : t('models.noModels')}
              </p>
              <p className="mt-1 text-xs text-muted-foreground">
                {kindFilter === 'alias' ? t('models.aliases.emptyHint') : t('models.noModelsHint')}
              </p>
            </div>
          ) : (
            <Table>
              {/* Sticky header keeps column labels visible while the body
                  scrolls inside the Card. `bg-card` matches the Card
                  surface so rows don't bleed through during scroll. */}
              <TableHeader className="sticky top-0 z-10 bg-card [&_tr]:border-b shadow-[inset_0_-1px_0_var(--border)]">
                <TableRow>
                  <TableHead className="w-10">
                    {visibleModels.length > 0 && (
                      <Checkbox
                        checked={headerCheckState}
                        onCheckedChange={toggleSelectAll}
                        aria-label={t('models.selectAll')}
                      />
                    )}
                  </TableHead>
                  <TableHead>{t('models.col.modelId')}</TableHead>
                  <TableHead>{t('models.col.displayName')}</TableHead>
                  <TableHead className="text-center">{t('models.col.status')}</TableHead>
                  <TableHead className="text-right">{t('models.col.routeCount')}</TableHead>
                  <TableHead>{t('models.col.provider')}</TableHead>
                  <TableHead className="text-right">{t('common.actions')}</TableHead>
                </TableRow>
              </TableHeader>
              <TableBody>
                {aliasEntries.map((item) => (
                  <AliasRowCell
                    key={`alias:${item.name}`}
                    name={item.name}
                    alias={item.alias}
                    activeTargetCount={item.activeTargetCount}
                    providers={item.providers}
                    onEdit={() => setAliasDialog({ kind: 'edit', name: item.name })}
                    onDelete={() => setDeleteAliasName(item.name)}
                  />
                ))}
                {visibleModels.map((m) => (
                  <ModelRowCell
                    key={m.id}
                    model={m}
                    selected={selectedIds.has(m.id)}
                    aliasRefs={aliasesReferencingModel(discovery, m.model_id)}
                    onToggleSelect={() => toggleSelect(m.id)}
                    onOpen={() => openDetail(m.model_id)}
                    onEditAlias={(aliasName) => setAliasDialog({ kind: 'edit', name: aliasName })}
                    onAddToAlias={() => setAliasDialog({ kind: 'attach', modelId: m.model_id })}
                    onDelete={() => setDeleteModel(m)}
                  />
                ))}
              </TableBody>
            </Table>
          )}
        </CardContent>
        {orphanProfiles.length > 0 && (
          <div className="border-t bg-muted/20 px-4 py-2 text-xs">
            <button
              type="button"
              onClick={() => setOrphansExpanded((prev) => !prev)}
              className="flex w-full items-center gap-1.5 text-muted-foreground hover:text-foreground"
            >
              <ChevronRight
                className={cn('h-3.5 w-3.5 transition-transform', orphansExpanded && 'rotate-90')}
              />
              <span>{t('models.capability.orphanSummary', { count: orphanProfiles.length })}</span>
            </button>
            {orphansExpanded && (
              <ul className="mt-2 space-y-1.5">
                {orphanProfiles.map((entry) => {
                  const rowKey = `${entry.providerId}\u0000${entry.upstreamModel}`;
                  const badges = summarizeModelSpec(entry.spec, t);
                  return (
                    <li
                      key={rowKey}
                      className="flex flex-wrap items-center justify-between gap-2 rounded-md border bg-background px-2.5 py-1.5"
                    >
                      <div className="flex flex-wrap items-center gap-1.5">
                        <span className="font-medium">{providerLabel(entry.providerId)}</span>
                        <span className="text-muted-foreground">/</span>
                        <span className="font-mono">{entry.upstreamModel}</span>
                        {badges.map((badge) => (
                          <Badge key={badge} variant="secondary" className="text-[10px] font-normal">
                            {badge}
                          </Badge>
                        ))}
                      </div>
                      <Button
                        type="button"
                        variant="ghost"
                        size="sm"
                        className="h-6 px-2 text-xs text-destructive hover:text-destructive"
                        disabled={!hasPermission('models:write') || removingOrphanKey === rowKey}
                        onClick={() => void removeOrphanProfile(entry)}
                      >
                        <Trash2 className="mr-1 h-3 w-3" />
                        {t('common.remove')}
                      </Button>
                    </li>
                  );
                })}
              </ul>
            )}
          </div>
        )}
        {kindFilter !== 'alias' && (
          <div data-slot="card-footer" className="border-t">
            <DataTablePagination
              total={totalModels}
              page={page}
              pageSize={pageSize}
              onPageChange={setPage}
              onPageSizeChange={setPageSize}
            />
          </div>
        )}
      </Card>

      <ModelEditorDialog
        open={modelEditor.open}
        model={modelEditor.model}
        pricing={pricing}
        onClose={() => setModelEditor({ open: false, model: null })}
        onSaved={invalidateModels}
      />

      <RouteEditorDialog
        open={routeEditor.open}
        route={routeEditor.route}
        targetModel={routeEditor.targetModel}
        providers={providers}
        routeHealth={routeHealth}
        discovery={discovery}
        allRoutes={allRoutes}
        onClose={() => setRouteEditor({ open: false, route: null, targetModel: null })}
        onSaved={invalidateRoutes}
        onDiscoverySaved={handleDiscoverySaved}
      />

      <BatchImportDialog
        open={batchImport.open}
        initialProviderId={batchImport.initialProviderId}
        providers={providers}
        detailModelId={detailModelId}
        onClose={() => setBatchImport({ open: false, initialProviderId: null })}
        onSaved={invalidateModels}
        onSavedForModel={invalidateRoutes}
      />

      {/* Delete confirms */}
      <ConfirmDialog
        open={deleteModel !== null}
        onOpenChange={(o) => {
          if (!o) setDeleteModel(null);
        }}
        title={t('models.deleteTitle')}
        description={t('models.deleteConfirm')}
        confirmLabel={t('common.delete')}
        variant="destructive"
        onConfirm={confirmDeleteModel}
      />
      <ConfirmDialog
        open={deleteRoute !== null}
        onOpenChange={(o) => {
          if (!o) setDeleteRoute(null);
        }}
        title={t('models.deleteRouteTitle')}
        description={t('models.deleteRouteConfirm')}
        confirmLabel={t('common.delete')}
        variant="destructive"
        onConfirm={confirmDeleteRoute}
      />
      <ConfirmDialog
        open={cleanupOpen}
        onOpenChange={setCleanupOpen}
        title={t('models.cleanupTitle')}
        description={t('models.cleanupConfirm', { count: totalModels })}
        confirmLabel={t('common.delete')}
        variant="destructive"
        onConfirm={confirmCleanup}
        loading={cleanupRunning}
      />
      <ConfirmDialog
        open={bulkDeleteOpen}
        onOpenChange={setBulkDeleteOpen}
        title={t('models.bulkDeleteTitle')}
        description={t('models.bulkDeleteConfirm', { count: selectedIds.size })}
        confirmLabel={t('common.delete')}
        variant="destructive"
        onConfirm={confirmBulkDelete}
        loading={bulkDeleting}
      />

      <ConfirmDialog
        open={deleteAliasName !== null}
        onOpenChange={(o) => {
          if (!o) setDeleteAliasName(null);
        }}
        title={t('models.aliases.deleteTitle')}
        description={t('models.aliases.deleteConfirm', { name: deleteAliasName ?? '' })}
        confirmLabel={t('common.delete')}
        variant="destructive"
        onConfirm={confirmDeleteAlias}
      />

      <ModelDetailSheet
        model={detailModelId ? models.find((m) => m.model_id === detailModelId) ?? null : null}
        routes={routesQuery.data}
        routesLoading={routesQuery.isLoading}
        routeHealth={routeHealth}
        globalStrategy={globalStrategy}
        pricing={pricing}
        discovery={discovery}
        providerLabel={providerLabel}
        onClose={() => setDetailModelId(null)}
        onEditModel={openEditModel}
        onDeleteModel={setDeleteModel}
        onAddRoute={openAddRoute}
        onEditRoute={openEditRoute}
        onDeleteRoute={setDeleteRoute}
        onSetAllRoutesEnabled={setAllRoutesEnabled}
        onUpdateModelStrategy={updateModelStrategy}
        onBatchUpdateWeights={batchUpdateWeights}
        onEditAlias={(aliasName) => setAliasDialog({ kind: 'edit', name: aliasName })}
        onAddToAlias={(modelId) => setAliasDialog({ kind: 'attach', modelId })}
      />

      <AliasEditorDialog
        mode={aliasDialog}
        discovery={discovery}
        onClose={() => setAliasDialog(null)}
        onSaved={handleDiscoverySaved}
      />
      </TabsContent>

      <TabsContent value="rules" className="data-[state=active]:flex flex-1 min-h-0 flex-col">
        <RoutingRulesPanel createOpen={createRuleOpen} onCreateOpenChange={setCreateRuleOpen} />
      </TabsContent>

      <TabsContent value="web-tools" className="data-[state=active]:flex flex-1 min-h-0 flex-col">
        <WebToolsPanel
          configOpen={webConfigOpen}
          onConfigOpenChange={setWebConfigOpen}
          testOpen={webTestOpen}
          onTestOpenChange={setWebTestOpen}
        />
      </TabsContent>

      <RoutingDryRunDialog open={dryRunOpen} onOpenChange={setDryRunOpen} />
    </Tabs>
  );
}
