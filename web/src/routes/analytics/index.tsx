import { useMemo, useState } from 'react';
import { useQuery } from '@tanstack/react-query';
import { useNavigate, useSearch } from '@tanstack/react-router';
import { useTranslation } from 'react-i18next';
import {
  CalendarDays,
  Check,
  ChevronDown,
  Download,
  RefreshCw,
  SlidersHorizontal,
  UserRound,
} from 'lucide-react';
import { PageHeader } from '@/components/layout/page-header';
import { SegmentedRange } from '@/components/filters/segmented-range';
import { Input } from '@/components/ui/input';
import { Button } from '@/components/ui/button';
import { Popover, PopoverContent, PopoverTrigger } from '@/components/ui/popover';
import {
  DropdownMenu,
  DropdownMenuContent,
  DropdownMenuTrigger,
  DropdownMenuItem,
  DropdownMenuCheckboxItem,
  DropdownMenuLabel,
  DropdownMenuSeparator,
} from '@/components/ui/dropdown-menu';
import { FilterBar } from '@/components/filters/filter-bar';
import { useAnalyticsKeys } from '@/hooks/use-analytics-keys';
import { useAnalyticsFilters } from '@/hooks/use-analytics-filters';
import { useAnalyticsFilterFields } from '@/hooks/use-analytics-filter-fields';
import { api, hasPermission } from '@/lib/api';
import { cn } from '@/lib/utils';
import type { TeamSummary } from '@/lib/types';
import { MetricCards, Trend, Composition } from './charts';
import { Details } from './details';
import {
  add,
  amount,
  empty,
  csv,
  dimensions,
  metrics,
  parseGroups,
  periods,
  periodBounds,
  statisticsUrl,
  summarize,
  validDates,
  logSearch,
  type Bucket,
  type Filters,
  type Search,
  type Metric,
  type Period,
} from './statistics';

const noData: Bucket[] = [];
function initialRange(): Period {
  try {
    return periods.find((r) => r !== 'custom' && r === localStorage.getItem('analytics.period')) ?? '7d';
  } catch {
    return '7d';
  }
}
function initialMetrics(): Metric[] {
  const fallback = metrics.slice(0, 4);
  try {
    const saved = localStorage.getItem('analytics.cards')?.split(',');
    const list = metrics.filter((m) => saved?.includes(m));
    return list.length ? list : fallback;
  } catch {
    return fallback;
  }
}
function remember(key: string, value: string) {
  try {
    localStorage.setItem('analytics.' + key, value);
  } catch {
    /* Storage is optional. */
  }
}
function Dates({
  range,
  from,
  to,
  change,
}: {
  range: Period;
  from: number;
  to: number;
  change: (s: Search) => void;
}) {
  const { t } = useTranslation();
  const iso = (v: number) => new Date(v * 1000).toISOString().slice(0, 10);
  const [open, setOpen] = useState(false);
  const [start, setStart] = useState(iso(from)),
    [end, setEnd] = useState(iso(to - 1));
  return (
    <div className="flex flex-wrap items-center gap-2">
      <SegmentedRange<Period>
        value={range}
        label={t('dashboard.rangeLabel')}
        className="h-auto min-h-8 flex-wrap max-sm:[&_button]:px-1.5 max-[380px]:grid max-[380px]:w-full max-[380px]:grid-cols-3"
        options={periods
          .filter((r) => r !== 'custom')
          .map((value) => ({ value, label: t(`stats.period.${value}`) }))}
        onChange={(next) => {
          remember('period', next);
          change({ range: next, start: undefined, end: undefined, interval: undefined });
        }}
      />
      <Popover open={open} onOpenChange={setOpen}>
        <PopoverTrigger asChild>
          <Button
            variant="outline"
            className={cn('text-xs font-normal', range === 'custom' && 'border-primary/60')}
          >
            <CalendarDays />
            {iso(from)} — {iso(to - 1)}
            <span className="text-muted-foreground">UTC</span>
          </Button>
        </PopoverTrigger>
        <PopoverContent align="start" className="w-64 space-y-3">
          <h3 className="text-sm font-medium">{t('stats.custom')} · UTC</h3>
          <Input
            type="date"
            className="dark:scheme-dark"
            aria-label={t('stats.start')}
            value={start}
            onChange={(e) => setStart(e.target.value)}
          />
          <Input
            type="date"
            className="dark:scheme-dark"
            aria-label={t('stats.end')}
            value={end}
            onChange={(e) => setEnd(e.target.value)}
          />
          {!validDates(start, end) && <p className="text-xs text-destructive">{t('stats.limit')}</p>}
          <Button
            className="w-full"
            disabled={!validDates(start, end)}
            onClick={() => {
              change({ range: 'custom', start, end, interval: undefined });
              setOpen(false);
            }}
          >
            {t('common.confirm')}
          </Button>
        </PopoverContent>
      </Popover>
    </div>
  );
}

