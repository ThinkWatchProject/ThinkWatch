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
import { DollarSign, TrendingUp, TrendingDown, AlertCircle, Download, ChevronDown } from 'lucide-react';
import { Bar, BarChart, CartesianGrid, XAxis, YAxis } from 'recharts';
import { Alert, AlertDescription } from '@/components/ui/alert';
import { Button } from '@/components/ui/button';
import {
  ChartContainer,
  ChartTooltip,
  ChartTooltipContent,
  type ChartConfig,
} from '@/components/ui/chart';
import { api } from '@/lib/api';
import { toast } from 'sonner';
import { useTeams } from '@/hooks/use-teams';
import { useAnalyticsKeys } from '@/hooks/use-analytics-keys';
import { TeamFilter } from '@/components/filters/team-filter';
import { ApiKeyFilter } from '@/components/filters/api-key-filter';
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
  request_count: number;
  input_tokens: number;
  output_tokens: number;
  // Decimal string on the wire (CH `Decimal(18, 10)`). Kept as a
  // string in state so every sort / sum / display goes through
  // decimal.js instead of round-tripping through f64.
  total_cost: string;
}

type CostDimension = 'model' | 'api_key' | 'user' | 'cost_center' | 'provider';
const DIMENSION_OPTIONS: readonly CostDimension[] = ['model', 'api_key', 'user', 'cost_center', 'provider'] as const;
const MAX_DIMENSIONS = 2;

// `var(--color-cost)` resolves through ChartContainer to `var(--chart-2)`
// — the same accent the dashboard cost stat-card uses.
const COST_CHART_CONFIG = {
  cost: { label: 'Cost', color: 'var(--chart-2)' },
} satisfies ChartConfig;

type TimeRange = '24h' | '7d' | '30d' | 'mtd';
const TIME_RANGE_OPTIONS: readonly TimeRange[] = ['24h', '7d', '30d', 'mtd'] as const;

interface CostStats {
  total_cost_mtd: string;
  budget_usage_pct: number | null;
  // Period-scoped totals from the same `range` the chart is showing.
  // Wire format is a Decimal string (rust_decimal::serde::str on the
  // server) so JS never sees an f64. Both fields are optional because
  // older payloads / non-compare requests may omit them.
  total_cost?: string;
  prev_total_cost?: string;
}

/** Extract the display value for a dimension from a CostRow. */
function getDimensionValue(row: CostRow, dim: CostDimension): string {
  return row.dimensions[dim] ?? '—';
}

