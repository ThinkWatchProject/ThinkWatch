import type { TFunction } from 'i18next';
import React, { useEffect, useMemo, useState, useCallback, useRef } from 'react';
import { useTranslation } from 'react-i18next';
import { useNavigate, useSearch } from '@tanstack/react-router';
import { useQuery } from '@tanstack/react-query';
import { useResetOnChange } from '@/hooks/use-reset-on-change';
import { subHours, format } from 'date-fns';
import Decimal from 'decimal.js';
import { Card, CardContent } from '@/components/ui/card';
import { Button } from '@/components/ui/button';
import { Input } from '@/components/ui/input';
import { Badge } from '@/components/ui/badge';
import { Table, TableBody, TableCell, TableHead, TableHeader, TableRow } from '@/components/ui/table';
import { Checkbox } from '@/components/ui/checkbox';
import { Popover, PopoverContent, PopoverTrigger } from '@/components/ui/popover';
import {
  Search,
  FileText,
  Columns3,
  Copy,
  Download,
  GitBranch,
  Pause,
  Play,
  RefreshCw,
  ChevronRight,
  Plus,
  Minus,
  X,
  BarChart3,
} from 'lucide-react';
import { Alert, AlertDescription } from '@/components/ui/alert';
import { api, hasPermission } from '@/lib/api';
import { Skeleton } from '@/components/ui/skeleton';

import { DateTimeRangePicker } from '@/components/ui/datetime-picker';
import {
  Pagination,
  PaginationContent,
  PaginationItem,
  PaginationNext,
  PaginationPrevious,
} from '@/components/ui/pagination';
import { PageHeader } from '@/components/layout/page-header';

// ---------------------------------------------------------------------------
// Types
// ---------------------------------------------------------------------------

import {
  auditDiff,
  outcome,
  pageCsv,
  requestCategories,
  systemCategories,
  type LogEntry,
  type LogCategory,
  type Outcome,
} from './logs/presentation';
import { Sheet, SheetContent, SheetDescription, SheetHeader, SheetTitle } from '@/components/ui/sheet';
import { Tabs, TabsList, TabsTrigger, TabsContent } from '@/components/ui/tabs';
import { TraceLookup } from './admin/trace';
import { toast } from 'sonner';
import i18n from '@/i18n';

interface LogsResponse {
  items: LogEntry[];
  total: number;
}

const CATEGORY_API: Record<LogCategory, string> = {
  gateway: '/api/gateway/logs',
  mcp: '/api/mcp/logs',
  audit: '/api/audit/logs',
  access: '/api/admin/access-logs',
  app: '/api/admin/app-logs',
};

const PAGE_SIZE = 50;

import { escapeRegex, parseQuery, removeFilterToken } from './logs/query-parser';
import { InFlightRequestsPanel } from './logs/in-flight-panel';
import { BodyViewer } from './logs/body/body-viewer';

// ---------------------------------------------------------------------------
// Column definitions per category
// ---------------------------------------------------------------------------

interface ColDef {
  key: string;
  label: string;
  align?: 'right';
  mono?: boolean;
  render?: (v: unknown, row: LogEntry) => React.ReactNode;
  /**
   * Backend search key to use when the user clicks "+" to filter by this
   * cell's value. If unset, the cell is not filterable. Distinct from `key`
   * because some columns (e.g. `model_id`) map to a shorter search key
   * (`model`).
   */
  filterKey?: string;
  /**
   * Field on the row to read for the filter value when it differs from
   * `key`. For example, the user column displays `user_email` but should
   * filter by `user_id`.
   */
  filterValueKey?: string;
}

