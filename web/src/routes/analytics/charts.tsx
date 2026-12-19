import { useId, useState } from 'react';
import { ChartColumn, ChartNoAxesCombined, TrendingUp } from 'lucide-react';
import { Button } from '@/components/ui/button';
import { Card } from '@/components/ui/card';
import { Section } from '@/components/dashboard/section';
import { StatCard } from '@/components/dashboard/stat-cards';
import { Segmented } from '@/components/segmented';
import {
  Area,
  Bar,
  CartesianGrid,
  ComposedChart,
  Line,
  Pie,
  PieChart,
  ResponsiveContainer,
  Tooltip,
  XAxis,
  YAxis,
} from 'recharts';
import { useTranslation } from 'react-i18next';
import { cn } from '@/lib/utils';
import {
  add,
  amount,
  display,
  empty,
  type Counts,
  type Group,
  type Metric,
  type Summary,
} from './statistics';

// Neutral primary series. Only use colour to distinguish concurrent series.
const colors = [
  'var(--primary)',
  'color-mix(in oklab, #568db0 74%, var(--foreground))',
  'color-mix(in oklab, #539783 74%, var(--foreground))',
  'color-mix(in oklab, #b68e58 74%, var(--foreground))',
  'var(--muted-foreground)',
];

export function MetricCards({
  summary,
  active,
  visible,
  onSelect,
}: {
  summary: Summary;
  active: Metric;
  visible: Metric[];
  onSelect: (m: Metric) => void;
}) {
  const { t } = useTranslation();
  const points = [...summary.points.values()];
  const step = Math.ceil(points.length / 30) || 1;
  const samples = points
    .filter((_, i) => i % step === 0)
    .map((_, i) => points.slice(i * step, i * step + step).reduce(add, empty()));
  return (
    <div
      className={cn(
        'grid min-w-0 gap-3',
        visible.length === 1 ? 'grid-cols-1' : 'grid-cols-2',
        visible.length > 4 ? 'lg:grid-cols-3 2xl:flex' : 'lg:flex',
      )}
    >
      {visible.map((m) => {
        const v = amount(summary.total, m);
        const p = amount(summary.previous, m);
        const delta = v === null || !summary.previous.requests || !p ? null : ((v - p) * 100) / p;
        const change =
          delta === null
            ? undefined
            : (delta > 0 ? '↑' : delta < 0 ? '↓' : '') +
              (delta !== 0 && Math.abs(delta) < 0.05 ? '<0.05' : Math.abs(delta).toFixed(1)) +
              '%';
        const description = change
          ? `${t('stats.previous')} ${change} · ${t('dashboard.previousValuePrefix')} ${display(p, m)}`
          : t('stats.noPrevious');
        const label = t(`stats.metric.${m}`);
        const selected = m === active;
        return (
          <div
            key={m}
            className={cn(
              'relative min-w-0 flex-1 [--chart-1:var(--primary)] [--chart-2:var(--muted-foreground)]',
              '[&>[data-slot=card]]:h-full [&>[data-slot=card]]:justify-between',
              '[&_[data-slot=card-title]]:col-span-full [&_[data-slot=card-title]]:truncate [&_[data-slot=card-action]]:[grid-row:1]',
              'max-sm:[&_[data-slot=card-description]]:text-xs sm:[&_[data-slot=card-title]]:text-lg',
            )}
          >
            <StatCard
              label={label}
              value={v ?? 0}
              format={(value) => display(v === null ? null : value, m, m === 'tokens' || value > 999999)}
              delta={change}
              loading={false}
              chartIndex={selected ? 1 : 2}
              spark={samples.map((r) => amount(r, m)).filter((n): n is number => n !== null)}
            />
            <button
              type="button"
              aria-pressed={selected}
              aria-label={label}
              aria-description={description}
              title={`${label} · ${display(v, m)} · ${description}`}
              onClick={() => onSelect(m)}
              className="absolute inset-0 cursor-pointer rounded-xl outline-none transition-shadow hover:ring-1 hover:ring-foreground/40 focus-visible:ring-2 focus-visible:ring-ring aria-pressed:ring-1 aria-pressed:ring-foreground/70"
            />
          </div>
        );
      })}
    </div>
  );
}

