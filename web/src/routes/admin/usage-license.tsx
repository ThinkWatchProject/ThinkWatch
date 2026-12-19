import { useId, useState } from 'react';
import { useQuery } from '@tanstack/react-query';
import { Link } from '@tanstack/react-router';
import { useTranslation } from 'react-i18next';
import { AlertCircle, ArrowUpRight, CalendarDays, RefreshCw, Info } from 'lucide-react';
import { Area, AreaChart, CartesianGrid, ReferenceLine, ReferenceDot, Tooltip, XAxis, YAxis } from 'recharts';
import { PageHeader } from '@/components/layout/page-header';
import { Section } from '@/components/dashboard/section';
import { Segmented } from '@/components/segmented';
import { ChartContainer } from '@/components/ui/chart';
import { Card } from '@/components/ui/card';
import { Button } from '@/components/ui/button';
import { Badge } from '@/components/ui/badge';
import { Progress } from '@/components/ui/progress';
import { Skeleton } from '@/components/ui/skeleton';
import { Alert, AlertDescription } from '@/components/ui/alert';
import { Table, TableBody, TableCell, TableHead, TableHeader, TableRow } from '@/components/ui/table';
import { api } from '@/lib/api';
import { bcp47Locale } from '@/i18n';

interface LicenseTier {
  name: string;
  tokens_ceiling: number | null;
  calls_ceiling: number | null;
}
interface DailyBucket {
  date: string;
  value: number;
}
interface UsageLicenseResponse {
  month_start: string;
  billable_tokens_mtd: number;
  mcp_calls_mtd: number;
  current_tier: LicenseTier;
  next_tier: LicenseTier | null;
  tokens_daily?: DailyBucket[];
  calls_daily?: DailyBucket[];
}

// Published reference tiers from LICENSING.md. The server determines the
// actual tier and its limits. These prices are never used to calculate a bill.
const terms = [
  { name: 'Starter', tokens_ceiling: 10_000_000, calls_ceiling: 10_000, usd: 0 },
  { name: 'Growth', tokens_ceiling: 100_000_000, calls_ceiling: 100_000, usd: 499 },
  { name: 'Scale', tokens_ceiling: 1_000_000_000, calls_ceiling: 1_000_000, usd: 1999 },
  { name: 'Enterprise', tokens_ceiling: 10_000_000_000, calls_ceiling: 10_000_000, usd: 6999 },
  { name: 'Custom', tokens_ceiling: null, calls_ceiling: null, usd: null },
];

function useLicenseFormat() {
  const { t, i18n } = useTranslation();
  const locale = bcp47Locale(i18n.language);
  const fmt = new Intl.NumberFormat(locale).format;
  const compact = new Intl.NumberFormat(locale, { notation: 'compact', maximumFractionDigits: 1 }).format;
  const tier = (name: string) =>
    terms.some((row) => row.name === name) ? t(`usageLicense.tier.${name.toLowerCase()}`) : name;
  return { t, locale, fmt, compact, tier };
}

function Meter({ label, used, ceiling }: { label: string; used: number; ceiling: number | null }) {
  const { t, locale, fmt, compact } = useLicenseFormat();
  const bounded = ceiling != null && ceiling > 0;
  const ratio = bounded ? used / ceiling : null;
  // Rounding must not imply a tier is full while it still has headroom.
  const percent = new Intl.NumberFormat(locale, { style: 'percent', maximumFractionDigits: 1 }).format;
  const pct =
    ratio == null
      ? null
      : ratio > 0 && ratio < 0.0005
        ? '<' + percent(0.001)
        : ratio < 1 && ratio >= 0.9995
          ? '>' + percent(0.999)
          : percent(ratio);
  return (
    <Card className="min-w-0 justify-between gap-3 px-4">
      <div className="flex flex-wrap items-center justify-between gap-2 text-sm text-muted-foreground">
        {label}
        {pct && <span className="font-mono text-xs tabular-nums text-foreground">{pct}</span>}
      </div>
      <div className="flex flex-wrap items-baseline gap-x-2">
        <strong className="break-all font-mono text-2xl font-medium tracking-tight tabular-nums">
          {fmt(used)}
        </strong>
        {bounded && (
          <span title={fmt(ceiling)} className="text-sm text-muted-foreground">
            / {compact(ceiling)}
          </span>
        )}
      </div>
      {bounded && ratio != null ? (
        <>
          <Progress
            value={Math.min(100, ratio * 100)}
            aria-label={label}
            aria-valuenow={Math.min(100, ratio * 100)}
            aria-valuetext={pct ?? undefined}
            className="h-1.5 bg-primary/15"
          />
          <div className="text-xs text-muted-foreground tabular-nums">
            {t('usageLicense.remaining', { value: fmt(Math.max(0, ceiling - used)) })}
          </div>
        </>
      ) : (
        <span className="text-xs text-muted-foreground">{t('usageLicense.unboundedTier')}</span>
      )}
    </Card>
  );
}

