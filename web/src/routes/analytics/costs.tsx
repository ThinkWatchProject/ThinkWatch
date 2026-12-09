import { useCallback, useState, useMemo } from 'react';
import { useTranslation } from 'react-i18next';
import { useQuery } from '@tanstack/react-query';
import { useNavigate, useSearch } from '@tanstack/react-router';
import { Card, CardContent, CardHeader, CardTitle } from '@/components/ui/card';
import {
  Table,
  TableBody,
  TableCell,
  TableHead,
  TableHeader,
  TableRow,
} from '@/components/ui/table';
import {
  DollarSign,
  TrendingUp,
  TrendingDown,
  AlertCircle,
  Download,
  ChevronDown,
  ArrowRight,
  ScrollText,
} from 'lucide-react';
import { Bar, BarChart, CartesianGrid, XAxis, YAxis } from 'recharts';
import { Alert, AlertDescription } from '@/components/ui/alert';
import { Button } from '@/components/ui/button';
import {
  ChartContainer,
  ChartTooltip,
  ChartTooltipContent,
  type ChartConfig,
} from '@/components/ui/chart';
import { api, hasPermission } from '@/lib/api';
import { toast } from 'sonner';
import { useTeams } from '@/hooks/use-teams';
import { useAnalyticsKeys } from '@/hooks/use-analytics-keys';
import { useAnalyticsFilters } from '@/hooks/use-analytics-filters';
import { useAnalyticsFilterFields } from '@/hooks/use-analytics-filter-fields';
import { PageHeader } from '@/components/layout/page-header';
import { SegmentedRange } from '@/components/filters/segmented-range';
import { FilterBar } from '@/components/filters/filter-bar';
import { Skeleton } from '@/components/ui/skeleton';
import { Progress } from '@/components/ui/progress';
import { Badge } from '@/components/ui/badge';
import {
  DropdownMenu,
  DropdownMenuCheckboxItem,
  DropdownMenuContent,
  DropdownMenuLabel,
  DropdownMenuSeparator,
  DropdownMenuTrigger,
} from '@/components/ui/dropdown-menu';
import Decimal from 'decimal.js';

interface CostRow {
  dimensions: Record<string, string>;
  /** 后端返回的维度原始 ID（如 api_key 的 UUID、model/provider 精确值），供精准点击下钻。 */
  dimension_ids?: Record<string, string>;
  request_count: number;
  input_tokens: number;
  output_tokens: number;
  total_cost: string;
}

type CostDimension = 'model' | 'api_key' | 'user' | 'cost_center' | 'provider';
const DIMENSION_OPTIONS: readonly CostDimension[] = [
  'model',
  'api_key',
  'user',
  'cost_center',
  'provider',
] as const;
const MAX_DIMENSIONS = 2;

const COST_CHART_CONFIG = {
  cost: { label: 'Cost', color: 'var(--chart-2)' },
} satisfies ChartConfig;

type TimeRange = '24h' | '7d' | '30d' | 'mtd';
const TIME_RANGE_OPTIONS: readonly TimeRange[] = ['24h', '7d', '30d', 'mtd'] as const;

interface CostStats {
  total_cost_mtd: string;
  budget_usage_pct: number | null;
  total_cost?: string;
  prev_total_cost?: string;
}

/** 提取某维度的展示文本。 */
function getDimensionValue(row: CostRow, dim: CostDimension): string {
  return row.dimensions[dim] ?? '—';
}

/** 提取某维度可用于点击下钻的原始 ID（仅支持 api_key / model / provider）。 */
function getDrillDownId(row: CostRow, dim: CostDimension): string | null {
  if (dim !== 'api_key' && dim !== 'model' && dim !== 'provider') return null;
  const fromIds = row.dimension_ids?.[dim];
  if (fromIds) return fromIds;
  // model 与 provider 本身即精确值（排除空占位）
  if (dim === 'model' || dim === 'provider') {
    const val = row.dimensions[dim];
    return val && val !== '(none)' && val !== '—' ? val : null;
  }
  return null;
}

interface CostFilterParams {
  teamId: string;
  apiKeyId: string;
  model: string;
  provider: string;
}