export function Trend({
  metric,
  groups,
  summary,
  interval,
  changeInterval,
}: {
  metric: Metric;
  groups: Group[];
  summary: Summary;
  interval: 'hour' | 'day';
  changeInterval: (s: 'hour' | 'day') => void;
}) {
  const { t } = useTranslation();
  const [kind, setKind] = useState<'area' | 'bar' | 'line'>('area');
  const id = useId();
  const ratio = ['success', 'latency', 'cache'].includes(metric);
  const chart = ratio && kind === 'area' ? 'line' : kind;
  const top = groups.length > 5 ? groups.slice(0, 4) : groups;
  const series = top.map((g) => ({ name: g.name, points: g.points }));
  if (groups.length > top.length) {
    const rest = new Map<number, Counts>();
    for (const g of groups.slice(top.length))
      for (const [k, v] of g.points) rest.set(k, add(rest.get(k) ?? empty(), v));
    series.push({ name: t('stats.other'), points: rest });
  }
  const data = [...summary.points.keys()].map((bucket) => ({
    time: new Date(bucket * 1000).toISOString().slice(5, 16).replace('T', ' '),
    ...Object.fromEntries(
      series.map(({ points }, i) => ['s' + i, amount(points.get(bucket) ?? empty(), metric)]),
    ),
  }));
  return (
    <Section
      className="min-w-0"
      eyebrow={t('stats.trend', { metric: t(`stats.metric.${metric}`) })}
      action={
        <div className="flex shrink-0 items-center gap-2">
          <Segmented<'hour' | 'day'>
            size="sm"
            label={t('stats.trend', { metric: t(`stats.metric.${metric}`) })}
            value={interval}
            options={(['hour', 'day'] as const).map((value) => ({ value, label: t(`stats.${value}`) }))}
            onChange={changeInterval}
          />
          <div className="flex items-center gap-1">
            {(
              [
                ['area', ChartNoAxesCombined],
                ['bar', ChartColumn],
                ['line', TrendingUp],
              ] as const
            ).map(([value, Icon]) =>
              ratio && value === 'area' ? null : (
                <Button
                  variant={chart === value ? 'secondary' : 'ghost'}
                  size="icon-sm"
                  key={value}
                  title={t(`stats.chart.${value}`)}
                  aria-label={t(`stats.chart.${value}`)}
                  aria-pressed={chart === value}
                  className="text-muted-foreground aria-pressed:text-foreground"
                  onClick={() => setKind(value)}
                >
                  <Icon size={15} />
                </Button>
              ),
            )}
          </div>
        </div>
      }
    >
      <Card className="h-full gap-3 px-4">
        <div className="flex min-h-5 flex-wrap gap-x-4 gap-y-1 text-xs text-muted-foreground">
          {series.map((s, i) => (
            <span key={i} className="inline-flex min-w-0 items-center gap-1.5">
              <span className="size-2 shrink-0 rounded-full" style={{ backgroundColor: colors[i] }} />
              <span className="max-w-40 truncate" title={s.name}>
                {s.name}
              </span>
            </span>
          ))}
        </div>
        <div className="min-h-52 flex-1 text-[11px]">
          {!summary.total.requests ? (
            <div className="grid h-full place-items-center text-muted-foreground">{t('common.noData')}</div>
          ) : (
            <ResponsiveContainer width="100%" height="100%" minWidth={0}>
              <ComposedChart data={data} margin={{ left: 0, right: 6, bottom: 2, top: 6 }}>
                <defs>
                  {series.map((_, i) => (
                    <linearGradient key={i} id={id + i} x1="0" x2="0" y1="0" y2="1">
                      <stop stopColor={colors[i]} stopOpacity=".32" />
                      <stop offset="1" stopColor={colors[i]} stopOpacity=".06" />
                    </linearGradient>
                  ))}
                </defs>
                <CartesianGrid vertical={false} stroke="var(--border)" strokeDasharray="3 4" />
                <XAxis
                  dataKey="time"
                  ticks={
                    interval === 'hour' && data.length > 30
                      ? data.filter((d) => d.time.endsWith('00:00')).map((d) => d.time)
                      : undefined
                  }
                  interval="preserveStartEnd"
                  tickLine={false}
                  axisLine={false}
                  tickMargin={10}
                  minTickGap={32}
                  tick={{ fill: 'var(--muted-foreground)' }}
                  tickFormatter={(v: string) =>
                    interval === 'day' || (data.length > 30 && v.endsWith('00:00'))
                      ? v.slice(0, 5).replace('-', '/')
                      : data.length <= 30
                        ? v.slice(-5)
                        : v.slice(0, 5).replace('-', '/') + ' ' + v.slice(6, 8) + 'h'
                  }
                />
                <YAxis
                  tickFormatter={(v) =>
                    metric === 'cost'
                      ? '$' + Number(v.toFixed(3))
                      : metric === 'cache' || metric === 'success'
                        ? Number(v.toFixed(1)) + '%'
                        : display(v, metric, true)
                  }
                  width={56}
                  tick={{ fill: 'var(--muted-foreground)' }}
                  tickLine={false}
                  axisLine={false}
                  tickCount={5}
                />
                <Tooltip
                  labelFormatter={(v) => v + ' UTC'}
                  formatter={(v) => display(Number(v), metric)}
                  cursor={{ stroke: 'var(--muted-foreground)', fill: 'var(--muted)', opacity: 0.45 }}
                  contentStyle={{
                    borderRadius: 10,
                    borderColor: 'var(--border)',
                    backgroundColor: 'var(--popover)',
                    fontSize: 12,
                  }}
                />
                {series.map((s, i) => {
                  const props = {
                    dataKey: 's' + i,
                    name: s.name,
                    stroke: colors[i],
                    strokeWidth: 1.5,
                    isAnimationActive: false,
                  };
                  return chart === 'bar' ? (
                    <Bar
                      key={i}
                      {...props}
                      stroke="none"
                      fill={colors[i]}
                      stackId={ratio ? undefined : 'a'}
                      maxBarSize={42}
                    />
                  ) : chart === 'line' ? (
                    <Line key={i} {...props} type="monotone" dot={data.length === 1} />
                  ) : (
                    <Area
                      key={i}
                      {...props}
                      type="monotone"
                      dot={data.length === 1}
                      fill={`url(#${id + i})`}
                      fillOpacity={1}
                      stackId="a"
                    />
                  );
                })}
              </ComposedChart>
            </ResponsiveContainer>
          )}
        </div>
      </Card>
    </Section>
  );
}