function Overview({ data }: { data: UsageLicenseResponse }) {
  const { t, tier } = useLicenseFormat();
  const current = terms.findIndex((row) => row.name === data.current_tier.name);
  return (
    <div className="grid gap-3 sm:grid-cols-2 lg:grid-cols-3">
      <Card className="min-w-0 justify-between gap-3 px-4 sm:col-span-2 lg:col-span-1">
        <div className="text-sm text-muted-foreground">{t('usageLicense.currentTier')}</div>
        <div className="text-2xl font-semibold tracking-tight">{tier(data.current_tier.name)}</div>
        {current >= 0 && (
          <div className="flex gap-1.5" aria-hidden>
            {terms.map((row, i) => (
              <span
                key={row.name}
                className={`h-1.5 flex-1 rounded-full ${i <= current ? 'bg-primary' : 'bg-primary/15'}`}
              />
            ))}
          </div>
        )}
        <div className="text-xs text-muted-foreground">
          {data.next_tier
            ? t('usageLicense.nextTierAt', { tier: tier(data.next_tier.name) })
            : t('usageLicense.unboundedTier')}
        </div>
      </Card>
      <Meter
        label={t('usageLicense.billableTokens')}
        used={data.billable_tokens_mtd}
        ceiling={data.current_tier.tokens_ceiling}
      />
      <Meter
        label={t('usageLicense.mcpCalls')}
        used={data.mcp_calls_mtd}
        ceiling={data.current_tier.calls_ceiling}
      />
    </div>
  );
}

function TierTable({ data }: { data: UsageLicenseResponse }) {
  const { t, tier, fmt, compact } = useLicenseFormat();
  return (
    <Section eyebrow={t('usageLicense.tiers')} className="min-w-0 [&>div:first-child]:min-h-7">
      <Card className="h-full justify-between gap-0 py-0">
        <Table className="text-xs tabular-nums sm:text-sm max-sm:[&_td]:px-1.5 max-sm:[&_th]:px-1.5 max-sm:[&_th]:py-1">
          <TableHeader className="text-xs">
            <TableRow>
              <TableHead className="pl-4">{t('usageLicense.tierLabel')}</TableHead>
              <TableHead className="whitespace-normal text-right">{t('usageLicense.tokenLimit')}</TableHead>
              <TableHead className="whitespace-normal text-right">{t('usageLicense.callLimit')}</TableHead>
              <TableHead className="whitespace-normal pr-4 text-right">
                {t('usageLicense.listPrice')} <span className="text-[10px] text-muted-foreground">USD</span>
              </TableHead>
            </TableRow>
          </TableHeader>
          <TableBody>
            {terms.map((row) => {
              const current = row.name === data.current_tier.name;
              const limits = current
                ? data.current_tier
                : row.name === data.next_tier?.name
                  ? data.next_tier
                  : row;
              return (
                <TableRow
                  key={row.name}
                  aria-current={current ? 'true' : undefined}
                  className="h-12 aria-current:bg-muted/70"
                >
                  <TableCell className="pl-4 font-medium">
                    <div className="flex flex-wrap items-center gap-1.5">
                      {tier(row.name)}
                      {current && <Badge className="px-1.5 text-[10px]">{t('usageLicense.current')}</Badge>}
                    </div>
                  </TableCell>
                  {[limits.tokens_ceiling, limits.calls_ceiling].map((limit, i) => (
                    <TableCell
                      key={i}
                      className="text-right"
                      title={limit == null ? t('usageLicense.unboundedTier') : fmt(limit)}
                    >
                      {limit == null ? '—' : compact(limit)}
                    </TableCell>
                  ))}
                  <TableCell className="pr-4 text-right">
                    {row.usd == null
                      ? t('usageLicense.customPrice')
                      : row.usd === 0
                        ? t('usageLicense.included')
                        : '$' + fmt(row.usd)}
                  </TableCell>
                </TableRow>
              );
            })}
          </TableBody>
        </Table>
        <p className="border-t px-4 py-3 text-xs leading-relaxed text-muted-foreground">
          {t('usageLicense.tierHint')}
        </p>
      </Card>
    </Section>
  );
}

