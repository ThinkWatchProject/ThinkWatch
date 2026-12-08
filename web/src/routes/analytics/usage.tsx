import { useState, useMemo, useCallback } from 'react';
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
import { TeamFilter } from '@/components/filters/team-filter';
import { ApiKeyFilter } from '@/components/filters/api-key-filter';
import { Skeleton } from '@/components/ui/skeleton';

import Decimal from 'decimal.js';

interface UsageRow {
  date: string;
  model_id: string;
  request_count: number;
  input_tokens: number;
  output_tokens: number;
  // Decimal string on the wire (CH `Decimal(18, 10)`, serialized via
  // `rust_decimal::serde::str`). Keep it as a string in state so a
  // stray JS-number coercion can't downgrade to f64; lift to Decimal
  // only when we do math or format for display.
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

function buildUsageQuery(teamId: string, apiKeyId: string, range: UsageRange): string {
  const params = new URLSearchParams();
  if (teamId) params.set('team_id', teamId);
  if (apiKeyId) params.set('api_key_id', apiKeyId);
  if (range) params.set('range', range);
  const qs = params.toString();
  return qs ? `?${qs}` : '';
}

function buildUsageStatsQuery(teamId: string, apiKeyId: string, range: UsageRange): string {
  const params = new URLSearchParams();
  if (teamId) params.set('team_id', teamId);
  if (apiKeyId) params.set('api_key_id', apiKeyId);
  // `/api/analytics/usage/stats` 支持 24h / 7d / 30d；选中 mtd 时顶部卡片按下方 rows 精确汇总。
  params.set('range', range === 'mtd' ? '30d' : range);
  return `?${params.toString()}`;
}

// `var(--color-value)` resolves to `var(--chart-1)` once ChartContainer
// expands the config — matches the chart-1 color the dashboard
// stat-card sparklines use, so the analytics surface stays visually
// in family with the live dashboard.
const TOKEN_TREND_CONFIG = {
  value: { label: 'Tokens', color: 'var(--chart-1)' },
} satisfies ChartConfig;

export function UsagePage() {
  const { t } = useTranslation();
  const navigate = useNavigate();
  const search = useSearch({ from: '/analytics/usage' });

  // Team & API Key 筛选与时间范围
  const { teams } = useTeams();
  const [selectedTeam, setSelectedTeam] = useState<string>('');
  const selectedApiKey = search.api_key_id ?? '';
  const timeRange: UsageRange = search.range ?? '30d';
  const { keys: analyticsKeys } = useAnalyticsKeys(selectedTeam);

  const setSelectedApiKey = useCallback(
    (apiKeyId: string) => {
      void navigate({
        to: '/analytics/usage',
        search: {
          ...(apiKeyId ? { api_key_id: apiKeyId } : {}),
          ...(timeRange !== '30d' ? { range: timeRange } : {}),
        },
        replace: true,
      });
    },
    [navigate, timeRange],
  );

  const setTimeRange = useCallback(
    (nextRange: UsageRange) => {
      void navigate({
        to: '/analytics/usage',
        search: {
          ...(selectedApiKey ? { api_key_id: selectedApiKey } : {}),
          ...(nextRange !== '30d' ? { range: nextRange } : {}),
        },
        replace: true,
      });
    },
    [navigate, selectedApiKey],
  );

  const usageQuery = useQuery({
    queryKey: ['analytics', 'usage', { team_id: selectedTeam, api_key_id: selectedApiKey, range: timeRange }],
    queryFn: ({ signal }) =>
      api<UsageRow[]>(
        `/api/analytics/usage${buildUsageQuery(selectedTeam, selectedApiKey, timeRange)}`,
        { signal },
      ),
  });
  const statsQuery = useQuery({
    queryKey: [
      'analytics',
      'usage',
      'stats',
      { team_id: selectedTeam, api_key_id: selectedApiKey, range: timeRange },
    ],
    queryFn: ({ signal }) =>
      api<UsageStats>(
        `/api/analytics/usage/stats${buildUsageStatsQuery(selectedTeam, selectedApiKey, timeRange)}`,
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

  const selectedKeyMeta = useMemo(
    () => analyticsKeys.find((k) => k.id === selectedApiKey || k.lineage_id === selectedApiKey) ?? null,
    [analyticsKeys, selectedApiKey],
  );

  // Aggregate tokens by date for chart
  const chartData = useMemo(() => {
    const byDate = new Map<string, number>();
    for (const row of rows) {
      byDate.set(row.date, (byDate.get(row.date) ?? 0) + row.input_tokens + row.output_tokens);
    }
    return Array.from(byDate.entries())
      .sort(([a], [b]) => a.localeCompare(b))
      .map(([date, value]) => ({ label: date.slice(5), value })); // MM-DD
  }, [rows]);

  return (
    <div className="space-y-6">
      <div className="flex flex-wrap items-center justify-between gap-3">
        <div>
          <h1 className="text-2xl font-semibold tracking-tight">{t('analyticsUsage.title')}</h1>
          <p className="text-muted-foreground">{t('analyticsUsage.subtitle')}</p>
        </div>
        <div className="flex flex-wrap items-center gap-2">
          <div
            role="radiogroup"
            aria-label={t('analyticsCosts.rangeLabel')}
            className="inline-flex items-center gap-0.5 rounded-md border bg-muted/30 p-0.5 text-xs"
          >
            {RANGE_OPTIONS.map((r) => (
              <button
                key={r}
                type="button"
                role="radio"
                aria-checked={timeRange === r}
                onClick={() => setTimeRange(r)}
                className={`rounded px-2 py-1 font-medium transition-colors ${
                  timeRange === r
                    ? 'bg-background text-foreground shadow-sm'
                    : 'text-muted-foreground hover:text-foreground'
                }`}
              >
                {t(`analyticsCosts.range_${r}`)}
              </button>
            ))}
          </div>
          <ApiKeyFilter keys={analyticsKeys} value={selectedApiKey} onChange={setSelectedApiKey} />
          <TeamFilter teams={teams} value={selectedTeam} onChange={setSelectedTeam} />
        </div>
      </div>

      {selectedApiKey && (
        <div className="flex flex-wrap items-center justify-between gap-2 rounded-md border bg-muted/30 px-3 py-2 text-xs">
          <div className="flex items-center gap-2">
            <span className="text-muted-foreground">{t('analytics.filteredByKey')}</span>
            <span className="font-medium">
              {selectedKeyMeta
                ? `${selectedKeyMeta.name} (${selectedKeyMeta.key_prefix}…)`
                : selectedApiKey}
            </span>
          </div>
          <div className="flex items-center gap-2">
            <Button
              variant="ghost"
              size="sm"
              className="h-7 px-2 text-xs"
              onClick={() =>
                void navigate({
                  to: '/analytics/costs',
                  search: { api_key_id: selectedApiKey, range: timeRange },
                })
              }
            >
              {t('analytics.viewKeyCosts')}
              <ArrowRight className="ml-1 h-3 w-3" />
            </Button>
            {hasPermission('logs:read_all') && (
              <Button
                variant="ghost"
                size="sm"
                className="h-7 px-2 text-xs"
                onClick={() =>
                  void navigate({
                    to: '/logs',
                    search: { category: 'gateway', q: `api_key_id:${selectedApiKey}` },
                  })
                }
              >
                <ScrollText className="mr-1 h-3 w-3" />
                {t('analytics.viewKeyLogs')}
              </Button>
            )}
          </div>
        </div>
      )}

      <div className="grid gap-4 md:grid-cols-3">
        <Card>
          <CardHeader className="flex flex-row items-center justify-between pb-2">
            <CardTitle className="text-sm font-medium">{t('analyticsUsage.totalTokensToday')}</CardTitle>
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
            <CardTitle className="text-sm font-medium">{t('analyticsUsage.totalRequestsToday')}</CardTitle>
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
            <div className="flex h-48 items-center justify-center text-muted-foreground">{t('analyticsUsage.noUsage')}</div>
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
                    new Intl.NumberFormat('en', { notation: 'compact', maximumFractionDigits: 1 }).format(v)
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
                    <TableCell className="font-mono text-xs">{row.model_id}</TableCell>
                    <TableCell className="text-right">{row.request_count.toLocaleString()}</TableCell>
                    <TableCell className="text-right">{row.input_tokens.toLocaleString()}</TableCell>
                    <TableCell className="text-right">{row.output_tokens.toLocaleString()}</TableCell>
                    <TableCell className="text-right">${new Decimal(row.total_cost).toFixed(4)}</TableCell>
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