export function Composition({
  metric,
  total: r,
  groups,
}: {
  metric: Metric;
  total: Counts;
  groups: Group[];
}) {
  const { t } = useTranslation();
  let slices: [string, number][];
  if (metric === 'cost') {
    const priced = groups.filter((g) => amount(g.total, 'cost') !== null);
    slices = priced.slice(0, priced.length > 5 ? 4 : 5).map((g) => [g.name, Number(g.total.cost)]);
    if (priced.length > 5)
      slices.push([
        t('stats.other'),
        Number(priced.slice(4).reduce((a, g) => add(a, g.total), empty()).cost),
      ]);
  } else if (metric === 'latency') {
    slices = [
      ['< 1 s', r.fast],
      ['1 – 5 s', r.timed - r.fast - r.slow],
      ['≥ 5 s', r.slow],
    ];
  } else if (metric === 'tokens' || metric === 'cache') {
    slices = [
      [t('stats.fresh'), Math.max(0, r.input - r.read - r.written)],
      [t('stats.read'), r.read],
      [t('stats.written'), r.written],
    ];
    if (metric === 'tokens') slices.splice(1, 0, [t('stats.output'), r.output]);
  } else
    slices = [
      [t('stats.ok'), r.success],
      [t('stats.failed'), r.requests - r.success - r.throttled - r.cancelled],
      [t('stats.throttled'), r.throttled],
      [t('stats.cancelled'), r.cancelled],
    ];
  const data = slices.map(([name, value], i) => ({ name, value, fill: colors[i] }));
  const sum = data.reduce((s, i) => s + i.value, 0);
  const unit =
    metric === 'cache' ? 'tokens' : metric === 'cost' ? 'cost' : metric === 'tokens' ? 'tokens' : 'requests';
  return (
    <Section
      className="min-w-0 lg:[&>div:first-child]:min-h-7"
      eyebrow={t('stats.composition', { metric: t(`stats.metric.${metric}`) })}
    >
      <Card className="h-full gap-3 px-4">
        <div className="relative grid flex-1 place-items-center">
          <PieChart width={132} height={132}>
            <Pie
              data={sum ? data.filter((d) => d.value > 0) : [{ value: 1, fill: 'var(--muted)' }]}
              dataKey="value"
              innerRadius={52}
              outerRadius={64}
              startAngle={90}
              endAngle={-270}
              paddingAngle={sum ? 2 : 0}
              stroke="none"
              cornerRadius={1.5}
              isAnimationActive={false}
            />
          </PieChart>
          <div className="pointer-events-none absolute text-center">
            <div className="max-w-24 truncate font-mono text-base font-medium tracking-tight tabular-nums">
              {display(amount(r, metric), metric, true)}
            </div>
            <div className="text-[11px] text-muted-foreground">{t(`stats.metric.${metric}`)}</div>
          </div>
        </div>
        <div className="space-y-2 text-xs">
          {data.map((s, i) => (
            <div key={i} className="flex items-center gap-2 tabular-nums">
              <span className="size-2 shrink-0 rounded-full" style={{ backgroundColor: s.fill }} />
              <span className="truncate text-muted-foreground" title={s.name}>
                {s.name}
              </span>
              <span className="ml-auto font-medium" title={display(s.value, unit)}>
                {display(s.value, unit, true)}
              </span>
              <span className="w-14 text-right text-muted-foreground">
                {sum ? ((s.value * 100) / sum).toFixed(1) + '%' : '—'}
              </span>
            </div>
          ))}
        </div>
      </Card>
    </Section>
  );
}