function MonthChart({ data, days }: { data: UsageLicenseResponse; days: number }) {
  const { t, fmt, compact } = useLicenseFormat();
  const [metric, setMetric] = useState<'tokens' | 'calls'>('tokens');
  const fill = useId();
  const tokens = metric === 'tokens';
  const values = tokens ? data.tokens_daily : data.calls_daily;
  const limit = tokens ? data.current_tier.tokens_ceiling : data.current_tier.calls_ceiling;
  const label = t('usageLicense.cumulative');
  const series = [];
  let running = 0;
  for (const { date, value } of values ?? []) {
    running += value;
    series.push({ date, day: Number(date.slice(-2)), daily: value, total: running });
  }
  const last = series.at(-1);
  const top = Math.max(limit ?? 0, running, 1);
  return (
    <Section
      className="min-w-0"
      eyebrow={label}
      action={
        <Segmented<'tokens' | 'calls'>
          size="sm"
          className="min-h-7"
          label={label}
          value={metric}
          onChange={setMetric}
          options={[
            { value: 'tokens', label: 'Token' },
            { value: 'calls', label: 'MCP' },
          ]}
        />
      }
    >
      <Card className="h-full min-h-72 gap-4 px-4">
        {last ? (
          <>
            <div className="flex flex-wrap items-center justify-between gap-2 text-xs text-muted-foreground">
              <span className="inline-flex items-center gap-2">
                <span className="h-0.5 w-4 bg-primary" />
                {tokens ? t('usageLicense.billableTokens') : t('usageLicense.mcpCalls')}
              </span>
              {limit != null && (
                <span className="inline-flex items-center gap-2">
                  <span className="w-4 border-t border-dashed border-muted-foreground" />
                  {t('usageLicense.ceiling')} {compact(limit)}
                </span>
              )}
            </div>
            <ChartContainer
              config={{ total: { label, color: 'var(--primary)' } }}
              className="aspect-auto min-h-48 w-full flex-1"
            >
              <AreaChart data={series} margin={{ top: 10, right: 14, bottom: 0, left: 0 }}>
                <defs>
                  <linearGradient id={fill} x1="0" x2="0" y1="0" y2="1">
                    <stop stopColor="var(--color-total)" stopOpacity={0.28} />
                    <stop offset="1" stopColor="var(--color-total)" stopOpacity={0.02} />
                  </linearGradient>
                </defs>
                <CartesianGrid vertical={false} strokeDasharray="3 4" stroke="var(--border)" />
                <XAxis
                  type="number"
                  dataKey="day"
                  domain={[1, days]}
                  ticks={[1, 5, 10, 15, 20, 25, days]}
                  axisLine={false}
                  tickLine={false}
                  tickMargin={8}
                  minTickGap={12}
                />
                <YAxis
                  width={54}
                  domain={[0, top]}
                  ticks={Array.from({ length: 5 }, (_, i) => (top * i) / 4)}
                  tickFormatter={compact}
                  axisLine={false}
                  tickLine={false}
                />
                {limit != null && (
                  <ReferenceLine y={limit} stroke="var(--muted-foreground)" strokeDasharray="5 5" />
                )}
                <Tooltip
                  cursor={{ stroke: 'var(--muted-foreground)', strokeDasharray: '3 4' }}
                  content={({ active, payload }) => {
                    const point = payload?.[0]?.payload;
                    return active && point ? (
                      <div className="space-y-2 rounded-lg border bg-popover p-3 text-xs text-popover-foreground shadow-md">
                        <div className="font-medium">{point.date} UTC</div>
                        <div className="flex justify-between gap-5 text-muted-foreground">
                          {t('usageLicense.daily')}
                          <span className="font-mono text-foreground">{fmt(point.daily)}</span>
                        </div>
                        <div className="flex justify-between gap-5 text-muted-foreground">
                          {label}
                          <span className="font-mono text-foreground">{fmt(point.total)}</span>
                        </div>
                      </div>
                    ) : null;
                  }}
                />
                <Area
                  type="linear"
                  dataKey="total"
                  stroke="var(--color-total)"
                  strokeWidth={2}
                  fill={`url(#${fill})`}
                  fillOpacity={1}
                  isAnimationActive={false}
                  dot={false}
                />
                <ReferenceLine
                  x={last.day}
                  stroke="var(--muted-foreground)"
                  strokeDasharray="2 4"
                  strokeOpacity={0.6}
                />
                <ReferenceDot
                  x={last.day}
                  y={last.total}
                  r={4}
                  fill="var(--primary)"
                  stroke="var(--card)"
                  strokeWidth={1.5}
                />
              </AreaChart>
            </ChartContainer>
            <div className="flex flex-wrap justify-between gap-2 border-t pt-3 text-xs text-muted-foreground">
              <span>{last.date} UTC</span>
              <span>
                {t('usageLicense.daily')}{' '}
                <span className="ml-1 font-mono text-foreground">{fmt(last.daily)}</span>
              </span>
            </div>
          </>
        ) : (
          <div className="grid flex-1 place-items-center text-sm text-muted-foreground">
            {t('common.noData')}
          </div>
        )}
      </Card>
    </Section>
  );
}