/** 构造 `/api/analytics/costs` 查询串；`extra` 用于附带导出参数。 */
function costsQueryString(
  filters: CostFilterParams,
  dimensions: CostDimension[],
  range: TimeRange,
  extra?: Record<string, string>,
): string {
  const params = new URLSearchParams();
  if (filters.teamId) params.set('team_id', filters.teamId);
  if (filters.apiKeyId) params.set('api_key_id', filters.apiKeyId);
  if (filters.model) params.set('model', filters.model);
  if (filters.provider) params.set('provider', filters.provider);
  params.set('group_by', dimensions.join(','));
  if (range !== 'mtd') params.set('range', range);
  if (extra) for (const [k, v] of Object.entries(extra)) params.set(k, v);
  const qs = params.toString();
  return qs ? `?${qs}` : '';
}

function parseGroupByParam(raw: string | undefined): CostDimension[] {
  if (!raw) return ['model'];
  const parsed = raw
    .split(',')
    .map((s) => s.trim())
    .filter((s): s is CostDimension => (DIMENSION_OPTIONS as readonly string[]).includes(s));
  const unique = [...new Set(parsed)].slice(0, MAX_DIMENSIONS);
  return unique.length > 0 ? unique : ['model'];
}

const NO_COST_ROWS: CostRow[] = [];
const NO_COST_STATS: CostStats = { total_cost_mtd: '0', budget_usage_pct: null };

