import { useMemo, useCallback } from 'react';
import { useTranslation } from 'react-i18next';
import { useQuery } from '@tanstack/react-query';
import { useNavigate, useSearch } from '@tanstack/react-router';
import { Card, CardContent, CardHeader, CardTitle } from '@/components/ui/card';
import { Button } from '@/components/ui/button';
import {
  Table,
  TableBody,
  TableCell,
  TableHead,
  TableHeader,
  TableRow,
} from '@/components/ui/table';
import { BarChart3, Hash, DollarSign, AlertCircle, ScrollText, ArrowRight } from 'lucide-react';
import { Bar, BarChart, CartesianGrid, XAxis, YAxis } from 'recharts';
import { Alert, AlertDescription } from '@/components/ui/alert';
import {
  ChartContainer,
  ChartTooltip,
  ChartTooltipContent,
  type ChartConfig,
} from '@/components/ui/chart';
import { api, hasPermission } from '@/lib/api';
import { useTeams } from '@/hooks/use-teams';
import { useAnalyticsKeys } from '@/hooks/use-analytics-keys';
import { useAnalyticsFilters } from '@/hooks/use-analytics-filters';
import { useAnalyticsFilterFields } from '@/hooks/use-analytics-filter-fields';
import { PageHeader } from '@/components/layout/page-header';
import { SegmentedRange } from '@/components/filters/segmented-range';
import { FilterBar } from '@/components/filters/filter-bar';
import { Skeleton } from '@/components/ui/skeleton';

import Decimal from 'decimal.js';

interface UsageRow {
  date: string;
  model_id: string;
  request_count: number;
  input_tokens: number;
  output_tokens: number;
  total_cost: string;
}

interface UsageStats {
  total_tokens: number;
  total_requests: number;
}

type UsageRange = '24h' | '7d' | '30d' | 'mtd';
const RANGE_OPTIONS: readonly UsageRange[] = ['24h', '7d', '30d', 'mtd'] as const;

const NO_ROWS: UsageRow[] = [];
const NO_STATS: UsageStats = { total_tokens: 0, total_requests: 0 };

interface UsageFilterParams {
  teamId: string;
  apiKeyId: string;
  model: string;
  provider: string;
}

function buildUsageQuery(filters: UsageFilterParams, range: UsageRange): string {
  const params = new URLSearchParams();
  if (filters.teamId) params.set('team_id', filters.teamId);
  if (filters.apiKeyId) params.set('api_key_id', filters.apiKeyId);
  if (filters.model) params.set('model', filters.model);
  if (filters.provider) params.set('provider', filters.provider);
  if (range) params.set('range', range);
  const qs = params.toString();
  return qs ? `?${qs}` : '';
}

function buildUsageStatsQuery(filters: UsageFilterParams, range: UsageRange): string {
  const params = new URLSearchParams();
  if (filters.teamId) params.set('team_id', filters.teamId);
  if (filters.apiKeyId) params.set('api_key_id', filters.apiKeyId);
  if (filters.model) params.set('model', filters.model);
  if (filters.provider) params.set('provider', filters.provider);
  // `/api/analytics/usage/stats` 支持 24h / 7d / 30d；选中 mtd 时顶部卡片按下方 rows 精确汇总。
  params.set('range', range === 'mtd' ? '30d' : range);
  return `?${params.toString()}`;
}

const TOKEN_TREND_CONFIG = {
  value: { label: 'Tokens', color: 'var(--chart-1)' },
} satisfies ChartConfig;