export function UsageLicensePage() {
  const { t, locale } = useLicenseFormat();
  const { data, isFetching, isPending, error, refetch, dataUpdatedAt } = useQuery({
    queryKey: ['admin', 'usage-license'],
    queryFn: ({ signal }) => api<UsageLicenseResponse>('/api/admin/usage-license', { signal }),
  });
  const start = data?.month_start.slice(0, 10);
  const end = start ? new Date(start + 'T00:00:00Z') : undefined;
  if (end) end.setUTCMonth(end.getUTCMonth() + 1, 0);
  return (
    <div className="flex min-w-0 flex-col gap-4 pb-4">
      <PageHeader
        title={t('usageLicense.title')}
        description={t('usageLicense.subtitle')}
        actions={
          <>
            {dataUpdatedAt > 0 && (
              <span className="mr-1 hidden text-xs text-muted-foreground md:inline">
                {t('stats.updated')} {new Date(dataUpdatedAt).toLocaleTimeString(locale, { hour12: false })}
              </span>
            )}
            <Button
              variant="outline"
              size="icon"
              aria-label={t('common.refresh')}
              disabled={isFetching}
              onClick={() => void refetch()}
            >
              <RefreshCw className={isFetching ? 'animate-spin' : undefined} />
            </Button>
            <Button variant="outline" asChild>
              <Link to="/analytics/usage" search={{ range: 'mtd' }}>
                {t('nav.usage')}
                <ArrowUpRight />
              </Link>
            </Button>
          </>
        }
      />
      {error && (
        <Alert variant="destructive">
          <AlertCircle />
          <AlertDescription className="flex-row flex-wrap items-center justify-between gap-2">
            {error.message}
            <Button size="sm" variant="outline" disabled={isFetching} onClick={() => void refetch()}>
              {t('common.retry')}
            </Button>
          </AlertDescription>
        </Alert>
      )}
      {isPending && (
        <div role="status" aria-label={t('common.loading')} className="space-y-4">
          <Skeleton className="h-36 w-full" />
          <Skeleton className="h-80 w-full" />
        </div>
      )}
      {data && end && (
        <>
          <Section
            eyebrow={t('dashboard.overviewEyebrow')}
            action={
              <div className="inline-flex items-center gap-1.5 text-xs tabular-nums text-muted-foreground">
                <CalendarDays className="size-3.5" />
                {start} — {end.toISOString().slice(0, 10)} UTC
              </div>
            }
          >
            <Overview data={data} />
          </Section>
          <div className="grid min-w-0 gap-4 min-[1152px]:grid-cols-[minmax(0,1.15fr)_minmax(418px,1fr)]">
            <MonthChart data={data} days={end.getUTCDate()} />
            <TierTable data={data} />
          </div>
          <div className="flex items-start gap-2 text-xs leading-relaxed text-muted-foreground">
            <Info className="mt-0.5 size-3.5 shrink-0" />
            <div className="space-y-1">
              <p>{t('usageLicense.counting')}</p>
              <p>{t('usageLicense.localOnly')}</p>
            </div>
          </div>
        </>
      )}
    </div>
  );
}
