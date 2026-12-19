import { useState } from 'react';
import { Area, AreaChart, ResponsiveContainer, Tooltip } from 'recharts';
import { useMutation, useQuery, useQueryClient } from '@tanstack/react-query';
import { useTranslation } from 'react-i18next';
import { ArrowDown, ArrowUp, ChevronLeft, ChevronRight, Columns3, FileText, Search } from 'lucide-react';
import { Section } from '@/components/dashboard/section';
import { Badge } from '@/components/ui/badge';
import { Card } from '@/components/ui/card';
import {
  Table,
  TableBody,
  TableCell,
  TableFooter,
  TableHead,
  TableHeader,
  TableRow,
} from '@/components/ui/table';
import { Button } from '@/components/ui/button';
import { Input } from '@/components/ui/input';
import { Sheet, SheetContent, SheetDescription, SheetHeader, SheetTitle } from '@/components/ui/sheet';
import {
  DropdownMenu,
  DropdownMenuTrigger,
  DropdownMenuContent,
  DropdownMenuCheckboxItem,
} from '@/components/ui/dropdown-menu';
import { api, apiPatch, hasPermission } from '@/lib/api';
import { cn } from '@/lib/utils';
import { chatgptPlanLabel, type Provider, type ProviderStatusSummary } from '../gateway/provider-types';
import {
  amount,
  display,
  drillPatch,
  type Counts,
  type Dimension,
  type Group,
  type Metric,
  type Filters,
} from './statistics';

const defaultHidden: Column[] = ['input', 'output', 'read', 'written', 'cache'];
const columns = [
  'requests',
  'input',
  'output',
  'read',
  'written',
  'tokens',
  'cost',
  'success',
  'latency',
  'cache',
] as const;
type Column = (typeof columns)[number];
function value(r: Counts, k: Column) {
  return k === 'input' || k === 'output' || k === 'read' || k === 'written' ? r[k] : amount(r, k);
}
function formatColumn(r: Counts, k: Column) {
  return k === 'input' || k === 'output' || k === 'read' || k === 'written'
    ? display(r[k], 'tokens', true)
    : display(amount(r, k), k, k === 'tokens');
}

function Subscription({ provider }: { provider: Provider }) {
  const { t } = useTranslation();
  const qc = useQueryClient();
  const cents = provider.config_json?.monthly_usd_cents;
  const [editing, setEditing] = useState(false);
  const [price, setPrice] = useState(cents != null ? (cents / 100).toFixed(2) : '');
  const save = useMutation({
    mutationFn: () =>
      apiPatch('/api/admin/providers/' + provider.id, {
        monthly_usd_cents: price === '' ? null : Math.round(Number(price) * 100),
      }),
    onSuccess: async () => {
      await qc.invalidateQueries({ queryKey: ['admin', 'providers'] });
      setEditing(false);
    },
  });
  return (
    <div className="space-y-2 rounded-xl border p-4 text-sm">
      <div className="flex items-center justify-between gap-2">
        <span>{t('stats.monthly')}</span>
        {!editing && (
          <>
            <strong className="ml-auto tabular-nums">
              {cents == null ? '—' : display(cents / 100, 'cost')}
            </strong>
            {hasPermission('providers:update') && (
              <Button size="sm" variant="ghost" onClick={() => setEditing(true)}>
                {t('common.edit')}
              </Button>
            )}
          </>
        )}
      </div>
      {editing && (
        <form
          className="flex items-center gap-2"
          onSubmit={(e) => {
            e.preventDefault();
            save.mutate();
          }}
        >
          <Input
            aria-label={t('stats.monthly')}
            placeholder="USD"
            type="number"
            min="0"
            step="0.01"
            max="1000000"
            value={price}
            onChange={(e) => setPrice(e.target.value)}
          />
          <Button type="submit" disabled={save.isPending}>
            {t('common.save')}
          </Button>
          <Button
            type="button"
            variant="outline"
            onClick={() => {
              setPrice(cents == null ? '' : String(cents / 100));
              setEditing(false);
            }}
          >
            {t('common.cancel')}
          </Button>
        </form>
      )}
      {save.error && (
        <p role="alert" className="text-destructive">
          {save.error.message}
        </p>
      )}
      <p className="text-xs leading-5 text-muted-foreground">{t('stats.priceNote')}</p>
    </div>
  );
}