export function CostsPage() {
  const { t } = useTranslation();
  const navigate = useNavigate();
  const search = useSearch({ from: '/analytics/costs' });

  const { teams } = useTeams();
  const selectedTeam = search.team_id ?? '';
  const selectedApiKey = search.api_key_id ?? '';
  const selectedModel = search.model ?? '';
  const selectedProvider = search.provider ?? '';
  const selectedDimensions = useMemo(() => parseGroupByParam(search.group_by), [search.group_by]);
  const timeRange: TimeRange = search.range ?? 'mtd';
  const [exporting, setExporting] = useState(false);

  const { keys: analyticsKeys } = useAnalyticsKeys(selectedTeam);
  const { models: filterModels, providers: filterProviders } = useAnalyticsFilters(
    timeRange,
    selectedTeam,
  );

  const isSingleDimension = selectedDimensions.length === 1;

  const updateSearch = useCallback(
    (patch: {
      api_key_id?: string;
      team_id?: string;
      model?: string;
      provider?: string;
      range?: TimeRange;
      dimensions?: CostDimension[];
    }) => {
      const nextKey = patch.api_key_id !== undefined ? patch.api_key_id : selectedApiKey;
      const nextTeam = patch.team_id !== undefined ? patch.team_id : selectedTeam;
      const nextModel = patch.model !== undefined ? patch.model : selectedModel;
      const nextProvider = patch.provider !== undefined ? patch.provider : selectedProvider;
      const nextRange = patch.range ?? timeRange;
      const nextDims = patch.dimensions ?? selectedDimensions;
      const groupByStr = nextDims.join(',');
      void navigate({
        to: '/analytics/costs',
        search: {
          ...(nextKey ? { api_key_id: nextKey } : {}),
          ...(nextTeam ? { team_id: nextTeam } : {}),
          ...(nextModel ? { model: nextModel } : {}),
          ...(nextProvider ? { provider: nextProvider } : {}),
          ...(nextRange !== 'mtd' ? { range: nextRange } : {}),
          ...(groupByStr !== 'model' ? { group_by: groupByStr } : {}),
        },
        replace: true,
      });
    },
    [
      navigate,
      selectedApiKey,
      selectedTeam,
      selectedModel,
      selectedProvider,
      selectedDimensions,
      timeRange,
    ],
  );

  const setSelectedApiKey = useCallback(
    (apiKeyId: string) => updateSearch({ api_key_id: apiKeyId }),
    [updateSearch],
  );
  const setSelectedTeam = useCallback(
    (teamId: string) => updateSearch({ team_id: teamId }),
    [updateSearch],
  );
  const setSelectedModel = useCallback(
    (model: string) => updateSearch({ model }),
    [updateSearch],
  );
  const setSelectedProvider = useCallback(
    (provider: string) => updateSearch({ provider }),
    [updateSearch],
  );
  const setTimeRange = useCallback(
    (nextRange: TimeRange) => updateSearch({ range: nextRange }),
    [updateSearch],
  );

  const toggleDimension = useCallback(
    (dim: CostDimension) => {
      let next: CostDimension[];
      if (selectedDimensions.includes(dim)) {
        if (selectedDimensions.length === 1) return;
        next = selectedDimensions.filter((d) => d !== dim);
      } else if (selectedDimensions.length >= MAX_DIMENSIONS) {
        next = [selectedDimensions[0], dim];
      } else {
        next = [...selectedDimensions, dim];
      }
      updateSearch({ dimensions: next });
    },
    [selectedDimensions, updateSearch],
  );

  /** 点击排行或透视表维度项直接加入对应筛选 Chip 并自动切换更细分组维度。 */
  const drillDownDimension = useCallback(
    (dim: CostDimension, rawId: string) => {
      if (dim === 'api_key') {
        const nextDim: CostDimension = selectedModel ? 'provider' : 'model';
        updateSearch({ api_key_id: rawId, dimensions: [nextDim] });
      } else if (dim === 'model') {
        const nextDim: CostDimension = selectedApiKey ? 'provider' : 'api_key';
        updateSearch({ model: rawId, dimensions: [nextDim] });
      } else if (dim === 'provider') {
        updateSearch({ provider: rawId, dimensions: ['model'] });
      }
    },
    [selectedApiKey, selectedModel, updateSearch],
  );

  const filterParams = useMemo<CostFilterParams>(
    () => ({
      teamId: selectedTeam,
      apiKeyId: selectedApiKey,
      model: selectedModel,
      provider: selectedProvider,
    }),
    [selectedTeam, selectedApiKey, selectedModel, selectedProvider],
  );

  const costsQuery = useQuery({
    queryKey: [
      'analytics',
      'costs',
      {
        team_id: selectedTeam,
        api_key_id: selectedApiKey,
        model: selectedModel,
        provider: selectedProvider,
        group_by: selectedDimensions,
        range: timeRange,
      },
    ],
    queryFn: ({ signal }) =>
      api<{
        items: CostRow[];
        total: {
          request_count: number;
          input_tokens: number;
          output_tokens: number;
          total_cost: string;
        };
      }>(
        `/api/analytics/costs${costsQueryString(
          {
            teamId: selectedTeam,
            apiKeyId: selectedApiKey,
            model: selectedModel,
            provider: selectedProvider,
          },
          selectedDimensions,
          timeRange,
        )}`,
        {
          signal,
        },
      ),
  });

  const statsQuery = useQuery({
    queryKey: [
      'analytics',
      'costs',
      'stats',
      {
        team_id: selectedTeam,
        api_key_id: selectedApiKey,
        model: selectedModel,
        provider: selectedProvider,
        range: timeRange,
      },
    ],
    queryFn: ({ signal }) => {
      const statsParams = new URLSearchParams();
      if (selectedTeam) statsParams.set('team_id', selectedTeam);
      if (selectedApiKey) statsParams.set('api_key_id', selectedApiKey);
      if (selectedModel) statsParams.set('model', selectedModel);
      if (selectedProvider) statsParams.set('provider', selectedProvider);
      if (timeRange !== 'mtd') {
        statsParams.set('range', timeRange);
        statsParams.set('compare', 'true');
      }
      const statsQs = statsParams.toString();
      return api<CostStats>(`/api/analytics/costs/stats${statsQs ? `?${statsQs}` : ''}`, {
        signal,
      });
    },
  });

  const rows = costsQuery.data?.items ?? NO_COST_ROWS;
  const stats = statsQuery.data ?? NO_COST_STATS;
  const loading = costsQuery.isPending || statsQuery.isPending;
  const error = (costsQuery.error ?? statsQuery.error)?.message ?? '';

  const handleExport = useCallback(async () => {
    setExporting(true);
    try {
      const res = await fetch(
        `/api/analytics/costs${costsQueryString(filterParams, selectedDimensions, timeRange, { format: 'csv', limit: '1000' })}`,
        { credentials: 'include' },
      );
      if (!res.ok) throw new Error(`HTTP ${res.status}`);
      const blob = await res.blob();
      const url = URL.createObjectURL(blob);
      const a = document.createElement('a');
      a.href = url;
      a.download = `costs-${selectedDimensions.join('-')}-${new Date().toISOString().slice(0, 10)}.csv`;
      document.body.appendChild(a);
      a.click();
      a.remove();
      URL.revokeObjectURL(url);
    } catch (err) {
      toast.error(
        t('analyticsCosts.exportFailed', {
          msg: err instanceof Error ? err.message : 'unknown',
        }),
      );
    } finally {
      setExporting(false);
    }
  }, [filterParams, selectedDimensions, timeRange, t]);

  const filterFields = useAnalyticsFilterFields({
    apiKeyId: selectedApiKey,
    teamId: selectedTeam,
    model: selectedModel,
    provider: selectedProvider,
    onApiKeyChange: setSelectedApiKey,
    onTeamChange: setSelectedTeam,
    onModelChange: setSelectedModel,
    onProviderChange: setSelectedProvider,
    analyticsKeys,
    teams,
    models: filterModels,
    providers: filterProviders,
  });

  const rangeOptions = useMemo(
    () =>
      TIME_RANGE_OPTIONS.map((r) => ({
        value: r,
        label: t(`analyticsCosts.range_${r}`),
      })),
    [t],
  );

  // 单维柱状图数据（携带 drillId 供点击条形下钻）
  const chartData = useMemo(() => {
    if (!isSingleDimension) return [];
    const dim = selectedDimensions[0];
    return rows
      .slice()
      .sort((a, b) => new Decimal(b.total_cost).comparedTo(new Decimal(a.total_cost)))
      .map((row) => {
        const fullLabel = getDimensionValue(row, dim);
        return {
          fullLabel,
          label: fullLabel.length > 24 ? '…' + fullLabel.slice(-22) : fullLabel,
          cost: new Decimal(row.total_cost).toNumber(),
          drillId: getDrillDownId(row, dim),
        };
      });
  }, [rows, isSingleDimension, selectedDimensions]);

  const totalCost = useMemo(
    () => rows.reduce((sum, r) => sum.plus(new Decimal(r.total_cost)), new Decimal(0)),
    [rows],
  );
  const budgetPct = stats.budget_usage_pct ?? 0;

  const showPeriodCard = timeRange !== 'mtd';
  const periodTotal = useMemo(
    () => (stats.total_cost != null ? new Decimal(stats.total_cost) : null),
    [stats.total_cost],
  );
  const periodDeltaPct = useMemo(() => {
    if (!periodTotal || stats.prev_total_cost == null) return null;
    const prev = new Decimal(stats.prev_total_cost);
    if (prev.isZero()) return null;
    return periodTotal.minus(prev).dividedBy(prev).times(100);
  }, [periodTotal, stats.prev_total_cost]);

  // 双维透视表数据（同时保留行头/列头的原始下钻 ID）
  const pivotData = useMemo(() => {
    if (isSingleDimension || selectedDimensions.length < 2) return null;

    const [rowDim, colDim] = selectedDimensions;
    const rowKeysSet = new Set<string>();
    const colKeysSet = new Set<string>();
    const rowDrillIds = new Map<string, string>();
    const colDrillIds = new Map<string, string>();
    const cellMap = new Map<string, Decimal>();

    for (const row of rows) {
      const rk = getDimensionValue(row, rowDim);
      const ck = getDimensionValue(row, colDim);
      rowKeysSet.add(rk);
      colKeysSet.add(ck);
      const rId = getDrillDownId(row, rowDim);
      if (rId && !rowDrillIds.has(rk)) rowDrillIds.set(rk, rId);
      const cId = getDrillDownId(row, colDim);
      if (cId && !colDrillIds.has(ck)) colDrillIds.set(ck, cId);
      const key = `${rk}\0${ck}`;
      const prev = cellMap.get(key) ?? new Decimal(0);
      cellMap.set(key, prev.plus(new Decimal(row.total_cost)));
    }

    const rowKeys = [...rowKeysSet].sort();
    const colKeys = [...colKeysSet].sort();

    const rowTotals = new Map<string, Decimal>();
    for (const rk of rowKeys) {
      let sum = new Decimal(0);
      for (const ck of colKeys)
        sum = sum.plus(cellMap.get(`${rk}\0${ck}`) ?? new Decimal(0));
      rowTotals.set(rk, sum);
    }

    const colTotals = new Map<string, Decimal>();
    for (const ck of colKeys) {
      let sum = new Decimal(0);
      for (const rk of rowKeys)
        sum = sum.plus(cellMap.get(`${rk}\0${ck}`) ?? new Decimal(0));
      colTotals.set(ck, sum);
    }

    const grandTotal = [...rowTotals.values()].reduce((a, b) => a.plus(b), new Decimal(0));

    return {
      rowDim,
      colDim,
      rowKeys,
      colKeys,
      rowDrillIds,
      colDrillIds,
      cellMap,
      rowTotals,
      colTotals,
      grandTotal,
    };
  }, [rows, isSingleDimension, selectedDimensions]);

  const activeDim = selectedDimensions[0];

  return (
    <div className="space-y-6">
      <PageHeader
        title={t('analyticsCosts.title')}
        description={t('analyticsCosts.subtitle')}
        actions={
          <>
            <SegmentedRange
              value={timeRange}
              options={rangeOptions}
              onChange={setTimeRange}
              label={t('analyticsCosts.rangeLabel')}
            />
            <Button
              variant="outline"
              size="sm"
              className="h-8"
              disabled={exporting || rows.length === 0}
              onClick={handleExport}
            >
              <Download className="h-3.5 w-3.5" />
              {t('analyticsCosts.export')}
            </Button>
          </>
        }
      />

      <FilterBar
        leading={
          <DropdownMenu>
            <DropdownMenuTrigger asChild>
              <Button variant="outline" size="sm" className="h-8 gap-1.5 text-xs">
                {t('analyticsCosts.groupBy')}
                <span className="inline-flex items-center gap-1">
                  {selectedDimensions.map((dim, idx) => (
                    <Badge
                      key={dim}
                      variant="secondary"
                      className="gap-0.5 text-[10px] leading-none"
                    >
                      {!isSingleDimension && (
                        <span className="text-muted-foreground">
                          {idx === 0 ? t('analyticsCosts.dimRow') : t('analyticsCosts.dimCol')}
                        </span>
                      )}
                      {t(`analyticsCosts.group.${dim}`)}
                    </Badge>
                  ))}
                </span>
                <ChevronDown className="h-3.5 w-3.5 text-muted-foreground" />
              </Button>
            </DropdownMenuTrigger>
            <DropdownMenuContent align="start" className="w-48">
              <DropdownMenuLabel className="text-xs text-muted-foreground">
                {t('analyticsCosts.dimHint')}
              </DropdownMenuLabel>
              <DropdownMenuSeparator />
              {DIMENSION_OPTIONS.map((g) => (
                <DropdownMenuCheckboxItem
                  key={g}
                  checked={selectedDimensions.includes(g)}
                  onCheckedChange={() => toggleDimension(g)}
                  onSelect={(e) => e.preventDefault()}
                >
                  {t(`analyticsCosts.group.${g}`)}
                </DropdownMenuCheckboxItem>
              ))}
            </DropdownMenuContent>
          </DropdownMenu>
        }
        fields={filterFields}
        trailing={
          selectedApiKey ? (
            <>
              <Button
                variant="ghost"
                size="sm"
                className="h-8 px-2 text-xs text-muted-foreground hover:text-foreground"
                onClick={() =>
                  void navigate({
                    to: '/analytics/usage',
                    search: {
                      api_key_id: selectedApiKey,
                      ...(selectedTeam ? { team_id: selectedTeam } : {}),
                      ...(selectedModel ? { model: selectedModel } : {}),
                      ...(selectedProvider ? { provider: selectedProvider } : {}),
                      range: timeRange,
                    },
                  })
                }
              >
                {t('analytics.viewKeyUsage')}
                <ArrowRight className="h-3 w-3" />
              </Button>
              {hasPermission('logs:read_all') && (
                <Button
                  variant="ghost"
                  size="sm"
                  className="h-8 px-2 text-xs text-muted-foreground hover:text-foreground"
                  onClick={() =>
                    void navigate({
                      to: '/logs',
                      search: { category: 'gateway', q: `api_key_id:${selectedApiKey}` },
                    })
                  }
                >
                  <ScrollText className="h-3 w-3" />
                  {t('analytics.viewKeyLogs')}
                </Button>
              )}
            </>
          ) : undefined
        }
      />

      <div className={`grid gap-4 ${showPeriodCard ? 'md:grid-cols-2' : 'md:grid-cols-1'}`}>
        <Card>
          <CardHeader className="flex flex-row items-center justify-between pb-2">
            <CardTitle className="text-sm font-medium">{t('analyticsCosts.totalCostMtd')}</CardTitle>
            <DollarSign className="h-4 w-4 text-muted-foreground" />
          </CardHeader>
          <CardContent>
            <div className="text-2xl font-bold">
              {loading ? (
                <Skeleton className="h-8 w-24" />
              ) : (
                `$${new Decimal(stats.total_cost_mtd).toFixed(2)}`
              )}
            </div>
            {!loading && stats.budget_usage_pct != null && (
              <div className="mt-3 space-y-1.5">
                <Progress value={Math.min(budgetPct, 100)} />
                <div className="flex items-center justify-between text-xs text-muted-foreground">
                  <span>{t('analyticsCosts.budgetUsage')}</span>
                  <span className="font-mono tabular-nums">{budgetPct.toFixed(1)}%</span>
                </div>
              </div>
            )}
          </CardContent>
        </Card>
        {showPeriodCard && (
          <Card>
            <CardHeader className="flex flex-row items-center justify-between pb-2">
              <CardTitle className="text-sm font-medium">
                {t('analyticsCosts.period.title', {
                  range: t(`analyticsCosts.range_${timeRange}`),
                })}
              </CardTitle>
              <DollarSign className="h-4 w-4 text-muted-foreground" />
            </CardHeader>
            <CardContent>
              <div className="flex items-center gap-2">
                <div className="text-2xl font-bold">
                  {loading || periodTotal == null ? (
                    <Skeleton className="h-8 w-24" />
                  ) : (
                    `$${periodTotal.toFixed(2)}`
                  )}
                </div>
                {!loading && periodDeltaPct != null && (
                  <Badge
                    variant="secondary"
                    className={
                      periodDeltaPct.isNegative()
                        ? 'gap-1 bg-green-100 text-green-800 dark:bg-green-900/40 dark:text-green-300'
                        : 'gap-1 bg-red-100 text-red-800 dark:bg-red-900/40 dark:text-red-300'
                    }
                    aria-label={
                      periodDeltaPct.isNegative()
                        ? t('analyticsCosts.period.deltaDown', {
                            pct: periodDeltaPct.abs().toFixed(1),
                          })
                        : t('analyticsCosts.period.deltaUp', {
                            pct: periodDeltaPct.toFixed(1),
                          })
                    }
                  >
                    {periodDeltaPct.isNegative() ? (
                      <TrendingDown className="h-3 w-3" />
                    ) : (
                      <TrendingUp className="h-3 w-3" />
                    )}
                    {periodDeltaPct.isNegative()
                      ? `-${periodDeltaPct.abs().toFixed(1)}%`
                      : `+${periodDeltaPct.toFixed(1)}%`}
                  </Badge>
                )}
                {!loading && periodDeltaPct == null && periodTotal != null && (
                  <span className="text-xs text-muted-foreground">
                    {t('analyticsCosts.period.noPrior')}
                  </span>
                )}
              </div>
            </CardContent>
          </Card>
        )}
      </div>

      {isSingleDimension && (
        <Card>
          <CardHeader>
            <CardTitle className="text-base">
              {t('analyticsCosts.costByDimension', {
                dimension: t(`analyticsCosts.group.${activeDim}`),
              })}
            </CardTitle>
          </CardHeader>
          <CardContent>
            {loading ? (
              <Skeleton className="h-48 w-full" />
            ) : chartData.length === 0 ? (
              <div className="flex h-48 items-center justify-center text-muted-foreground">
                {t('analyticsCosts.noCosts')}
              </div>
            ) : (
              <ChartContainer
                config={COST_CHART_CONFIG}
                className="aspect-auto w-full"
                style={{ height: Math.max(192, chartData.length * 36 + 32) }}
              >
                <BarChart
                  data={chartData}
                  layout="vertical"
                  margin={{ top: 8, right: 24, bottom: 0, left: 0 }}
                >
                  <CartesianGrid horizontal={false} strokeOpacity={0.15} />
                  <XAxis
                    type="number"
                    tickLine={false}
                    axisLine={false}
                    fontSize={10}
                    tickFormatter={(v: number) => `$${v.toFixed(v < 1 ? 4 : 2)}`}
                  />
                  <YAxis
                    type="category"
                    dataKey="label"
                    tickLine={false}
                    axisLine={false}
                    fontSize={11}
                    width={180}
                  />
                  <ChartTooltip
                    content={
                      <ChartTooltipContent
                        labelFormatter={(_, payload) => payload?.[0]?.payload?.fullLabel ?? ''}
                        formatter={(v) => `$${Number(v).toFixed(4)}`}
                      />
                    }
                  />
                  <Bar
                    dataKey="cost"
                    fill="var(--color-cost)"
                    radius={[0, 3, 3, 0]}
                    className={
                      activeDim === 'api_key' || activeDim === 'model' || activeDim === 'provider'
                        ? 'cursor-pointer'
                        : undefined
                    }
                    onClick={(data) => {
                      const drillId = (data as { drillId?: string | null })?.drillId;
                      if (drillId) drillDownDimension(activeDim, drillId);
                    }}
                  />
                </BarChart>
              </ChartContainer>
            )}
          </CardContent>
        </Card>
      )}

      {error && (
        <Alert variant="destructive">
          <AlertCircle className="h-4 w-4" />
          <AlertDescription>{error}</AlertDescription>
        </Alert>
      )}

      <Card>
        <CardHeader>
          <CardTitle className="text-base">{t('analyticsCosts.costTrend')}</CardTitle>
        </CardHeader>
        <CardContent>
          {loading ? (
            <div className="space-y-3">
              {[...Array(4)].map((_, i) => (
                <div key={i} className="flex items-center gap-4">
                  <Skeleton className="h-4 w-36" />
                  <Skeleton className="h-4 w-16" />
                  <Skeleton className="h-4 w-24" />
                  <Skeleton className="h-4 w-24" />
                  <Skeleton className="h-4 w-20" />
                </div>
              ))}
            </div>
          ) : rows.length === 0 ? (
            <div className="flex flex-col items-center justify-center py-12 text-center">
              <DollarSign className="h-10 w-10 text-muted-foreground mb-3" />
              <p className="text-sm text-muted-foreground">{t('analyticsCosts.noCosts')}</p>
            </div>
          ) : isSingleDimension ? (
            <Table>
              <TableHeader>
                <TableRow>
                  <TableHead>{t(`analyticsCosts.group.${activeDim}`)}</TableHead>
                  <TableHead className="text-right">{t('analyticsCosts.requests')}</TableHead>
                  <TableHead className="text-right">{t('analyticsCosts.inputTokens')}</TableHead>
                  <TableHead className="text-right">{t('analyticsCosts.outputTokens')}</TableHead>
                  <TableHead className="text-right">{t('analyticsCosts.totalCost')}</TableHead>
                  <TableHead className="text-right">{t('analyticsCosts.percentOfTotal')}</TableHead>
                </TableRow>
              </TableHeader>
              <TableBody>
                {rows.map((row) => {
                  const cost = new Decimal(row.total_cost);
                  const pct = totalCost.greaterThan(0)
                    ? cost.dividedBy(totalCost).times(100).toNumber()
                    : 0;
                  const label = getDimensionValue(row, activeDim);
                  const drillId = getDrillDownId(row, activeDim);
                  return (
                    <TableRow key={drillId ?? label}>
                      <TableCell className="font-mono text-xs">
                        {drillId ? (
                          <button
                            type="button"
                            onClick={() => drillDownDimension(activeDim, drillId)}
                            title={t('analyticsCosts.clickToDrillDown')}
                            className="inline-flex items-center gap-1 text-left font-mono text-xs text-foreground underline-offset-4 hover:text-primary hover:underline"
                          >
                            {label}
                          </button>
                        ) : (
                          label
                        )}
                      </TableCell>
                      <TableCell className="text-right">
                        {row.request_count.toLocaleString()}
                      </TableCell>
                      <TableCell className="text-right">
                        {row.input_tokens.toLocaleString()}
                      </TableCell>
                      <TableCell className="text-right">
                        {row.output_tokens.toLocaleString()}
                      </TableCell>
                      <TableCell className="text-right">${cost.toFixed(4)}</TableCell>
                      <TableCell className="text-right">{pct.toFixed(1)}%</TableCell>
                    </TableRow>
                  );
                })}
              </TableBody>
            </Table>
          ) : pivotData ? (
            <div className="overflow-x-auto">
              <Table>
                <TableHeader>
                  <TableRow>
                    <TableHead>
                      {t(`analyticsCosts.group.${pivotData.rowDim}`)} /{' '}
                      {t(`analyticsCosts.group.${pivotData.colDim}`)}
                    </TableHead>
                    {pivotData.colKeys.map((ck) => {
                      const colDrillId = pivotData.colDrillIds.get(ck);
                      return (
                        <TableHead key={ck} className="text-right font-mono text-xs">
                          {colDrillId ? (
                            <button
                              type="button"
                              onClick={() => drillDownDimension(pivotData.colDim, colDrillId)}
                              title={t('analyticsCosts.clickToDrillDown')}
                              className="font-mono text-xs underline-offset-4 hover:text-primary hover:underline"
                            >
                              {ck}
                            </button>
                          ) : (
                            ck
                          )}
                        </TableHead>
                      );
                    })}
                    <TableHead className="text-right font-semibold">
                      {t('analyticsCosts.pivotTotal')}
                    </TableHead>
                  </TableRow>
                </TableHeader>
                <TableBody>
                  {pivotData.rowKeys.map((rk) => {
                    const rowDrillId = pivotData.rowDrillIds.get(rk);
                    return (
                      <TableRow key={rk}>
                        <TableCell className="font-mono text-xs">
                          {rowDrillId ? (
                            <button
                              type="button"
                              onClick={() => drillDownDimension(pivotData.rowDim, rowDrillId)}
                              title={t('analyticsCosts.clickToDrillDown')}
                              className="text-left font-mono text-xs underline-offset-4 hover:text-primary hover:underline"
                            >
                              {rk}
                            </button>
                          ) : (
                            rk
                          )}
                        </TableCell>
                        {pivotData.colKeys.map((ck) => {
                          const val = pivotData.cellMap.get(`${rk}\0${ck}`) ?? new Decimal(0);
                          return (
                            <TableCell key={ck} className="text-right tabular-nums">
                              {val.greaterThan(0) ? `$${val.toFixed(2)}` : '—'}
                            </TableCell>
                          );
                        })}
                        <TableCell className="text-right font-semibold tabular-nums">
                          ${(pivotData.rowTotals.get(rk) ?? new Decimal(0)).toFixed(2)}
                        </TableCell>
                      </TableRow>
                    );
                  })}
                  <TableRow className="border-t-2">
                    <TableCell className="font-semibold">
                      {t('analyticsCosts.pivotTotal')}
                    </TableCell>
                    {pivotData.colKeys.map((ck) => (
                      <TableCell key={ck} className="text-right font-semibold tabular-nums">
                        ${(pivotData.colTotals.get(ck) ?? new Decimal(0)).toFixed(2)}
                      </TableCell>
                    ))}
                    <TableCell className="text-right font-bold tabular-nums">
                      ${pivotData.grandTotal.toFixed(2)}
                    </TableCell>
                  </TableRow>
                </TableBody>
              </Table>
            </div>
          ) : null}
        </CardContent>
      </Card>
    </div>
  );
}