export function UsagePage() {
  const { t } = useTranslation();
  const navigate = useNavigate();
  const search = useSearch({ from: '/analytics/usage' });

  const { teams } = useTeams();
  const selectedTeam = search.team_id ?? '';
  const selectedApiKey = search.api_key_id ?? '';
  const selectedModel = search.model ?? '';
  const selectedProvider = search.provider ?? '';
  const timeRange: UsageRange = search.range ?? '30d';

  const { keys: analyticsKeys } = useAnalyticsKeys(selectedTeam);
  const { models: filterModels, providers: filterProviders } = useAnalyticsFilters(
    timeRange,
    selectedTeam,
  );

  const updateSearch = useCallback(
    (patch: {
      api_key_id?: string;
      team_id?: string;
      model?: string;
      provider?: string;
      range?: UsageRange;
    }) => {
      const nextKey = patch.api_key_id !== undefined ? patch.api_key_id : selectedApiKey;
      const nextTeam = patch.team_id !== undefined ? patch.team_id : selectedTeam;
      const nextModel = patch.model !== undefined ? patch.model : selectedModel;
      const nextProvider = patch.provider !== undefined ? patch.provider : selectedProvider;
      const nextRange = patch.range ?? timeRange;
      void navigate({
        to: '/analytics/usage',
        search: {
          ...(nextKey ? { api_key_id: nextKey } : {}),
          ...(nextTeam ? { team_id: nextTeam } : {}),
          ...(nextModel ? { model: nextModel } : {}),
          ...(nextProvider ? { provider: nextProvider } : {}),
          ...(nextRange !== '30d' ? { range: nextRange } : {}),
        },
        replace: true,
      });
    },
    [navigate, selectedApiKey, selectedTeam, selectedModel, selectedProvider, timeRange],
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
    (nextRange: UsageRange) => updateSearch({ range: nextRange }),
    [updateSearch],
  );

  const usageQuery = useQuery({
    queryKey: [
      'analytics',
      'usage',
      {
        team_id: selectedTeam,
        api_key_id: selectedApiKey,
        model: selectedModel,
        provider: selectedProvider,
        range: timeRange,
      },
    ],
    queryFn: ({ signal }) =>
      api<UsageRow[]>(
        `/api/analytics/usage${buildUsageQuery(
          {
            teamId: selectedTeam,
            apiKeyId: selectedApiKey,
            model: selectedModel,
            provider: selectedProvider,
          },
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
      'usage',
      'stats',
      {
        team_id: selectedTeam,
        api_key_id: selectedApiKey,
        model: selectedModel,
        provider: selectedProvider,
        range: timeRange,
      },
    ],
    queryFn: ({ signal }) =>
      api<UsageStats>(
        `/api/analytics/usage/stats${buildUsageStatsQuery(
          {
            teamId: selectedTeam,
            apiKeyId: selectedApiKey,
            model: selectedModel,
            provider: selectedProvider,
          },
          timeRange,
        )}`,
        { signal },
      ),
  });

  const rows = usageQuery.data ?? NO_ROWS;
  const stats = statsQuery.data ?? NO_STATS;
  const loading = usageQuery.isPending || statsQuery.isPending;
  const error = (usageQuery.error ?? statsQuery.error)?.message ?? '';

  const rowTotals = useMemo(() => {
    let tokens = 0;
    let requests = 0;
    let cost = new Decimal(0);
    for (const r of rows) {
      tokens += r.input_tokens + r.output_tokens;
      requests += r.request_count;
      cost = cost.plus(new Decimal(r.total_cost));
    }
    return { tokens, requests, cost };
  }, [rows]);

  const displayedTokens = timeRange === 'mtd' ? rowTotals.tokens : stats.total_tokens;
  const displayedRequests = timeRange === 'mtd' ? rowTotals.requests : stats.total_requests;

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
      RANGE_OPTIONS.map((r) => ({
        value: r,
        label: t(`analyticsCosts.range_${r}`),
      })),
    [t],
  );

  // 按日期聚合 Token 趋势
  const chartData = useMemo(() => {
    const byDate = new Map<string, number>();
    for (const row of rows) {
      byDate.set(row.date, (byDate.get(row.date) ?? 0) + row.input_tokens + row.output_tokens);
    }
    return Array.from(byDate.entries())
      .sort(([a], [b]) => a.localeCompare(b))
      .map(([date, value]) => ({ label: date.slice(5), value }));
  }, [rows]);

  return (
    <div className="space-y-6">
      <PageHeader
        title={t('analyticsUsage.title')}
        description={t('analyticsUsage.subtitle')}
        actions={
          <SegmentedRange
            value={timeRange}
            options={rangeOptions}
            onChange={setTimeRange}
            label={t('analyticsCosts.rangeLabel')}
          />
        }
      />

      <FilterBar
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
                    to: '/analytics/costs',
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
                {t('analytics.viewKeyCosts')}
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

      <div className="grid gap-4 md:grid-cols-3">
        <Card>
          <CardHeader className="flex flex-row items-center justify-between pb-2">
            <CardTitle className="text-sm font-medium">
              {t('analyticsUsage.totalTokensToday')}
            </CardTitle>
            <Hash className="h-4 w-4 text-muted-foreground" />
          </CardHeader>
          <CardContent>
            <div className="text-2xl font-bold">
              {loading ? <Skeleton className="h-8 w-24" /> : displayedTokens.toLocaleString()}
            </div>
          </CardContent>
        </Card>
        <Card>
          <CardHeader className="flex flex-row items-center justify-between pb-2">
            <CardTitle className="text-sm font-medium">
              {t('analyticsUsage.totalRequestsToday')}
            </CardTitle>
            <BarChart3 className="h-4 w-4 text-muted-foreground" />
          </CardHeader>
          <CardContent>
            <div className="text-2xl font-bold">
              {loading ? <Skeleton className="h-8 w-24" /> : displayedRequests.toLocaleString()}
            </div>
          </CardContent>
        </Card>
        <Card>
          <CardHeader className="flex flex-row items-center justify-between pb-2">
            <CardTitle className="text-sm font-medium">{t('analyticsUsage.totalCost')}</CardTitle>
            <DollarSign className="h-4 w-4 text-muted-foreground" />
          </CardHeader>
          <CardContent>
            <div className="text-2xl font-bold">
              {loading ? <Skeleton className="h-8 w-24" /> : `$${rowTotals.cost.toFixed(4)}`}
            </div>
          </CardContent>
        </Card>
      </div>

      <Card>
        <CardHeader>
          <CardTitle className="text-base">{t('analyticsUsage.tokenUsageOverTime')}</CardTitle>
        </CardHeader>
        <CardContent>
          {loading ? (
            <Skeleton className="h-48 w-full" />
          ) : chartData.length === 0 ? (
            <div className="flex h-48 items-center justify-center text-muted-foreground">
              {t('analyticsUsage.noUsage')}
            </div>
          ) : (
            <ChartContainer config={TOKEN_TREND_CONFIG} className="aspect-auto h-48 w-full">
              <BarChart data={chartData} margin={{ top: 8, right: 8, bottom: 0, left: 0 }}>
                <CartesianGrid vertical={false} strokeOpacity={0.15} />
                <XAxis dataKey="label" tickLine={false} axisLine={false} fontSize={10} />
                <YAxis
                  tickLine={false}
                  axisLine={false}
                  fontSize={10}
                  tickFormatter={(v: number) =>
                    new Intl.NumberFormat('en', {
                      notation: 'compact',
                      maximumFractionDigits: 1,
                    }).format(v)
                  }
                  width={42}
                />
                <ChartTooltip
                  content={<ChartTooltipContent formatter={(v) => Number(v).toLocaleString()} />}
                />
                <Bar dataKey="value" fill="var(--color-value)" radius={[3, 3, 0, 0]} />
              </BarChart>
            </ChartContainer>
          )}
        </CardContent>
      </Card>

      {error && (
        <Alert variant="destructive">
          <AlertCircle className="h-4 w-4" />
          <AlertDescription>{error}</AlertDescription>
        </Alert>
      )}

      <Card>
        <CardHeader>
          <CardTitle className="text-base">{t('analyticsUsage.usageBreakdown')}</CardTitle>
        </CardHeader>
        <CardContent>
          {loading ? (
            <div className="space-y-3">
              {[...Array(4)].map((_, i) => (
                <div key={i} className="flex items-center gap-4">
                  <Skeleton className="h-4 w-32" />
                  <Skeleton className="h-4 w-20" />
                  <Skeleton className="h-4 w-20" />
                  <Skeleton className="h-4 w-20" />
                </div>
              ))}
            </div>
          ) : rows.length === 0 ? (
            <div className="flex flex-col items-center justify-center py-12 text-center">
              <BarChart3 className="h-10 w-10 text-muted-foreground mb-3" />
              <p className="text-sm text-muted-foreground">{t('analyticsUsage.noUsage')}</p>
            </div>
          ) : (
            <Table>
              <TableHeader>
                <TableRow>
                  <TableHead>{t('analyticsUsage.date')}</TableHead>
                  <TableHead>{t('analyticsUsage.model')}</TableHead>
                  <TableHead className="text-right">{t('analyticsUsage.requests')}</TableHead>
                  <TableHead className="text-right">{t('analyticsUsage.inputTokens')}</TableHead>
                  <TableHead className="text-right">{t('analyticsUsage.outputTokens')}</TableHead>
                  <TableHead className="text-right">{t('analyticsUsage.totalCost')}</TableHead>
                </TableRow>
              </TableHeader>
              <TableBody>
                {rows.map((row, i) => (
                  <TableRow key={`${row.date}-${row.model_id}-${i}`}>
                    <TableCell className="text-xs">{row.date}</TableCell>
                    <TableCell className="font-mono text-xs">
                      {row.model_id && row.model_id !== selectedModel ? (
                        <button
                          type="button"
                          onClick={() => setSelectedModel(row.model_id)}
                          title={t('analyticsUsage.clickToFilterModel')}
                          className="text-left font-mono text-xs text-foreground underline-offset-4 hover:text-primary hover:underline"
                        >
                          {row.model_id}
                        </button>
                      ) : (
                        row.model_id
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
                    <TableCell className="text-right">
                      ${new Decimal(row.total_cost).toFixed(4)}
                    </TableCell>
                  </TableRow>
                ))}
              </TableBody>
            </Table>
          )}
        </CardContent>
      </Card>
    </div>
  );
}