function ProviderDetail({
  provider,
  group,
  metric,
  close,
  drill,
  logs,
}: {
  provider?: Provider;
  group: Group;
  metric: Metric;
  close: () => void;
  drill: () => void;
  logs?: () => void;
}) {
  const { t } = useTranslation();
  const status = useQuery({
    queryKey: ['admin', 'providers', 'status-summary', 'live'],
    queryFn: ({ signal }) => api<ProviderStatusSummary[]>('/api/admin/providers/status-summary', { signal }),
    enabled: !!provider,
    refetchInterval: 30000,
  });
  const live = provider ? status.data?.find((x) => x.provider_id === provider.id) : undefined;
  const meta = live?.account_meta ?? provider?.config_json?.account_meta;
  const chatgpt = provider?.provider_type === 'chatgpt';
  return (
    <Sheet
      open
      onOpenChange={(open) => {
        if (!open) close();
      }}
    >
      <SheetContent className="w-full gap-5 overflow-y-auto p-6 sm:max-w-md">
        <SheetHeader className="p-0 pr-5">
          <SheetTitle className="break-all">
            {group.name}{' '}
            {chatgpt && (
              <Badge variant="secondary" className="ml-1">
                {chatgptPlanLabel(meta?.plan) ?? 'ChatGPT'}
              </Badge>
            )}
          </SheetTitle>
          <SheetDescription>{meta?.email ?? provider?.display_name ?? t('stats.details')}</SheetDescription>
        </SheetHeader>
        {live?.subscription?.windows.length ? (
          <div className="space-y-3">
            <h3 className="text-sm font-medium">
              {t('stats.liveQuota')}{' '}
              <span className="ml-1 text-xs text-muted-foreground">
                {live.fetched_at_ms ? new Date(live.fetched_at_ms).toLocaleString() : ''}
              </span>
            </h3>
            {live.subscription.windows.map((w) => (
              <div key={w.window}>
                <div className="mb-1.5 flex justify-between text-xs">
                  <span>{w.window}</span>
                  <span>{w.used_percent.toFixed(1)}%</span>
                </div>
                <div className="h-1.5 overflow-hidden rounded bg-muted">
                  <div
                    className={cn('h-full rounded', w.used_percent >= 100 ? 'bg-destructive' : 'bg-primary')}
                    style={{ width: Math.max(0, Math.min(100, w.used_percent)) + '%' }}
                  />
                </div>
              </div>
            ))}
          </div>
        ) : null}
        {group.points.size > 1 && (
          <Card className="shrink-0 gap-3 px-4">
            <h3 className="text-sm font-medium">
              {t('stats.trend', { metric: t(`stats.metric.${metric}`) })}
            </h3>
            <div className="h-24 text-xs">
              <ResponsiveContainer minWidth={0} width="100%" height="100%">
                <AreaChart
                  data={Array.from(group.points)
                    .sort(([a], [b]) => a - b)
                    .map(([time, r]) => ({
                      time: new Date(time * 1000).toISOString().slice(5, 16).replace('T', ' ') + ' UTC',
                      v: amount(r, metric),
                    }))}
                >
                  <Tooltip
                    labelFormatter={(_, rows) => rows[0]?.payload?.time ?? ''}
                    formatter={(n) => display(Number(n), metric)}
                    contentStyle={{
                      background: 'var(--popover)',
                      borderColor: 'var(--border)',
                      borderRadius: 8,
                    }}
                  />
                  <Area
                    type="monotone"
                    isAnimationActive={false}
                    name={t(`stats.metric.${metric}`)}
                    dataKey="v"
                    stroke="var(--primary)"
                    fill="var(--primary)"
                    fillOpacity={0.16}
                    strokeWidth={1.6}
                  />
                </AreaChart>
              </ResponsiveContainer>
            </div>
          </Card>
        )}
        <div className="divide-y rounded-xl border px-4">
          {(['requests', 'tokens', 'cost', 'success', 'latency', 'cache'] as const).map((m) => (
            <div key={m} className="flex justify-between gap-2 py-3 text-sm">
              <span className="text-muted-foreground">
                {chatgpt && m === 'cost' ? t('stats.equivalent') : t(`stats.metric.${m}`)}
              </span>
              <span className="font-medium tabular-nums">{display(amount(group.total, m), m)}</span>
            </div>
          ))}
        </div>
        {chatgpt && provider && <Subscription provider={provider} />}
        <div className="flex flex-wrap gap-2">
          <Button onClick={drill}>{t('stats.byModel')}</Button>
          {logs && (
            <Button variant="outline" onClick={logs}>
              <FileText />
              {t('nav.logExplorer')}
            </Button>
          )}
        </div>
      </SheetContent>
    </Sheet>
  );
}