export function UsagePage() {
  const { t, i18n } = useTranslation();
  const s = useSearch({ from: '/analytics/usage' });
  const navigate = useNavigate();
  const [savedRange] = useState(initialRange);
  const [cards, setCards] = useState(initialMetrics);
  const [now, setNow] = useState(() => Date.now());
  const [query, setQuery] = useState('');
  const range = s.range ?? savedRange;
  const { from, to } = periodBounds(range, s.start, s.end, now);
  const interval = s.interval ?? (to - from <= 7 * 86400 ? 'hour' : 'day');
  const metric = s.metric ?? 'tokens';
  const visible = metrics.filter((m) => m === metric || cards.includes(m));
  const canTeams = hasPermission('teams:read');
  const options = dimensions.filter((d) => d !== 'team' || canTeams);
  const selected = parseGroups(s.group_by).filter((d) => options.includes(d));
  const dims = selected.length ? selected : parseGroups();
  const group = dims.join(',');
  function change(patch: Search) {
    if (!patch.metric && !patch.interval) setQuery('');
    void navigate({ to: '/analytics/usage', search: { ...s, range, ...patch } });
  }
  const { keys } = useAnalyticsKeys(s.team_id ?? '');
  const teams = useQuery({
    queryKey: ['admin', 'teams', 'analytics'],
    enabled: canTeams,
    queryFn: ({ signal }) => api<TeamSummary[]>('/api/admin/teams', { signal }),
  });
  const { models, providers } = useAnalyticsFilters(range, s.team_id ?? '', from, to);
  const filters = useAnalyticsFilterFields({
    apiKeyId: s.api_key_id ?? '',
    teamId: s.team_id ?? '',
    model: s.model ?? '',
    provider: s.provider ?? '',
    analyticsKeys: keys,
    teams: teams.data ?? [],
    models,
    providers,
    onApiKeyChange: (v) => change({ api_key_id: v || undefined }),
    onTeamChange: (v) => change({ team_id: v || undefined, user_id: undefined, api_key_id: undefined }),
    onModelChange: (v) => change({ model: v || undefined }),
    onProviderChange: (v) => change({ provider: v || undefined }),
  });
  const users = new Map(
    keys.flatMap((k) => (k.user_id ? [[k.user_id, k.user_email ?? k.user_id] as const] : [])),
  );
  const fields = [
    ...filters,
    {
      key: 'user_id',
      label: t('stats.group.user'),
      icon: <UserRound size={14} />,
      value: s.user_id ?? '',
      onChange: (v: string) => change({ user_id: v || undefined }),
      options: [...users].map(([value, label]) => ({ label, value })),
    },
  ];
  const url = statisticsUrl(s, from, to, interval, group);
  const stats = useQuery({
    queryKey: ['analytics', 'statistics', url],
    queryFn: ({ signal }) => api<Bucket[]>(url, { signal }),
    staleTime: 60000,
  });
  const budgetParams = new URLSearchParams();
  if (s.api_key_id) budgetParams.set('api_key_id', s.api_key_id);
  if (s.team_id) budgetParams.set('team_id', s.team_id);
  const budgetUrl = '/api/analytics/costs/stats?' + budgetParams;
  const budget = useQuery({
    queryKey: ['analytics', 'budget', budgetUrl],
    staleTime: 60000,
    enabled: metric === 'cost' && !s.model && !s.provider && !s.user_id && (!s.team_id || !!s.api_key_id),
    queryFn: ({ signal }) => api<{ budget_usage_pct: number | null }>(budgetUrl, { signal }),
  });
  const rows = stats.data ?? noData;
  const unknown = t('common.unknown');
  const summary = useMemo(
    () => summarize(rows, from, to, interval, unknown),
    [rows, from, to, interval, unknown],
  );
  const groups = useMemo(
    () =>
      [...summary.groups].sort((a, b) =>
        metric === 'success'
          ? (amount(a.total, metric) ?? Infinity) - (amount(b.total, metric) ?? Infinity)
          : (amount(b.total, metric) ?? -1) - (amount(a.total, metric) ?? -1),
      ),
    [summary, metric],
  );
  const shown = groups.filter((g) => g.name.toLowerCase().includes(query.trim().toLowerCase()));
  const subtotal = shown.reduce((total, g) => add(total, g.total), empty());
  function exportRows() {
    const headers = [
      ...dims.map((d) => t(`stats.group.${d}`)),
      t('stats.metric.requests'),
      t('stats.input'),
      t('stats.output'),
      t('stats.read'),
      t('stats.written'),
      t('stats.metric.tokens'),
      t('stats.metric.cost') + ' (USD)',
      t('stats.unpriced'),
      t('stats.metric.success') + ' (%)',
      t('stats.metric.latency') + ' (ms)',
      t('stats.metric.cache') + ' (%)',
    ];
    const href = URL.createObjectURL(new Blob([csv(shown, headers)], { type: 'text/csv;charset=utf-8' }));
    const link = document.createElement('a');
    link.href = href;
    link.download = 'thinkwatch-' + group + '-' + new Date(from * 1000).toISOString().slice(0, 10) + '.csv';
    link.click();
    setTimeout(() => URL.revokeObjectURL(href), 1000);
  }
  function logs(patch: Filters) {
    void navigate({ to: '/logs', search: logSearch({ ...s, ...patch }, from, to) });
  }
  function refresh() {
    const next = Date.now();
    const bounds = periodBounds(range, s.start, s.end, next);
    if (bounds.to === to) void stats.refetch();
    if (budget.isEnabled) void budget.refetch();
    setNow(next);
  }
  return (
    <div className="flex min-w-0 flex-col gap-4 pb-4">
      <PageHeader
        title={t('nav.usage')}
        actions={
          <>
            {stats.dataUpdatedAt > 0 && (
              <span className="mr-1 hidden text-xs text-muted-foreground md:inline">
                {t('stats.updated')}{' '}
                {new Date(stats.dataUpdatedAt).toLocaleTimeString(i18n.language, { hour12: false })}
              </span>
            )}
            <Button
              variant="outline"
              size="icon"
              aria-label={t('common.refresh')}
              disabled={stats.isFetching}
              onClick={refresh}
            >
              <RefreshCw className={cn(stats.isFetching && 'animate-spin')} />
            </Button>
            <DropdownMenu>
              <DropdownMenuTrigger asChild>
                <Button variant="outline" aria-label={t('stats.cards')}>
                  <SlidersHorizontal />
                  <span className="hidden sm:inline">{t('stats.cards')}</span>
                </Button>
              </DropdownMenuTrigger>
              <DropdownMenuContent align="end">
                {metrics.map((m) => (
                  <DropdownMenuCheckboxItem
                    key={m}
                    checked={visible.includes(m)}
                    disabled={m === metric}
                    onSelect={(e) => e.preventDefault()}
                    onCheckedChange={(yes) => {
                      const next = yes ? [...visible, m] : visible.filter((v) => v !== m);
                      remember('cards', next.join(','));
                      setCards(next);
                    }}
                  >
                    {t(`stats.metric.${m}`)}
                  </DropdownMenuCheckboxItem>
                ))}
              </DropdownMenuContent>
            </DropdownMenu>
            <Button aria-label={t('stats.export')} onClick={exportRows} disabled={!shown.length}>
              <Download />
              <span className="hidden sm:inline">{t('stats.export')}</span>
            </Button>
          </>
        }
      />
      <FilterBar
        fields={fields}
        onClearAll={() =>
          change({
            api_key_id: undefined,
            user_id: undefined,
            team_id: undefined,
            model: undefined,
            provider: undefined,
          })
        }
        leading={<Dates key={range + from} range={range} from={from} to={to} change={change} />}
        trailing={
          <DropdownMenu>
            <DropdownMenuTrigger asChild>
              <Button variant="outline" className="text-xs">
                <span className="text-muted-foreground">{t('stats.groupBy')}</span>
                {dims.map((d) => t(`stats.group.${d}`)).join(' / ')}
                <ChevronDown />
              </Button>
            </DropdownMenuTrigger>
            <DropdownMenuContent align="end">
              {options.map((d) => (
                <DropdownMenuItem key={d} onSelect={() => change({ group_by: d })}>
                  {t(`stats.group.${d}`)}
                  {d === dims[0] && <Check className="ml-auto" />}
                </DropdownMenuItem>
              ))}
              <DropdownMenuSeparator />
              <DropdownMenuLabel>{t('stats.secondary')}</DropdownMenuLabel>
              {options
                .filter((d) => d !== dims[0])
                .map((d) => (
                  <DropdownMenuCheckboxItem
                    key={d}
                    checked={d === dims[1]}
                    onCheckedChange={(yes) => change({ group_by: yes ? dims[0] + ',' + d : dims[0] })}
                  >
                    {t(`stats.group.${d}`)}
                  </DropdownMenuCheckboxItem>
                ))}
            </DropdownMenuContent>
          </DropdownMenu>
        }
      />
      {stats.error && (
        <div role="alert" className="rounded-lg border border-destructive/40 p-4 text-sm text-destructive">
          {stats.error.message}
        </div>
      )}
      {stats.isPending ? (
        <div className="h-96 animate-pulse rounded-xl bg-muted" aria-label={t('common.loading')} />
      ) : (
        stats.data && (
          <>
            <MetricCards
              active={metric}
              visible={visible}
              summary={summary}
              onSelect={(m) => change({ metric: m })}
            />
            {metric === 'cost' && (
              <div className="text-xs text-muted-foreground">
                {t('stats.costNote')}{' '}
                {summary.total.unpriced > 0 && t('stats.unpriced') + ' ' + summary.total.unpriced}
                {budget.isEnabled && budget.data?.budget_usage_pct != null && (
                  <span className="ml-3">
                    {s.api_key_id ? t('stats.group.api_key') : t('stats.personal')} · {t('stats.budget')}{' '}
                    {budget.data.budget_usage_pct.toFixed(1)}%
                  </span>
                )}
              </div>
            )}
            {metric === 'success' && (
              <p className="text-xs text-muted-foreground">{t('stats.successNote')}</p>
            )}
            <div className="grid min-w-0 items-stretch gap-4 lg:grid-cols-[minmax(0,2.15fr)_minmax(270px,1fr)]">
              <Trend
                groups={groups}
                summary={summary}
                metric={metric}
                interval={interval}
                changeInterval={(unit) => change({ interval: unit })}
              />
              <Composition groups={groups} total={summary.total} metric={metric} />
            </div>
            <Details
              key={url + metric}
              groups={shown}
              total={subtotal}
              metric={metric}
              dims={dims}
              onDrill={(patch) => change({ ...patch, group_by: dims[0] === 'model' ? 'provider' : 'model' })}
              logs={hasPermission('logs:read_all') ? logs : undefined}
              query={query}
              onQuery={setQuery}
            />
          </>
        )
      )}
    </div>
  );
}