// Render parsed `key:value` and `-key:value` tokens as removable pills right
// below the search row, so the user can see which filters the backend will
// actually apply. Non-filter free text is intentionally left out — it stays
// visible in the Input itself. × rewrites `input` to drop that one token.
function QueryTokenChips({ input, onChange }: { input: string; onChange: (next: string) => void }) {
  const { params, excludes } = parseQuery(input);
  type Chip = { key: string; value: string; negate: boolean };
  const chips: Chip[] = [];
  for (const [k, v] of Object.entries(params)) {
    if (k === 'q') continue;
    chips.push({ key: k, value: v, negate: false });
  }
  for (const raw of excludes) {
    const idx = raw.indexOf(':');
    if (idx <= 0) continue;
    const key = raw.slice(0, idx);
    const rawVal = raw.slice(idx + 1);
    // Unquote for display only. parseQuery already normalized the shape.
    const value =
      rawVal.startsWith('"') && rawVal.endsWith('"')
        ? rawVal.slice(1, -1).replace(/\\"/g, '"').replace(/\\\\/g, '\\')
        : rawVal;
    chips.push({ key, value, negate: true });
  }
  if (chips.length === 0) return null;
  return (
    <div className="mb-3 flex flex-wrap items-center gap-1.5">
      {chips.map((c) => (
        <span
          key={`${c.negate ? '-' : '+'}${c.key}:${c.value}`}
          className={
            c.negate
              ? 'inline-flex items-center gap-1 rounded border border-destructive/40 bg-destructive/10 px-1.5 py-0.5 font-mono text-[11px] text-destructive'
              : 'inline-flex items-center gap-1 rounded border border-primary/40 bg-primary/10 px-1.5 py-0.5 font-mono text-[11px] text-primary'
          }
        >
          {c.negate ? '-' : ''}
          {c.key}:{c.value}
          <button
            type="button"
            aria-label={`Remove ${c.negate ? '-' : ''}${c.key}:${c.value}`}
            onClick={() => onChange(removeFilterToken(input, c.key, c.negate))}
            className="rounded p-0.5 hover:bg-background/60"
          >
            <X className="h-3 w-3" aria-hidden="true" />
          </button>
        </span>
      ))}
    </div>
  );
}

function statusBadge(code: unknown) {
  const c = Number(code);
  if (!c) return <Badge variant="outline">—</Badge>;
  if (c >= 200 && c < 400)
    return <Badge className="bg-emerald-500/10 text-emerald-700 dark:text-emerald-400">{c}</Badge>;
  if (c === 429 || c === 499)
    return <Badge className="bg-amber-500/10 text-amber-600 dark:text-amber-400">{c}</Badge>;
  if (c >= 400) return <Badge variant="destructive">{c}</Badge>;
  return <Badge variant="secondary">{c}</Badge>;
}

function levelBadge(level: unknown) {
  const l = String(level).toUpperCase();
  if (l === 'ERROR') return <Badge variant="destructive">{l}</Badge>;
  if (l === 'WARN') return <Badge className="bg-yellow-600 text-white">{l}</Badge>;
  if (l === 'DEBUG' || l === 'TRACE') return <Badge variant="secondary">{l}</Badge>;
  return <Badge variant="outline">{l}</Badge>;
}

function getColumns(cat: LogCategory, t: TFunction): ColDef[] {
  // Column labels go through `logs.col.*` keys so the unified Logs
  // page is i18n-clean (zh translations were silently ignored when
  // the labels were hardcoded English strings).
  const T = (k: string) => t(`logs.col.${k}`);
  switch (cat) {
    case 'gateway':
      return [
        { key: 'created_at', label: T('time') },
        { key: 'model_id', label: T('model'), mono: true, filterKey: 'model' },
        { key: 'provider', label: T('provider'), filterKey: 'provider' },
        { key: 'upstream_model', label: T('upstream'), mono: true, filterKey: 'upstream_model' },
        { key: 'input_tokens', label: T('in'), align: 'right' },
        { key: 'output_tokens', label: T('out'), align: 'right' },
        // cost_usd arrives as a Decimal string from CH; parseFloat
        // would silently round long fractional values. Use Decimal.js
        // so the displayed number matches the audit trail bit-for-bit.
        {
          key: 'cost_usd',
          label: T('cost'),
          align: 'right',
          render: (v) => (v == null ? '—' : `$${new Decimal(String(v)).toFixed(4)}`),
        },
        {
          key: 'latency_ms',
          label: T('latency'),
          align: 'right',
          render: (v) => (v != null ? `${v}ms` : '—'),
        },
        { key: 'status_code', label: T('status'), render: (v) => statusBadge(v), filterKey: 'status_code' },
      ];
    case 'mcp':
      return [
        { key: 'created_at', label: T('time') },
        { key: 'tool_name', label: T('tool'), mono: true, filterKey: 'tool_name' },
        { key: 'server_name', label: T('server'), filterKey: 'server_id', filterValueKey: 'server_id' },
        {
          key: 'duration_ms',
          label: T('duration'),
          align: 'right',
          render: (v) => (v != null ? `${v}ms` : '—'),
        },
        {
          key: 'status',
          label: T('status'),
          render: (v) => (
            <Badge variant={v === 'success' || v === 'ok' ? 'default' : 'destructive'}>{String(v)}</Badge>
          ),
          filterKey: 'status',
        },
        { key: 'user_email', label: T('user'), filterKey: 'user_id', filterValueKey: 'user_id' },
      ];
    case 'audit':
      return [
        { key: 'created_at', label: T('time') },
        { key: 'user_email', label: T('user'), filterKey: 'user_id', filterValueKey: 'user_id' },
        { key: 'api_key_id', label: T('apiKeyId'), mono: true, filterKey: 'api_key_id' },
        { key: 'action', label: T('action'), filterKey: 'action' },
        { key: 'resource', label: T('resource'), filterKey: 'resource' },
        { key: 'ip_address', label: T('ip'), mono: true },
      ];
    case 'access':
      return [
        { key: 'created_at', label: T('time') },
        { key: 'method', label: T('method'), filterKey: 'method' },
        { key: 'path', label: T('path'), mono: true, filterKey: 'path' },
        { key: 'status_code', label: T('status'), render: (v) => statusBadge(v), filterKey: 'status_code' },
        { key: 'latency_ms', label: T('latency'), align: 'right', render: (v) => `${v}ms` },
        { key: 'port', label: T('port'), filterKey: 'port' },
        { key: 'ip_address', label: T('ip'), mono: true },
      ];
    case 'app':
      return [
        { key: 'created_at', label: T('time') },
        { key: 'level', label: T('level'), render: (v) => levelBadge(v), filterKey: 'level' },
        { key: 'target', label: T('target'), mono: true, filterKey: 'target' },
        { key: 'message', label: T('message') },
        { key: 'span', label: T('span') },
      ];
  }
}

function getTimeKey(_cat: LogCategory): string {
  // All log categories use `created_at` as the timestamp field.
  return 'created_at';
}

// ---------------------------------------------------------------------------
// Local <-> UTC time conversion
//
// The DateTimeRangePicker emits "yyyy-MM-ddTHH:mm" strings in the browser's
// local time zone (no offset suffix). The backend stores everything as UTC.
// We need to convert between the two:
//   - localToUtcQuery: turn "2026-04-06T17:21" (local) into the
//     "2026-04-06 09:21:00" (UTC) string the backend expects
//   - utcQueryToLocal: reverse, used when reading the value back from the URL
// ---------------------------------------------------------------------------

// Local "yyyy-MM-ddTHH:mm" → UTC "yyyy-MM-dd HH:mm:ss" string for the backend.
function localToUtcQuery(local: string): string {
  if (!local) return '';
  const d = new Date(local);
  if (Number.isNaN(d.getTime())) return '';
  // d represents the local wall-clock time. Convert to UTC components.
  const pad = (n: number) => String(n).padStart(2, '0');
  return (
    `${d.getUTCFullYear()}-${pad(d.getUTCMonth() + 1)}-${pad(d.getUTCDate())}` +
    ` ${pad(d.getUTCHours())}:${pad(d.getUTCMinutes())}:${pad(d.getUTCSeconds())}` +
    (d.getUTCMilliseconds() ? `.${String(d.getUTCMilliseconds()).padStart(3, '0')}` : '')
  );
}

function defaultFromLocal(): string {
  return format(subHours(new Date(), 1), "yyyy-MM-dd'T'HH:mm");
}

function defaultToLocal(): string {
  return format(new Date(), "yyyy-MM-dd'T'HH:mm");
}

/// Add two `Option<number>` cells from a log row into a single
/// total. Returns `null` only when BOTH inputs are absent — a single
/// captured side is enough to surface the size hint.
function sumNullable(a: unknown, b: unknown): number | null {
  const num = (v: unknown): number => (typeof v === 'number' ? v : 0);
  if (a == null && b == null) return null;
  return num(a) + num(b);
}

// "Highlight" fields rendered above the raw JSON in the per-row expansion.
// Order matters; the first listed fields show first.
const DETAIL_HIGHLIGHTS: Record<LogCategory, string[]> = {
  gateway: [
    'model_id',
    'provider',
    'upstream_model',
    'input_tokens',
    'output_tokens',
    'cost_usd',
    'latency_ms',
    'status_code',
    'user_id',
    'api_key_id',
    'ip_address',
  ],
  mcp: ['tool_name', 'server_name', 'duration_ms', 'status', 'error_message', 'user_id', 'ip_address'],
  audit: [
    'action',
    'resource',
    'resource_id',
    'user_email',
    'user_id',
    'api_key_id',
    'ip_address',
    'user_agent',
    'detail',
  ],
  access: ['method', 'path', 'status_code', 'latency_ms', 'port', 'user_id', 'ip_address', 'user_agent'],
  app: ['level', 'target', 'message', 'span', 'fields'],
};

// ClickHouse `toString(DateTime64)` returns naive timestamps like
// "2026-04-06 09:21:00.000" without a timezone marker. Browsers parse such
// strings as local time, which is wrong — the value is always UTC. Append a
// "Z" so Date interprets it as UTC, then render in the user's locale.
function formatBackendTimestamp(raw: string): string {
  if (!raw) return '—';
  // Already has timezone info? Use as-is.
  if (/[Zz]|[+-]\d{2}:?\d{2}$/.test(raw)) {
    const d = new Date(raw);
    return Number.isNaN(d.getTime()) ? raw : d.toLocaleString();
  }
  // Naive "YYYY-MM-DD HH:mm:ss[.fff]" — treat as UTC.
  const iso = raw.replace(' ', 'T') + 'Z';
  const d = new Date(iso);
  return Number.isNaN(d.getTime()) ? raw : d.toLocaleString();
}

// ---------------------------------------------------------------------------
// LogDetail — per-row expansion content
//
// Renders the most relevant fields for the given log category as a 2-column
// key/value grid, then a collapsible section with the raw JSON for power
// users. The grid uses the DETAIL_HIGHLIGHTS map to decide which keys to
// surface and in what order.
// ---------------------------------------------------------------------------

function formatDetailValue(key: string, raw: unknown): React.ReactNode {
  if (raw === null || raw === undefined || raw === '')
    return <span className="text-muted-foreground">—</span>;
  if (key === 'cost_usd') return `$${new Decimal(String(raw)).toFixed(6)}`;
  if (key === 'latency_ms' || key === 'duration_ms' || key === 'ttft_ms') return `${raw}ms`;
  if (key === 'created_at' || key === 'timestamp') return formatBackendTimestamp(String(raw));
  // Audit `detail` is a structured who-changed-what-from-X-to-Y blob. A flat
  // JSON.stringify is unreadable; pretty-print it so reviewers can scan
  // multi-key diffs at a glance. Other object fields keep the compact form.
  if (key === 'detail' && typeof raw === 'object') {
    return <PrettyJsonBlock value={raw} />;
  }
  if (typeof raw === 'object') {
    return <ObjectDetailValue value={raw} />;
  }
  const s = String(raw);
  // Long text (e.g. message, span, fields, user_agent) breaks the 2-column
  // grid. Render as preformatted block instead of in a single cell.
  if (s.length > 80) {
    return (
      <pre className="font-mono text-xs whitespace-pre-wrap break-all max-h-40 overflow-y-auto">{s}</pre>
    );
  }
  return <span className="font-mono text-xs">{s}</span>;
}

// Stringify off the render path: the same object identity flowing
// through detail re-renders (table sort, hover state, anything that
// re-renders the parent row) used to JSON.stringify on every pass.
// memo + useMemo keep both the React element and the JSON string
// stable as long as the value reference doesn't change.
const ObjectDetailValue = React.memo(function ObjectDetailValue({ value }: { value: unknown }) {
  const text = useMemo(() => JSON.stringify(value), [value]);
  return <code className="font-mono text-xs">{text}</code>;
});

// Pretty-printed JSON for the audit `detail` field. Kept separate from
// RawJsonBlock so the 2-column grid cell can host it without inheriting
// the outer card's background, and so a huge detail (e.g. a large policy
// diff) doesn't dominate the row — the max-height caps it at ~16rem.
const PrettyJsonBlock = React.memo(function PrettyJsonBlock({ value }: { value: unknown }) {
  const text = useMemo(() => JSON.stringify(value, null, 2), [value]);
  return (
    <pre className="rounded bg-muted/60 p-2 font-mono text-xs whitespace-pre-wrap break-all max-h-64 overflow-auto">
      {text}
    </pre>
  );
});

const RawJsonBlock = React.memo(function RawJsonBlock({ value }: { value: unknown }) {
  const text = useMemo(() => JSON.stringify(value, null, 2), [value]);
  return (
    <pre className="mt-2 rounded bg-muted p-3 font-mono text-xs whitespace-pre-wrap break-all max-h-64 overflow-y-auto">
      {text}
    </pre>
  );
});

function LogDetail({ log, category, timeKey }: { log: LogEntry; category: LogCategory; timeKey: string }) {
  const { t } = useTranslation();
  const navigate = useNavigate();
  const [tab, setTab] = useState('overview');
  const [traceId, setTraceId] = useState(typeof log.trace_id === 'string' ? log.trace_id : undefined);
  const canTrace = hasPermission('analytics:read_all') && (requestCategories.includes(category) || !!traceId);
  const changes = auditDiff(log.detail);
  const highlights = DETAIL_HIGHLIGHTS[category];
  const labels: Record<string, string> = {
    protocol: t('monitor.protocol'),
    retry_count: t('monitor.retries'),
    failover_reason: t('monitor.failover'),
    created_at: t('logs.col.time'),
    model_id: t('stats.group.model'),
    provider: t('stats.group.provider'),
    upstream_model: t('logs.col.upstream'),
    input_tokens: t('stats.input'),
    output_tokens: t('stats.output'),
    cost_usd: t('stats.metric.cost'),
    latency_ms: t('logs.col.latency'),
    duration_ms: t('logs.col.duration'),
    status_code: t('common.status'),
    user_id: t('stats.group.user') + ' ID',
    api_key_id: t('stats.group.api_key') + ' ID',
    ip_address: t('logs.col.ip'),
    tool_name: t('logs.col.tool'),
    server_name: t('logs.col.server'),
    user_email: t('stats.group.user'),
    action: t('logs.col.action'),
    resource: t('logs.col.resource'),
    path: t('logs.col.path'),
    method: t('logs.col.method'),
    level: t('logs.col.level'),
    target: t('logs.col.target'),
    message: t('logs.col.message'),
    session_id: t('logs.inFlight.session'),
    trace_id: t('logs.inFlight.traceId'),
    error_message: t('common.error'),
    status: t('common.status'),
    cache_read_tokens: t('stats.read'),
    cache_write_tokens: t('stats.written'),
    ttft_ms: t('monitor.ttft'),
  };
  // Always include the timestamp first, then the highlight fields, deduped.
  // The audit `detail` blob renders as a full-width section below the grid
  // (it's too tall to fit a 2-col cell cleanly) — drop it from the grid here.
  const gridFields = [
    ...new Set([
      timeKey,
      ...highlights.filter((k) => k !== 'detail'),
      ...[
        'user_email',
        'trace_id',
        'session_id',
        'protocol',
        'cache_read_tokens',
        'cache_write_tokens',
        'ttft_ms',
        'error_message',
        'retry_count',
        'failover_reason',
      ].filter((k) => log[k] != null),
    ]),
  ];
  const showAuditDetail =
    category === 'audit' && log.detail !== null && log.detail !== undefined && typeof log.detail === 'object';

  const showBodyViewer = (category === 'gateway' || category === 'mcp') && hasPermission('logs:read_bodies');
  const totalBodyBytes: number | null = showBodyViewer
    ? category === 'gateway'
      ? sumNullable(log.request_body_bytes, log.response_body_bytes)
      : sumNullable(log.arguments_bytes, log.result_bytes)
    : null;
  const outputTokens =
    category === 'gateway' && typeof log.output_tokens === 'number' ? log.output_tokens : null;
  const apiKeyId =
    category === 'gateway' && typeof log.api_key_id === 'string' && log.api_key_id.trim()
      ? log.api_key_id.trim()
      : null;
  const canViewKeyUsage =
    apiKeyId !== null &&
    (hasPermission('analytics:read_own') ||
      hasPermission('analytics:read_team') ||
      hasPermission('analytics:read_all'));

  return (
    <Tabs value={tab} onValueChange={setTab} className="min-w-0 gap-4">
      <TabsList className="flex-wrap h-auto max-w-full">
        <TabsTrigger value="overview">{t('nav.overview')}</TabsTrigger>
        {canTrace && <TabsTrigger value="trace">{t('nav.trace')}</TabsTrigger>}
        {showBodyViewer && (
          <>
            <TabsTrigger value="body">
              {category === 'gateway' ? t('logs.bodies.request') : t('logs.bodies.arguments')}
            </TabsTrigger>
            <TabsTrigger value="response">
              {category === 'gateway' ? t('logs.bodies.response') : t('logs.bodies.result')}
            </TabsTrigger>
          </>
        )}
        <TabsTrigger value="raw">{t('logs.rawJson')}</TabsTrigger>
      </TabsList>
      <TabsContent value="overview" className="space-y-4">
        {category === 'gateway' && (
          <div className="grid grid-cols-2 sm:grid-cols-4 gap-2">
            {[
              [
                t('stats.metric.tokens'),
                log.input_tokens == null && log.output_tokens == null
                  ? '—'
                  : (Number(log.input_tokens ?? 0) + Number(log.output_tokens ?? 0)).toLocaleString(),
              ],
              [t('monitor.ttft'), formatDetailValue('ttft_ms', log.ttft_ms)],
              [t('logs.col.latency'), formatDetailValue('latency_ms', log.latency_ms)],
              [t('stats.metric.cost'), formatDetailValue('cost_usd', log.cost_usd)],
            ].map(([label, v]) => (
              <div className="rounded-xl border bg-card p-3" key={String(label)}>
                <p className="text-xs text-muted-foreground">{label}</p>
                <div className="mt-1 text-base font-semibold tabular-nums">{v}</div>
              </div>
            ))}
          </div>
        )}
        <div className="grid grid-cols-1 gap-3 rounded-xl border bg-card p-4 sm:grid-cols-2">
          {gridFields
            .filter(
              (key) =>
                category !== 'gateway' || !['ttft_ms', 'latency_ms', 'cost_usd', 'status_code'].includes(key),
            )
            .map((key) => (
              <div key={key} className="space-y-1 text-sm min-w-0 break-all">
                <span className="text-xs tracking-wide text-muted-foreground">{labels[key] ?? key}</span>
                <div className="min-w-0 flex flex-wrap items-center gap-2">
                  <div className="min-w-0">{formatDetailValue(key, log[key])}</div>
                  {key === 'api_key_id' && canViewKeyUsage && (
                    <Button
                      size="sm"
                      variant="ghost"
                      className="h-6 px-2 text-xs shrink-0"
                      onClick={() =>
                        void navigate({
                          to: '/analytics/usage',
                          search: { api_key_id: apiKeyId },
                        })
                      }
                    >
                      <BarChart3 className="mr-1 h-3 w-3" />
                      {t('logs.viewKeyUsage')}
                    </Button>
                  )}
                </div>
              </div>
            ))}
        </div>
        {showAuditDetail && (
          <div className="space-y-1">
            <div className="text-xs uppercase tracking-wide text-muted-foreground">
              {t('logs.audit.detailJson')}
            </div>
            {changes.length ? (
              changes.map((c) => (
                <div key={c.key} className="space-y-1">
                  <strong className="text-xs">{c.key}</strong>
                  <div className="grid grid-cols-2 gap-2 text-xs">
                    <div className="rounded-md bg-rose-500/10 p-2 break-all">
                      − {formatDetailValue(c.key, c.before)}
                    </div>
                    <div className="rounded-md bg-emerald-500/10 p-2 break-all">
                      + {formatDetailValue(c.key, c.after)}
                    </div>
                  </div>
                </div>
              ))
            ) : (
              <PrettyJsonBlock value={log.detail} />
            )}
          </div>
        )}
      </TabsContent>
      {canTrace && (
        <TabsContent value="trace">
          <TraceLookup embedded initialId={traceId} key={traceId} />
        </TabsContent>
      )}
      {showBodyViewer && (
        <TabsContent
          value={tab === 'response' ? 'response' : 'body'}
          forceMount
          className="data-[state=inactive]:hidden"
        >
          <BodyViewer
            side={tab === 'response' ? 'response' : 'request'}
            onTraceId={setTraceId}
            category={category}
            logId={String(log.id ?? '')}
            totalBytes={totalBodyBytes}
            outputTokens={outputTokens}
          />
        </TabsContent>
      )}
      <TabsContent value="raw">
        <Button size="sm" variant="outline" onClick={() => copy(JSON.stringify(log, null, 2))}>
          <Copy />
          {t('common.copy')}
        </Button>
        <RawJsonBlock value={log} />
      </TabsContent>
    </Tabs>
  );
}

async function copy(text: string) {
  try {
    await navigator.clipboard.writeText(text);
    toast.success(i18n.t('common.copied'));
  } catch {
    toast.error(i18n.t('common.operationFailed'));
  }
}

function isLogCategory(v: string | undefined): v is LogCategory {
  return v === 'gateway' || v === 'mcp' || v === 'audit' || v === 'access' || v === 'app';
}

export function UnifiedLogsPage() {
  const { t } = useTranslation();
  // URL search params are the source of truth for category, query, time
  // range, and page so refreshing or sharing the URL preserves the view.
  const navigate = useNavigate({ from: '/logs' });
  // Typed via the route's `validateSearch` in router.tsx. No cast —
  // if the route's search shape changes, `useSearch` here becomes
  // a compile error and we get told instead of silently drifting.
  const search = useSearch({ from: '/logs' });

  const category: LogCategory = isLogCategory(search.category) ? search.category : 'audit';
  const activeQuery = search.q ?? '';
  const request = requestCategories.includes(category);
  const canSearchBodies = request && hasPermission('logs:read_bodies');
  const activeBodyQuery = canSearchBodies ? (search.body_q ?? '') : '';
  const [live, setLive] = useState(true);
  const [status, setStatus] = useState<Outcome | 'active'>('all');
  const [hidden, setHidden] = useState<string[]>([]);
  const [widths, setWidths] = useState<Record<string, number>>({});
  const [expandedRow, setExpandedRow] = useState<LogEntry | null>(null);
  const [traceOpen, setTraceOpen] = useState(false);
  const [focusTrace, setFocusTrace] = useState<string>();
  const [snapshot, setSnapshot] = useState(() => ({ from: defaultFromLocal(), to: defaultToLocal() }));
  const from = search.from ?? snapshot.from;
  const to = search.to ?? snapshot.to;
  const polling =
    live && status !== 'active' && !expandedRow && !traceOpen && !search.to && !search.from && !search.page;
  useResetOnChange(category, () => {
    setStatus('all');
    setHidden([]);
    setWidths({});
    setTraceOpen(false);
  });
  useEffect(() => {
    if (!polling) return;
    const timer = window.setInterval(
      () => setSnapshot({ from: defaultFromLocal(), to: defaultToLocal() }),
      5000,
    );
    return () => window.clearInterval(timer);
  }, [polling]);
  const page = search.page ?? 0;

  // Local-only state: the search input box (committed to URL on Enter / click)
  // and the expanded-row toggle.
  const [searchInput, setSearchInput] = useState(activeQuery);
  const [bodySearchInput, setBodySearchInput] = useState(activeBodyQuery);

  // Mirror the active query into a ref so we can sync the input *only*
  // when the URL truly changes from somewhere else (browser back/forward,
  // external navigation), not on every re-render. Without this, URL
  // updates from our own handleSearch would overwrite local state,
  // racing the user's next keystroke.
  const lastSyncedQueryRef = useRef(activeQuery);
  useEffect(() => {
    if (activeQuery !== lastSyncedQueryRef.current) {
      lastSyncedQueryRef.current = activeQuery;
      setSearchInput(activeQuery);
    }
  }, [activeQuery]);
  // Same browser-back/forward sync pattern for body_q so a stale
  // input value from a prior URL doesn't override an external nav.
  const lastSyncedBodyRef = useRef(activeBodyQuery);
  useEffect(() => {
    if (activeBodyQuery !== lastSyncedBodyRef.current) {
      lastSyncedBodyRef.current = activeBodyQuery;
      setBodySearchInput(activeBodyQuery);
    }
  }, [activeBodyQuery]);

  const updateSearch = useCallback(
    (
      patch: Partial<{
        category: LogCategory;
        q: string;
        body_q: string;
        from: string;
        to: string;
        page: number;
      }>,
    ) => {
      navigate({
        search: (prev) => {
          const merged = { ...prev, ...patch };
          // Strip empty / default values so the URL stays clean.
          return {
            category: merged.category && merged.category !== 'audit' ? merged.category : undefined,
            q: merged.q || undefined,
            body_q: canSearchBodies ? merged.body_q || undefined : undefined,
            from: merged.from || undefined,
            to: merged.to || undefined,
            page: merged.page && merged.page > 0 ? merged.page : undefined,
          };
        },
        replace: false,
      });
    },
    [navigate, canSearchBodies],
  );

  // Every filter is part of the key, so a response only ever lands under
  // the filters that asked for it: switching from "访问日志" (14k rows)
  // to "网关日志" (4 rows) while the access request is still in flight
  // shows the skeleton, not 543 access-log-shaped rows under gateway
  // column headers — the "the data doesn't match the label" bug
  // operators hit.
  const logsQuery = useQuery({
    enabled: status !== 'active',
    refetchInterval: polling ? 5000 : false,
    refetchOnWindowFocus: polling,
    queryKey: [
      ...CATEGORY_API[category].slice('/api/'.length).split('/'),
      { q: activeQuery, body_q: activeBodyQuery, from, to: search.to || search.from ? to : null, page },
    ],
    queryFn: ({ signal }) => {
      const parsed = parseQuery(activeQuery);
      const params = new URLSearchParams();
      for (const [k, v] of Object.entries(parsed.params)) {
        if (v && k !== 'body_q') params.set(k, v);
      }
      // Negative tokens (`-key:value`) are joined into a single
      // `exclude=key:value,key:value` param the backend understands.
      if (parsed.excludes.length > 0) {
        params.set('exclude', parsed.excludes.join(','));
      }
      // Convert local wall-clock time to UTC for the backend.
      const utcFrom = localToUtcQuery(from);
      const utcTo = !search.to && !search.from ? '' : localToUtcQuery(to);
      if (utcFrom) params.set('from', utcFrom);
      if (utcTo) params.set('to', utcTo);
      params.set('limit', String(PAGE_SIZE));
      params.set('offset', String(page * PAGE_SIZE));
      // Body search uses a dedicated `body_q` param so the backend
      // can route it to the bloom-filter-indexed `position` lookup
      // instead of the cheap `LIKE` on metadata columns. The server
      // silently ignores the param if the caller doesn't hold
      // `logs:read_bodies`, so the UI still works for users without
      // the perm — they just don't see the input.
      if (activeBodyQuery) {
        params.set('body_q', activeBodyQuery);
      }
      const qs = params.toString();
      return api<LogsResponse>(`${CATEGORY_API[category]}${qs ? `?${qs}` : ''}`, { signal });
    },
  });
  const loaded = logsQuery.data?.items ?? [];
  const logs = status === 'all' ? loaded : loaded.filter((l) => outcome(l) === status);
  const total = logsQuery.data?.total ?? 0;
  const loading = logsQuery.isPending;
  const error = logsQuery.error?.message ?? '';

  // A new result set starts with every row collapsed.
  useResetOnChange(
    JSON.stringify([category, activeQuery, activeBodyQuery, search.from, search.to, page]),
    () => setExpandedRow(null),
  );

  const [bodyPopoverOpen, setBodyPopoverOpen] = useState(false);

  const handleSearch = () => {
    setBodyPopoverOpen(false);
    if (searchInput === activeQuery && bodySearchInput === activeBodyQuery && !page) void logsQuery.refetch();
    updateSearch({ q: searchInput, body_q: bodySearchInput, page: 0 });
  };

  const clearBodySearch = () => {
    setBodySearchInput('');
    setBodyPopoverOpen(false);
    updateSearch({ body_q: '', page: 0 });
  };

  /**
   * Append a `key:value` (or `-key:value`) token to the active query and
   * re-search. If a positive `key:` token is already present, it is replaced
   * so users can click "+" on different rows to switch the filter instead
   * of stacking duplicates. Negative tokens with the same key+value are
   * also de-duplicated.
   */
  const updateFilter = useCallback(
    (key: string, rawValue: unknown, negate: boolean) => {
      if (rawValue === null || rawValue === undefined || rawValue === '') return;
      let value = String(rawValue);
      if (/[\s"\\]/.test(value)) value = JSON.stringify(value);
      const token = `${negate ? '-' : ''}${key}:${value}`;

      // Strip any existing positive `key:...` token (only one allowed at a time).
      let stripped = activeQuery.replace(
        new RegExp(String.raw`(?<![-\w])${key}:(?:"(?:\\.|[^"\\])*"|\S+)\s*`, 'g'),
        '',
      );
      // Also strip a duplicate of the exact token we are about to add (for
      // negatives, so clicking "−" twice on the same row is a no-op).
      stripped = stripped.replace(new RegExp(`\\B${escapeRegex(token)}(?:\\s|$)`, 'g'), '').trim();

      const next = stripped ? `${stripped} ${token}` : token;
      setSearchInput(next);
      updateSearch({ q: next, page: 0 });
    },
    [activeQuery, updateSearch],
  );

  // Stable references so memoized children (LogRow) don't re-render every
  // time the parent's state changes unrelated to filters.
  const handleAddFilter = useCallback(
    (key: string, rawValue: unknown) => updateFilter(key, rawValue, false),
    [updateFilter],
  );
  const handleExcludeFilter = useCallback(
    (key: string, rawValue: unknown) => updateFilter(key, rawValue, true),
    [updateFilter],
  );

  const handleCategoryChange = (v: string) => {
    if (!isLogCategory(v)) return;
    setExpandedRow(null);
    setSearchInput('');
    setBodySearchInput('');
    setBodyPopoverOpen(false);
    updateSearch({ category: v, page: 0, q: '', body_q: '' });
  };

  const setFrom = (v: string) => updateSearch({ from: v, page: 0 });
  const setTo = (v: string) => updateSearch({ to: v, page: 0 });
  const setPage = (p: number) => updateSearch({ page: p });

  const totalPages = Math.ceil(total / PAGE_SIZE);
  const allColumns = getColumns(category, t);
  const columns = allColumns.filter((c) => !hidden.includes(c.key));
  const compactColumns = columns.filter(
    (c) => !['created_at', 'status_code', 'status', 'level'].includes(c.key),
  );
  function download() {
    const href = URL.createObjectURL(new Blob([pageCsv(logs, columns)], { type: 'text/csv;charset=utf-8' }));
    const link = document.createElement('a');
    link.href = href;
    link.download = `thinkwatch-${category}-${page + 1}.csv`;
    link.click();
    setTimeout(() => URL.revokeObjectURL(href), 1000);
  }
  function toggleLive() {
    if (search.from || search.to || page || !live) {
      setSnapshot({ from: defaultFromLocal(), to: defaultToLocal() });
      updateSearch({ from: '', to: '', page: 0 });
      setLive(true);
      if (!search.from && !search.to && !page) void logsQuery.refetch();
    } else setLive(false);
  }
  const timeKey = getTimeKey(category);

  // Hint lives below the input as a tertiary, italicized example so the
  // input itself shows a neutral "Search…" — the previous full-syntax
  // placeholder looked indistinguishable from an applied filter and led
  // operators to chase "why is 101 in my status:200 results?" when in
  // fact no filter was applied.
  const syntaxHints: Record<LogCategory, string> = {
    gateway: 'model:gpt-4o provider:openai status_code:200',
    mcp: 'tool_name:search status:error',
    audit: 'action:provider.created resource:provider',
    access: 'method:POST path:/api/admin status_code:500',
    app: 'level:error target:auth',
  };

  const parsedActive = parseQuery(activeQuery);
  const activeFilterCount =
    Object.keys(parsedActive.params).filter((k) => k !== 'q').length +
    parsedActive.excludes.length +
    (parsedActive.params.q ? 1 : 0) +
    (canSearchBodies && activeBodyQuery.trim() ? 1 : 0);

  return (
    <div className="flex flex-col flex-1 min-h-[620px] sm:min-h-[520px] sm:px-2 sm:pt-1">
      <PageHeader
        title={request ? t('nav.logExplorer') : t('nav.systemLogs')}
        className="mb-4"
        actions={
          <>
            {status !== 'active' && (
              <>
                <Button variant="outline" aria-pressed={polling} onClick={toggleLive}>
                  {polling ? (
                    <>
                      <span className="size-2 rounded-full bg-emerald-500" />
                      {t('monitor.live')}
                      <Pause />
                    </>
                  ) : (
                    <>
                      <Play />
                      {t('monitor.resume')}
                    </>
                  )}
                </Button>
                <Button
                  variant="outline"
                  size="icon"
                  disabled={logsQuery.isFetching}
                  aria-label={t('common.refresh')}
                  onClick={() => void logsQuery.refetch()}
                >
                  <RefreshCw className={logsQuery.isFetching ? 'animate-spin' : ''} />
                </Button>
                <Button onClick={download} disabled={!logs.length}>
                  <Download />
                  {t('monitor.export')}
                </Button>
              </>
            )}
          </>
        }
      />
      <div className="mb-3 flex flex-wrap items-center gap-2">
        <Tabs value={category} onValueChange={handleCategoryChange}>
          <TabsList className="h-auto flex-wrap">
            {(request ? requestCategories : systemCategories).map((cat) => (
              <TabsTrigger key={cat} value={cat} title={t(`unifiedLogs.${cat}Desc`)}>
                {t(`unifiedLogs.${cat}`)}
              </TabsTrigger>
            ))}
          </TabsList>
        </Tabs>
        {category === 'gateway' && (
          <Button
            variant={status === 'active' ? 'secondary' : 'ghost'}
            aria-pressed={status === 'active'}
            onClick={() => setStatus(status === 'active' ? 'all' : 'active')}
          >
            <span className="size-1.5 rounded-full bg-sky-500" />
            {t('monitor.active')}
          </Button>
        )}
        {request && hasPermission('analytics:read_all') && (
          <Button
            className="ml-auto"
            variant="outline"
            onClick={() => {
              setFocusTrace(undefined);
              setTraceOpen(true);
            }}
          >
            <GitBranch />
            {t('nav.trace')}
          </Button>
        )}
      </div>
      {status === 'active' ? (
        <InFlightRequestsPanel
          onTrace={
            hasPermission('analytics:read_all')
              ? (id) => {
                  setFocusTrace(id);
                  setTraceOpen(true);
                }
              : undefined
          }
        />
      ) : (
        <>
          <div className="mb-3 flex flex-wrap items-center gap-2">
            <div className="relative min-w-[185px] flex-1">
              <Search className="pointer-events-none absolute left-2.5 top-1/2 h-4 w-4 -translate-y-1/2 text-muted-foreground" />
              <Input
                placeholder={t('logs.searchPlaceholder', 'Search…')}
                value={searchInput}
                onChange={(e) => setSearchInput(e.target.value)}
                onKeyDown={(e) => e.key === 'Enter' && handleSearch()}
                className="pl-8 font-mono text-sm"
              />
            </div>
            <Popover>
              <PopoverTrigger asChild>
                <Button variant="outline">
                  <Plus />
                  {t('filters.filter')}
                </Button>
              </PopoverTrigger>
              <PopoverContent className="w-72 space-y-2">
                <p className="text-xs text-muted-foreground">{t('filters.chooseField')}</p>
                {[
                  ...allColumns.filter((c) => c.filterKey),
                  ...(category === 'gateway'
                    ? [
                        { label: t('stats.group.user') + ' ID', filterKey: 'user_id', key: 'user_id' },
                        { label: t('logs.col.apiKeyId'), filterKey: 'api_key_id', key: 'api_key_id' },
                      ]
                    : []),
                ].map((c) => (
                  <form
                    key={c.key}
                    className="flex items-center gap-2"
                    onSubmit={(e) => {
                      e.preventDefault();
                      const value = new FormData(e.currentTarget).get('value');
                      if (value) handleAddFilter(c.filterKey!, value);
                      e.currentTarget.reset();
                    }}
                  >
                    <label className="flex flex-1 items-center gap-2 text-xs">
                      <span className="w-20 shrink-0">{c.label}</span>
                      <Input name="value" className="min-w-0 text-xs" placeholder={c.filterKey} />
                    </label>
                    <Button type="submit" size="icon-sm" aria-label={t('common.add') + ' ' + c.label}>
                      <Plus />
                    </Button>
                  </form>
                ))}
              </PopoverContent>
            </Popover>
            <DateTimeRangePicker
              className="shrink-0"
              from={from}
              to={to}
              onRangeChange={(from, to) => updateSearch({ from, to, page: 0 })}
              onFromChange={setFrom}
              onToChange={setTo}
            />
            <Button onClick={handleSearch} className="shrink-0">
              <Search className="h-4 w-4" />
              {t('common.search')}
            </Button>
          </div>

          {/* 第二行：正文搜索 Chip + 命中计数 + 语法示例 + UTC 提示 */}
          <div className="mb-2 flex flex-wrap items-center gap-2 text-xs text-muted-foreground">
            {canSearchBodies && (
              <Popover open={bodyPopoverOpen} onOpenChange={setBodyPopoverOpen}>
                {activeBodyQuery.trim() ? (
                  <div
                    className="inline-flex h-7 items-center rounded-md border bg-muted/40 text-xs shadow-xs"
                    title={t('logs.bodies.searchHint')}
                  >
                    <PopoverTrigger asChild>
                      <button
                        type="button"
                        className="inline-flex h-full items-center gap-1.5 rounded-l-md px-2 text-left transition-colors hover:bg-accent/60"
                      >
                        <FileText className="h-3 w-3 shrink-0 text-muted-foreground" />
                        <span className="text-muted-foreground">{t('logs.bodies.chipLabel')}</span>
                        <span className="text-muted-foreground/60">=</span>
                        <span className="max-w-[160px] truncate font-mono font-medium text-foreground">
                          {activeBodyQuery}
                        </span>
                      </button>
                    </PopoverTrigger>
                    <button
                      type="button"
                      onClick={clearBodySearch}
                      aria-label={t('logs.bodies.clearSearch')}
                      className="inline-flex h-full items-center rounded-r-md border-l border-border/60 px-1.5 text-muted-foreground hover:bg-accent hover:text-foreground"
                    >
                      <X className="h-3 w-3" />
                    </button>
                  </div>
                ) : (
                  <PopoverTrigger asChild>
                    <Button
                      variant="outline"
                      size="sm"
                      className="h-7 gap-1.5 border-dashed px-2 text-xs font-normal text-muted-foreground hover:text-foreground"
                      title={t('logs.bodies.searchHint')}
                    >
                      <FileText className="h-3 w-3" />
                      {t('logs.bodies.searchButton')}
                    </Button>
                  </PopoverTrigger>
                )}
                <PopoverContent align="start" className="w-80 space-y-2 p-3">
                  <div className="text-xs font-medium">{t('logs.bodies.searchButton')}</div>
                  <p className="text-[11px] text-muted-foreground">{t('logs.bodies.searchHint')}</p>
                  <div className="flex items-center gap-1.5">
                    <Input
                      autoFocus
                      placeholder={t('logs.bodies.searchPlaceholder')}
                      value={bodySearchInput}
                      onChange={(e) => setBodySearchInput(e.target.value)}
                      onKeyDown={(e) => {
                        if (e.key === 'Enter') {
                          e.preventDefault();
                          handleSearch();
                        }
                      }}
                      className="h-8 flex-1 font-mono text-xs"
                    />
                    <Button size="sm" className="h-8" onClick={handleSearch}>
                      {t('common.search')}
                    </Button>
                  </div>
                </PopoverContent>
              </Popover>
            )}

            {request && (
              <div className="flex items-center flex-wrap gap-1">
                <span>{t('monitor.page')}</span>
                {(
                  [
                    ['all', t('monitor.all')],
                    ['ok', t('stats.ok')],
                    ['failed', t('stats.failed')],
                    ['cancelled', t('stats.cancelled')],
                  ] as const
                ).map(([value, label]) => (
                  <button
                    key={value}
                    className="rounded-md px-2 py-1.5 hover:text-foreground aria-pressed:bg-violet-500/10 aria-pressed:text-violet-600 dark:aria-pressed:text-violet-300"
                    aria-pressed={status === value}
                    onClick={() => setStatus(value)}
                  >
                    {label}{' '}
                    {value === 'all' ? loaded.length : loaded.filter((r) => outcome(r) === value).length}
                  </button>
                ))}
              </div>
            )}
            {activeFilterCount === 0 ? (
              <span className="text-xs text-muted-foreground">
                {t('logs.noFilterShowingAll', 'No filter — showing all logs')}
                {` ${total.toLocaleString()} ${t('logs.totalCountSuffix', 'results')}`}
              </span>
            ) : (
              <span className="rounded border border-primary/40 bg-primary/10 px-1.5 py-0.5 text-[11px] font-medium text-primary">
                {t('logs.filterSummary', {
                  count: activeFilterCount,
                  matches: total.toLocaleString(),
                })}
              </span>
            )}

            <span className="hidden 2xl:inline text-[11px] opacity-75">
              {t('logs.syntaxHintLabel', 'Try')}: <code className="font-mono">{syntaxHints[category]}</code>
            </span>
            <span className="ml-auto text-[11px]">{t('logs.utcNotice')}</span>
            <Popover>
              <PopoverTrigger asChild>
                <Button variant="outline" size="icon-sm" aria-label={t('stats.columns')}>
                  <Columns3 />
                </Button>
              </PopoverTrigger>
              <PopoverContent align="end" className="w-64 space-y-2">
                {allColumns.map((c) => (
                  <div className="flex items-center gap-2 text-xs" key={c.key}>
                    <label className="flex flex-1 items-center gap-2">
                      <Checkbox
                        checked={!hidden.includes(c.key)}
                        disabled={columns.length === 1 && !hidden.includes(c.key)}
                        onCheckedChange={(yes) =>
                          setHidden(yes ? hidden.filter((k) => k !== c.key) : [...hidden, c.key])
                        }
                      />
                      {c.label}
                    </label>
                    <input
                      aria-label={c.label + ' (px)'}
                      className="w-24 accent-violet-500"
                      type="range"
                      min={90}
                      max={420}
                      value={widths[c.key] ?? 150}
                      onChange={(e) => setWidths({ ...widths, [c.key]: Number(e.target.value) })}
                    />
                  </div>
                ))}
              </PopoverContent>
            </Popover>
          </div>
          <QueryTokenChips
            input={activeQuery}
            onChange={(v) => {
              setSearchInput(v);
              updateSearch({ q: v, page: 0 });
            }}
          />

          {error && (
            <Alert variant="destructive" className="mb-4">
              <AlertDescription>{error}</AlertDescription>
            </Alert>
          )}

          <Card className="flex flex-col min-h-48 flex-1 py-0 gap-0 overflow-hidden">
            <CardContent className="p-0 overflow-auto flex-1 [&>[data-slot=table-container]]:overflow-visible">
              {loading ? (
                <div className="space-y-3 p-6">
                  {[...Array(5)].map((_, i) => (
                    <div key={i} className="flex items-center gap-4">
                      <Skeleton className="h-4 w-8" />
                      <Skeleton className="h-4 w-28" />
                      <Skeleton className="h-4 w-36" />
                      <Skeleton className="h-4 w-24" />
                    </div>
                  ))}
                </div>
              ) : logs.length === 0 ? (
                <div className="flex h-full flex-col items-center justify-center text-center">
                  <FileText className="h-10 w-10 text-muted-foreground mb-3" />
                  <p className="text-sm text-muted-foreground">{t('unifiedLogs.noLogs', 'No logs found.')}</p>
                </div>
              ) : (
                <>
                  <div className="divide-y md:hidden">
                    {logs.map((log) => (
                      <button
                        key={log.id}
                        className="flex flex-col w-full min-w-0 text-left gap-1.5 p-3 hover:bg-muted/40"
                        onClick={() => setExpandedRow(log)}
                      >
                        <span className="flex w-full items-center gap-2">
                          {columns
                            .filter((c) => ['status_code', 'status', 'level'].includes(c.key))
                            .map((c) => (
                              <span key={c.key}>{c.render?.(log[c.key], log)}</span>
                            ))}
                          <strong className="truncate text-sm">
                            {String(log[compactColumns[0]?.key] ?? log.id)}
                          </strong>
                          {columns.some((c) => c.key === 'created_at') && (
                            <span className="ml-auto shrink-0 text-xs text-muted-foreground">
                              {formatBackendTimestamp(log.created_at).replace(
                                /^.*?([0-9]{1,2}:[0-9]{2}:[0-9]{2}.*)$/,
                                '$1',
                              )}
                            </span>
                          )}
                          <ChevronRight className="size-3 shrink-0" />
                        </span>
                        <span className="flex w-full gap-3 text-xs text-muted-foreground">
                          {compactColumns
                            .slice(1)
                            .filter(
                              (c) => !['input_tokens', 'output_tokens', 'upstream_model'].includes(c.key),
                            )
                            .slice(0, 3)
                            .map((c) => (
                              <span key={c.key} className="truncate">
                                {c.render ? c.render(log[c.key], log) : String(log[c.key] ?? '—')}
                              </span>
                            ))}
                        </span>
                      </button>
                    ))}
                  </div>
                  <div className="hidden md:block [&>[data-slot=table-container]]:overflow-visible">
                    <Table>
                      <TableHeader className="sticky top-0 z-10 bg-card [&_tr]:border-b shadow-[inset_0_-1px_0_var(--border)]">
                        <TableRow>
                          <TableHead className="w-8" />
                          {columns.map((col) => (
                            <TableHead
                              style={{ minWidth: widths[col.key] }}
                              key={col.key}
                              className={col.align === 'right' ? 'text-right' : ''}
                            >
                              {col.label}
                            </TableHead>
                          ))}
                        </TableRow>
                      </TableHeader>
                      <TableBody>
                        {logs.map((log) => {
                          const rowTime = String(log[timeKey] ?? log.created_at ?? '');
                          return (
                            <TableRow
                              key={log.id}
                              className="cursor-pointer"
                              onClick={() => setExpandedRow(log)}
                            >
                              <TableCell>
                                <Button
                                  variant="ghost"
                                  size="icon-xs"
                                  aria-label={t('monitor.details') + ' ' + log.id}
                                >
                                  <ChevronRight className="h-3 w-3" />
                                </Button>
                              </TableCell>
                              {columns.map((col) => {
                                const val = log[col.key];
                                let display: React.ReactNode;
                                if (col.render) {
                                  display = col.render(val, log);
                                } else if (
                                  col.key === timeKey ||
                                  col.key === 'created_at' ||
                                  col.key === 'timestamp'
                                ) {
                                  display = formatBackendTimestamp(rowTime);
                                } else {
                                  display = val != null ? String(val) : '—';
                                }
                                // Click "+" to filter by this cell's value.
                                // Some columns display one field but filter on a
                                // different one (e.g. user_email column → user_id).
                                const filterValue = col.filterValueKey ? log[col.filterValueKey] : val;
                                const isFilterable =
                                  !!col.filterKey &&
                                  filterValue !== null &&
                                  filterValue !== undefined &&
                                  filterValue !== '';
                                return (
                                  <TableCell
                                    key={col.key}
                                    className={`text-sm ${col.align === 'right' ? 'text-right tabular-nums' : ''} ${col.mono ? 'font-mono' : ''}`}
                                  >
                                    <div
                                      className={`group/cell flex items-center gap-1 ${col.align === 'right' ? 'justify-end' : ''}`}
                                    >
                                      <span
                                        className="min-w-0 truncate"
                                        style={{
                                          maxWidth: widths[col.key] ?? (col.key === 'message' ? 410 : 215),
                                        }}
                                        title={String(val ?? '')}
                                      >
                                        {display}
                                        {col.key === 'status_code' &&
                                          typeof log.error_message === 'string' &&
                                          log.error_message && (
                                            <span className="ml-2 text-xs text-destructive">
                                              {log.error_message}
                                            </span>
                                          )}
                                      </span>
                                      {isFilterable && (
                                        <span className="flex shrink-0 items-center gap-0.5">
                                          <button
                                            type="button"
                                            title={`Filter: ${col.filterKey}:${filterValue}`}
                                            aria-label={`Add filter ${col.filterKey}=${filterValue}`}
                                            onClick={(e) => {
                                              e.stopPropagation();
                                              handleAddFilter(col.filterKey!, filterValue);
                                            }}
                                            className="opacity-0 focus-visible:opacity-100 group-hover/cell:opacity-60 hover:!opacity-100 hover:bg-accent rounded p-0.5 transition-opacity"
                                          >
                                            <Plus className="h-3 w-3" aria-hidden="true" />
                                          </button>
                                          <button
                                            type="button"
                                            title={`Exclude: -${col.filterKey}:${filterValue}`}
                                            aria-label={`Exclude filter ${col.filterKey}=${filterValue}`}
                                            onClick={(e) => {
                                              e.stopPropagation();
                                              handleExcludeFilter(col.filterKey!, filterValue);
                                            }}
                                            className="opacity-0 focus-visible:opacity-100 group-hover/cell:opacity-60 hover:!opacity-100 hover:bg-accent rounded p-0.5 transition-opacity"
                                          >
                                            <Minus className="h-3 w-3" aria-hidden="true" />
                                          </button>
                                        </span>
                                      )}
                                    </div>
                                  </TableCell>
                                );
                              })}
                            </TableRow>
                          );
                        })}
                      </TableBody>
                    </Table>
                  </div>
                </>
              )}
            </CardContent>
            <div data-slot="card-footer" className="flex items-center justify-between border-t px-3 py-1.5">
              <span className="text-xs text-muted-foreground">
                {total === 0
                  ? '0'
                  : `${page * PAGE_SIZE + 1}–${Math.min((page + 1) * PAGE_SIZE, total)} / ${total}`}
              </span>
              <Pagination className="mx-0 w-auto">
                <PaginationContent className="gap-0.5">
                  <PaginationItem>
                    <PaginationPrevious
                      text=""
                      size="icon"
                      className={`h-7 w-7 ${page === 0 ? 'pointer-events-none opacity-50' : ''}`}
                      onClick={(e: React.MouseEvent) => {
                        e.preventDefault();
                        if (page > 0) setPage(page - 1);
                      }}
                      aria-disabled={page === 0}
                    />
                  </PaginationItem>
                  <PaginationItem>
                    <span className="px-2 text-xs">
                      {page + 1} / {Math.max(totalPages, 1)}
                    </span>
                  </PaginationItem>
                  <PaginationItem>
                    <PaginationNext
                      text=""
                      size="icon"
                      className={`h-7 w-7 ${page >= totalPages - 1 ? 'pointer-events-none opacity-50' : ''}`}
                      onClick={(e: React.MouseEvent) => {
                        e.preventDefault();
                        if (page < totalPages - 1) setPage(page + 1);
                      }}
                      aria-disabled={page >= totalPages - 1}
                    />
                  </PaginationItem>
                </PaginationContent>
              </Pagination>
            </div>
          </Card>
        </>
      )}
      {expandedRow && (
        <Sheet
          open
          onOpenChange={(open) => {
            if (!open) setExpandedRow(null);
          }}
        >
          <SheetContent className="w-full sm:max-w-3xl overflow-y-auto p-5 sm:p-6">
            <SheetHeader className="p-0 pr-6">
              <SheetTitle className="flex items-center gap-2 break-all">
                {expandedRow.status_code != null && statusBadge(expandedRow.status_code)}
                {String(
                  expandedRow.model_id ??
                    expandedRow.tool_name ??
                    expandedRow.action ??
                    expandedRow.path ??
                    expandedRow.target ??
                    t('monitor.details'),
                )}
              </SheetTitle>
              <SheetDescription className="flex items-center gap-2 break-all">
                {expandedRow.id}
                <Button
                  variant="ghost"
                  size="icon-xs"
                  aria-label={t('common.copy') + ' ID'}
                  onClick={() => copy(expandedRow.id)}
                >
                  <Copy />
                </Button>
              </SheetDescription>
            </SheetHeader>
            <LogDetail log={expandedRow} category={category} timeKey={timeKey} />
          </SheetContent>
        </Sheet>
      )}
      {traceOpen && (
        <Sheet open onOpenChange={setTraceOpen}>
          <SheetContent className="w-full sm:max-w-3xl overflow-y-auto p-6">
            <SheetHeader className="p-0">
              <SheetTitle>{t('nav.trace')}</SheetTitle>
              <SheetDescription>{t('trace.subtitle')}</SheetDescription>
            </SheetHeader>
            <TraceLookup embedded initialId={focusTrace} />
          </SheetContent>
        </Sheet>
      )}
    </div>
  );
}