interface Props {
  groups: Group[];
  total: Counts;
  dims: Dimension[];
  metric: Metric;
  onDrill: (p: Filters) => void;
  logs?: (p: Filters) => void;
  query: string;
  onQuery: (q: string) => void;
}
export function Details({ groups, total, dims, metric, onDrill, logs, query, onQuery }: Props) {
  const { t } = useTranslation();
  const [sort, setSort] = useState<{ column: Column; asc: boolean }>({
    column: metric,
    asc: metric === 'success',
  });
  const [hidden, setHidden] = useState<Column[]>(() => {
    try {
      const saved = localStorage.getItem('analytics.hiddenColumns');
      return saved === null ? defaultHidden : columns.filter((c) => saved.split(',').includes(c));
    } catch {
      return defaultHidden;
    }
  });
  function toggleColumn(c: Column, yes: boolean) {
    const next = yes ? hidden.filter((v) => v !== c) : [...hidden, c];
    setHidden(next);
    if (!yes && sort.column === c) setSort({ column: metric, asc: metric === 'success' });
    try {
      localStorage.setItem('analytics.hiddenColumns', next.join(','));
    } catch {
      /* Optional preference. */
    }
  }
  const [page, setPage] = useState(0);
  const [selected, setSelected] = useState<string>();
  const providerIndex = dims.indexOf('provider');
  const providers = useQuery({
    queryKey: ['admin', 'providers', 'live'],
    queryFn: ({ signal }) => api<Provider[]>('/api/admin/providers', { signal }),
    enabled: providerIndex >= 0 && hasPermission('providers:read'),
  });
  const lookup = (g: Group) =>
    hasPermission('providers:read')
      ? providers.data?.find((p) => p.name === g.ids[providerIndex])
      : undefined;
  const focused = groups.find((g) => g.key === selected);
  const label = (k: Column) =>
    k === 'input'
      ? t('stats.input')
      : k === 'output'
        ? t('stats.output')
        : k === 'read'
          ? t('stats.read')
          : k === 'written'
            ? t('stats.written')
            : t(`stats.metric.${k}`);
  const visible = columns.filter((c) => !hidden.includes(c) || c === metric);
  const sorted = [...groups].sort((a, b) => {
    const x = value(a.total, sort.column),
      y = value(b.total, sort.column);
    return x == null ? (y == null ? 0 : 1) : y == null ? -1 : (x - y) * (sort.asc ? 1 : -1);
  });
  const pages = Math.max(1, Math.ceil(sorted.length / 10)),
    current = Math.min(page, pages - 1);
  const shareMetric = ['requests', 'tokens', 'cost'].includes(metric) ? metric : 'requests';
  const base = amount(total, shareMetric);
  const drill = (g: Group) => drillPatch(dims, g.ids);
  const canLink = (g: Group) => !!logs && Object.keys(drill(g)).length === dims.length;
  return (
    <Section
      className="min-w-0"
      eyebrow={t('stats.details') + ' · ' + groups.length}
      action={
        <div className="flex items-center gap-2">
          <label className="relative">
            <Search className="absolute top-2 left-2.5 size-4 text-muted-foreground" />
            <Input
              value={query}
              onChange={(e) => {
                onQuery(e.target.value);
                setPage(0);
              }}
              placeholder={t('common.search')}
              className="h-8 w-28 pl-8 text-xs sm:w-48"
            />
          </label>
          <DropdownMenu>
            <DropdownMenuTrigger asChild>
              <Button size="icon" variant="outline" aria-label={t('stats.columns')}>
                <Columns3 />
              </Button>
            </DropdownMenuTrigger>
            <DropdownMenuContent align="end">
              {columns.map((c) => (
                <DropdownMenuCheckboxItem
                  key={c}
                  checked={visible.includes(c)}
                  disabled={c === metric}
                  onSelect={(e) => e.preventDefault()}
                  onCheckedChange={(yes) => toggleColumn(c, yes)}
                >
                  {label(c)}
                </DropdownMenuCheckboxItem>
              ))}
            </DropdownMenuContent>
          </DropdownMenu>
        </div>
      }
    >
      <Card className="gap-0 py-0">
        <Table className="text-right tabular-nums">
          <TableHeader className="bg-card text-xs">
            <TableRow>
              <TableHead className="text-left">
                {dims.map((d) => t(`stats.group.${d}`)).join(' / ')}
              </TableHead>
              {visible.map((c) => (
                <TableHead
                  key={c}
                  aria-sort={sort.column === c ? (sort.asc ? 'ascending' : 'descending') : 'none'}
                  className="text-right"
                >
                  <button
                    className="inline-flex items-center gap-1"
                    onClick={() => {
                      setSort({ column: c, asc: sort.column === c && !sort.asc });
                      setPage(0);
                    }}
                  >
                    {label(c)}
                    {sort.column === c && (sort.asc ? <ArrowUp size={13} /> : <ArrowDown size={13} />)}
                  </button>
                </TableHead>
              ))}
              <TableHead className="min-w-32 text-right">
                {t('stats.share', { metric: t(`stats.metric.${shareMetric}`) })}
              </TableHead>
              {logs && <TableHead className="pr-4 text-right">{t('nav.logs')}</TableHead>}
            </TableRow>
          </TableHeader>
          <TableBody>
            {sorted.slice(current * 10, current * 10 + 10).map((g) => {
              const p = lookup(g),
                plan =
                  p?.provider_type === 'chatgpt' ? chatgptPlanLabel(p.config_json?.account_meta?.plan) : null;
              const part = amount(g.total, shareMetric);
              const share = base && part !== null ? (part * 100) / base : null;
              return (
                <TableRow key={g.key}>
                  <TableCell className="text-left">
                    <div className="flex items-center gap-2">
                      <button
                        title={g.name}
                        disabled={!Object.keys(drill(g)).length}
                        className="max-w-56 truncate font-medium enabled:cursor-pointer enabled:hover:underline"
                        onClick={() => (providerIndex >= 0 ? setSelected(g.key) : onDrill(drill(g)))}
                      >
                        {g.name}
                      </button>
                      {plan && (
                        <Badge variant="secondary" className="text-[10px]">
                          {plan}
                        </Badge>
                      )}
                    </div>
                  </TableCell>
                  {visible.map((c) => (
                    <TableCell
                      key={c}
                      className={cn(c === metric && 'font-medium')}
                      title={String(value(g.total, c) ?? '—')}
                    >
                      {formatColumn(g.total, c)}
                    </TableCell>
                  ))}
                  <TableCell>
                    <div className="flex items-center gap-2">
                      <div className="h-1.5 min-w-10 flex-1 rounded bg-muted">
                        <div className="h-full rounded bg-primary" style={{ width: (share ?? 0) + '%' }} />
                      </div>
                      <span className="w-12">{share !== null ? share.toFixed(1) + '%' : '—'}</span>
                    </div>
                  </TableCell>
                  {logs && (
                    <TableCell className="pr-4">
                      {canLink(g) && (
                        <Button
                          variant="ghost"
                          size="icon-sm"
                          aria-label={t('nav.logExplorer') + ' ' + g.name}
                          onClick={() => logs(drill(g))}
                        >
                          <FileText />
                        </Button>
                      )}
                    </TableCell>
                  )}
                </TableRow>
              );
            })}
          </TableBody>
          {groups.length > 0 && (
            <TableFooter>
              <TableRow>
                <TableCell className="text-left">{t('stats.total')}</TableCell>
                {visible.map((c) => (
                  <TableCell key={c}>{formatColumn(total, c)}</TableCell>
                ))}
                <TableCell>{base ? '100%' : '—'}</TableCell>
                {logs && <TableCell />}
              </TableRow>
            </TableFooter>
          )}
        </Table>
        {!groups.length && (
          <div className="p-6 text-center text-sm text-muted-foreground">{t('common.noResults')}</div>
        )}
        {pages > 1 && (
          <div className="flex items-center justify-end gap-3 p-3 text-xs">
            <Button
              size="icon-sm"
              variant="outline"
              disabled={!current}
              aria-label={t('stats.prev')}
              onClick={() => setPage(current - 1)}
            >
              <ChevronLeft />
            </Button>
            {current + 1} / {pages}
            <Button
              size="icon-sm"
              variant="outline"
              disabled={current === pages - 1}
              aria-label={t('stats.next')}
              onClick={() => setPage(current + 1)}
            >
              <ChevronRight />
            </Button>
          </div>
        )}
      </Card>
      {focused && (
        <ProviderDetail
          provider={lookup(focused)}
          group={focused}
          metric={metric}
          close={() => setSelected(undefined)}
          drill={() => {
            setSelected(undefined);
            onDrill(drill(focused));
          }}
          logs={canLink(focused) ? () => logs?.(drill(focused)) : undefined}
        />
      )}
    </Section>
  );
}