/** Query string for `/api/analytics/costs`; `extra` adds export-only params. */
function costsQueryString(
  teamId: string,
  apiKeyId: string,
  dimensions: CostDimension[],
  range: TimeRange,
  extra?: Record<string, string>,
): string {
  const params = new URLSearchParams();
  if (teamId) params.set('team_id', teamId);
  if (apiKeyId) params.set('api_key_id', apiKeyId);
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

  // Team & API Key 筛选
  const { teams } = useTeams();
  const [selectedTeam, setSelectedTeam] = useState<string>('');
  const selectedApiKey = search.api_key_id ?? '';
  const selectedDimensions = useMemo(() => parseGroupByParam(search.group_by), [search.group_by]);
  const timeRange: TimeRange = search.range ?? 'mtd';
  const [exporting, setExporting] = useState(false);
  const { keys: analyticsKeys } = useAnalyticsKeys(selectedTeam);

  const isSingleDimension = selectedDimensions.length === 1;

  const updateSearch = useCallback(
    (patch: { api_key_id?: string; range?: TimeRange; dimensions?: CostDimension[] }) => {
      const nextKey = patch.api_key_id !== undefined ? patch.api_key_id : selectedApiKey;
      const nextRange = patch.range ?? timeRange;
      const nextDims = patch.dimensions ?? selectedDimensions;
      const groupByStr = nextDims.join(',');
      void navigate({
        to: '/analytics/costs',
        search: {
          ...(nextKey ? { api_key_id: nextKey } : {}),
          ...(nextRange !== 'mtd' ? { range: nextRange } : {}),
          ...(groupByStr !== 'model' ? { group_by: groupByStr } : {}),
        },
        replace: true,
      });
    },
    [navigate, selectedApiKey, selectedDimensions, timeRange],
  );

  const setSelectedApiKey = useCallback(
    (apiKeyId: string) => updateSearch({ api_key_id: apiKeyId }),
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

  // Each filter combination is its own cache entry, so rapid toggling
  // (e.g. clicking time-range chips fast) can never let a stale response
  // overwrite the fresher numbers.
  const costsQuery = useQuery({
    queryKey: [
      'analytics',
      'costs',
      { team_id: selectedTeam, api_key_id: selectedApiKey, group_by: selectedDimensions, range: timeRange },
    ],
    queryFn: ({ signal }) =>
      api<{ items: CostRow[]; total: { request_count: number; input_tokens: number; output_tokens: number; total_cost: string } }>(
        `/api/analytics/costs${costsQueryString(selectedTeam, selectedApiKey, selectedDimensions, timeRange)}`,
        { signal },
      ),
  });
  const statsQuery = useQuery({
    queryKey: ['analytics', 'costs', 'stats', { team_id: selectedTeam, api_key_id: selectedApiKey, range: timeRange }],
    queryFn: ({ signal }) => {
      // Cost-stats endpoint accepts `range=24h|7d|30d` (anything else
      // — including `mtd` — falls back to 24h server-side). Forward the
      // page's range so the period total + delta match the chart, and
      // request `compare=true` to populate `prev_total_cost`.
      const statsParams = new URLSearchParams();
      if (selectedTeam) statsParams.set('team_id', selectedTeam);
      if (selectedApiKey) statsParams.set('api_key_id', selectedApiKey);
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
        `/api/analytics/costs${costsQueryString(selectedTeam, selectedApiKey, selectedDimensions, timeRange, { format: 'csv', limit: '1000' })}`,
        { credentials: 'include' },
      );
      if (!res.ok) throw new Error(`HTTP ${res.status}`);
      const blob = await res.blob();
      const url = URL.createObjectURL(blob);
      const a = document.createElement('a');
      a.href = url;
      // Override the server's Content-Disposition filename with one
      // that captures the *selected dimensions* — the server only
      // knows the time window. curl users get the server fallback;
      // browser users get this richer name.
      a.download = `costs-${selectedDimensions.join('-')}-${new Date().toISOString().slice(0, 10)}.csv`;
      document.body.appendChild(a);
      a.click();
      a.remove();
      URL.revokeObjectURL(url);
    } catch (err) {
      toast.error(t('analyticsCosts.exportFailed', { msg: err instanceof Error ? err.message : 'unknown' }));
    } finally {
      setExporting(false);
    }
  }, [selectedTeam, selectedApiKey, selectedDimensions, timeRange, t]);

  // Chart: top N rows by cost for single-dimension mode. Sort via
  // Decimal so extreme values don't get compared as f64. The full
  // label is kept on `fullLabel` for the tooltip — `label` is the
  // YAxis-visible truncation so a long `huggingface/google/...` slug
  // doesn't blow up the axis gutter.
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
          // Recharts wants a Number for the bar value; Decimal stays
          // source of truth elsewhere on this page.
          cost: new Decimal(row.total_cost).toNumber(),
        };
      });
  }, [rows, isSingleDimension, selectedDimensions]);

  const totalCost = useMemo(
    () =>
      rows.reduce(
        (sum, r) => sum.plus(new Decimal(r.total_cost)),
        new Decimal(0),
      ),
    [rows],
  );
  const budgetPct = stats.budget_usage_pct ?? 0;

  // Period-scoped total + delta vs. the previous equal-length window.
  // MTD has its own card already, so the period card only renders for
  // 24h / 7d / 30d. Everything stays in `Decimal` so the precision
  // story matches the rest of the page.
  const showPeriodCard = timeRange !== 'mtd';
  const periodTotal = useMemo(
    () =>
      stats.total_cost != null ? new Decimal(stats.total_cost) : null,
    [stats.total_cost],
  );
  const periodDeltaPct = useMemo(() => {
    if (!periodTotal || stats.prev_total_cost == null) return null;
    const prev = new Decimal(stats.prev_total_cost);
    // Avoid divide-by-zero; the hint is irrelevant when there was no
    // prior spend to compare against.
    if (prev.isZero()) return null;
    return periodTotal.minus(prev).dividedBy(prev).times(100);
  }, [periodTotal, stats.prev_total_cost]);

  // ---- Pivot table data (2-dimension mode) ----
  const pivotData = useMemo(() => {
    if (isSingleDimension || selectedDimensions.length < 2) return null;

    const [rowDim, colDim] = selectedDimensions;
    const rowKeysSet = new Set<string>();
    const colKeysSet = new Set<string>();
    const cellMap = new Map<string, Decimal>();

    for (const row of rows) {
      const rk = getDimensionValue(row, rowDim);
      const ck = getDimensionValue(row, colDim);
      rowKeysSet.add(rk);
      colKeysSet.add(ck);
      const key = `${rk}\0${ck}`;
      const prev = cellMap.get(key) ?? new Decimal(0);
      cellMap.set(key, prev.plus(new Decimal(row.total_cost)));
    }

    const rowKeys = [...rowKeysSet].sort();
    const colKeys = [...colKeysSet].sort();

    // Row totals
    const rowTotals = new Map<string, Decimal>();
    for (const rk of rowKeys) {
      let sum = new Decimal(0);
      for (const ck of colKeys)
        sum = sum.plus(cellMap.get(`${rk}\0${ck}`) ?? new Decimal(0));
      rowTotals.set(rk, sum);
    }

    // Column totals
    const colTotals = new Map<string, Decimal>();
    for (const ck of colKeys) {
      let sum = new Decimal(0);
      for (const rk of rowKeys)
        sum = sum.plus(cellMap.get(`${rk}\0${ck}`) ?? new Decimal(0));
      colTotals.set(ck, sum);
    }

    const grandTotal = [...rowTotals.values()].reduce(
      (a, b) => a.plus(b),
      new Decimal(0),
    );

    return { rowDim, colDim, rowKeys, colKeys, cellMap, rowTotals, colTotals, grandTotal };
  }, [rows, isSingleDimension, selectedDimensions]);

  return (
    <div className="space-y-6">
      <div className="flex items-center justify-between">
        <div>
          <h1 className="text-2xl font-semibold tracking-tight">{t('analyticsCosts.title')}</h1>
          <p className="text-muted-foreground">{t('analyticsCosts.subtitle')}</p>
        </div>
        <div className="flex items-center gap-2">
          {/* Time range selector */}
          <div
            role="radiogroup"
            aria-label={t('analyticsCosts.rangeLabel')}
            className="inline-flex items-center gap-0.5 rounded-md border bg-muted/30 p-0.5 text-xs"
          >
            {TIME_RANGE_OPTIONS.map((r) => (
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

          {/* Dimension picker — dropdown + badge chips */}
          <DropdownMenu>
            <DropdownMenuTrigger asChild>
              <Button variant="outline" size="sm" className="gap-1.5">
                {t('analyticsCosts.groupBy')}
                <span className="inline-flex items-center gap-1">
                  {selectedDimensions.map((dim, idx) => (
                    <Badge key={dim} variant="secondary" className="gap-0.5 text-[10px] leading-none">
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
          <Button variant="outline" size="sm" disabled={exporting || rows.length === 0} onClick={handleExport}>
            <Download className="mr-1.5 h-3.5 w-3.5" />
            {t('analyticsCosts.export')}
          </Button>
          <ApiKeyFilter keys={analyticsKeys} value={selectedApiKey} onChange={setSelectedApiKey} />
          <TeamFilter teams={teams} value={selectedTeam} onChange={setSelectedTeam} />
        </div>
      </div>

      <div className={`grid gap-4 ${showPeriodCard ? 'md:grid-cols-2' : 'md:grid-cols-1'}`}>
        {/* MTD cost + (when configured) budget progress in one card.
            Empty-budget accounts get the lighter, single-stat shape;
            once a monthly cap is wired in role constraints, the
            progress bar materialises in the same slot. */}
        <Card>
          <CardHeader className="flex flex-row items-center justify-between pb-2">
            <CardTitle className="text-sm font-medium">{t('analyticsCosts.totalCostMtd')}</CardTitle>
            <DollarSign className="h-4 w-4 text-muted-foreground" />
          </CardHeader>
          <CardContent>
            <div className="text-2xl font-bold">
              {loading ? <Skeleton className="h-8 w-24" /> : `$${new Decimal(stats.total_cost_mtd).toFixed(2)}`}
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
                {t('analyticsCosts.period.title', { range: t(`analyticsCosts.range_${timeRange}`) })}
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
                        ? t('analyticsCosts.period.deltaDown', { pct: periodDeltaPct.abs().toFixed(1) })
                        : t('analyticsCosts.period.deltaUp', { pct: periodDeltaPct.toFixed(1) })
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

      {/* Bar chart -- only shown for single-dimension mode. Horizontal
          layout so long labels like `huggingface/google/gemma-4-3b-it`
          stay readable along the Y axis instead of stacking + overlapping
          under vertical bars. */}
      {isSingleDimension && (
        <Card>
          <CardHeader>
            {/* The chart follows the selected grouping, so its title has
                to as well — it read "Cost by Model" even when the rows
                below were grouped by user. */}
            <CardTitle className="text-base">
              {t('analyticsCosts.costByDimension', {
                dimension: t(`analyticsCosts.group.${selectedDimensions[0]}`),
              })}
            </CardTitle>
          </CardHeader>
          <CardContent>
            {loading ? (
              <Skeleton className="h-48 w-full" />
            ) : chartData.length === 0 ? (
              <div className="flex h-48 items-center justify-center text-muted-foreground">{t('analyticsCosts.noCosts')}</div>
            ) : (
              <ChartContainer
                config={COST_CHART_CONFIG}
                className="aspect-auto w-full"
                // Per-row height + breathing room; 36 px / bar lines
                // up with the YAxis tick spacing recharts picks by
                // default and keeps a 2-bar chart from collapsing into
                // one fat slab.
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
                        // Show the full (untruncated) label in the
                        // tooltip — the YAxis tick truncates to ~24
                        // chars so the gutter doesn't blow up.
                        labelFormatter={(_, payload) =>
                          payload?.[0]?.payload?.fullLabel ?? ''
                        }
                        formatter={(v) => `$${Number(v).toFixed(4)}`}
                      />
                    }
                  />
                  <Bar dataKey="cost" fill="var(--color-cost)" radius={[0, 3, 3, 0]} />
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
            /* ---------- Single-dimension: original flat table ---------- */
            <Table>
              <TableHeader>
                <TableRow>
                  <TableHead>{t(`analyticsCosts.group.${selectedDimensions[0]}`)}</TableHead>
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
                  const label = getDimensionValue(row, selectedDimensions[0]);
                  return (
                    <TableRow key={label}>
                      <TableCell className="font-mono text-xs">{label}</TableCell>
                      <TableCell className="text-right">{row.request_count.toLocaleString()}</TableCell>
                      <TableCell className="text-right">{row.input_tokens.toLocaleString()}</TableCell>
                      <TableCell className="text-right">{row.output_tokens.toLocaleString()}</TableCell>
                      <TableCell className="text-right">${cost.toFixed(4)}</TableCell>
                      <TableCell className="text-right">{pct.toFixed(1)}%</TableCell>
                    </TableRow>
                  );
                })}
              </TableBody>
            </Table>
          ) : pivotData ? (
            /* ---------- Two-dimension: pivot table ---------- */
            <div className="overflow-x-auto">
              <Table>
                <TableHeader>
                  <TableRow>
                    <TableHead>
                      {t(`analyticsCosts.group.${pivotData.rowDim}`)} / {t(`analyticsCosts.group.${pivotData.colDim}`)}
                    </TableHead>
                    {pivotData.colKeys.map((ck) => (
                      <TableHead key={ck} className="text-right font-mono text-xs">
                        {ck}
                      </TableHead>
                    ))}
                    <TableHead className="text-right font-semibold">{t('analyticsCosts.pivotTotal')}</TableHead>
                  </TableRow>
                </TableHeader>
                <TableBody>
                  {pivotData.rowKeys.map((rk) => (
                    <TableRow key={rk}>
                      <TableCell className="font-mono text-xs">{rk}</TableCell>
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
                  ))}
                  {/* Column totals row */}
                  <TableRow className="border-t-2">
                    <TableCell className="font-semibold">{t('analyticsCosts.pivotTotal')}</TableCell>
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
