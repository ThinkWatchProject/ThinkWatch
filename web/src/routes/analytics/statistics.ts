import Decimal from 'decimal.js';
import { format } from 'date-fns';

export const metrics = ['requests', 'tokens', 'cost', 'success', 'latency', 'cache'] as const;
export type Metric = (typeof metrics)[number];
export const dimensions = ['model', 'provider', 'api_key', 'user', 'team', 'cost_center'] as const;
export type Dimension = (typeof dimensions)[number];
export const periods = ['today', 'yesterday', '24h', '7d', '30d', 'mtd', 'custom'] as const;
export type Period = (typeof periods)[number];
export type Filters = Partial<Record<'api_key_id' | 'team_id' | 'user_id' | 'provider' | 'model', string>>;
export type Search = Filters & {
  range?: Period;
  start?: string;
  end?: string;
  group_by?: string;
  metric?: Metric;
  interval?: 'hour' | 'day';
};
export const filterKeys = ['api_key_id', 'team_id', 'user_id', 'model', 'provider'] as const;
export function parseGroups(s?: string): Dimension[] {
  const list = Array.from(
    new Set(s?.split(',').filter((v): v is Dimension => dimensions.some((d) => d === v))),
  );
  return list.length ? list.slice(0, 2) : ['model'];
}
export function validateSearch(s: Record<string, unknown>): Search {
  const result: Search = {};
  for (const key of filterKeys) {
    const v = s[key];
    if (typeof v === 'string' && v.trim()) result[key] = v.trim();
  }
  const metric = metrics.find((m) => m === s.metric);
  if (metric) result.metric = metric;
  const range = periods.find((r) => r === s.range);
  if (range && range !== 'custom') result.range = range;
  if (
    range === 'custom' &&
    typeof s.start === 'string' &&
    typeof s.end === 'string' &&
    validDates(s.start, s.end)
  ) {
    Object.assign(result, { range, start: s.start, end: s.end });
  }
  if (s.interval === 'hour' || s.interval === 'day') result.interval = s.interval;
  if (typeof s.group_by === 'string') result.group_by = parseGroups(s.group_by).join(',');
  return result;
}
const day = 86400;
export function validDates(a: string, b: string) {
  const date = (s: string) =>
    /^\d{4}-\d{2}-\d{2}$/.test(s) &&
    Number.isFinite(Date.parse(s)) &&
    new Date(s).toISOString().slice(0, 10) === s;
  return (
    date(a) &&
    date(b) &&
    a >= '1970-01-02' &&
    b <= '2099-12-31' &&
    a <= b &&
    Date.parse(b) - Date.parse(a) < 90 * day * 1000
  );
}

export function periodBounds(range: Period, start?: string, end?: string, now = Date.now()) {
  const current = Math.floor(now / 1000);
  const midnight = Math.floor(current / day) * day;
  const d = new Date(now);
  if (range === 'custom' && start && end && validDates(start, end))
    return { from: Date.parse(start) / 1000, to: Date.parse(end) / 1000 + day };
  const from =
    range === 'today'
      ? midnight
      : range === 'yesterday'
        ? midnight - day
        : range === '24h'
          ? current - day
          : range === 'mtd'
            ? Date.UTC(d.getUTCFullYear(), d.getUTCMonth(), 1) / 1000
            : midnight - (range === '30d' ? 29 : 6) * day;
  return { from, to: range === 'yesterday' ? midnight : Math.max(from + 1, current) };
}
export function statisticsUrl(s: Search, from: number, to: number, interval: string, group: string) {
  const q = new URLSearchParams({ from: String(from), to: String(to), interval, group_by: group });
  for (const key of filterKeys) if (s[key]) q.set(key, s[key]);
  return '/api/analytics/statistics?' + q;
}

const sums = [
  'requests',
  'input',
  'output',
  'read',
  'written',
  'success',
  'throttled',
  'cancelled',
  'unpriced',
  'timed',
  'latency',
  'slow',
  'fast',
] as const;
export type Counts = Record<(typeof sums)[number], number> & { cost: string };
export type Bucket = Counts & { bucket: number; ids: string[]; labels: string[] };
export type Group = {
  key: string;
  name: string;
  ids: string[];
  labels: string[];
  total: Counts;
  points: Map<number, Counts>;
};
export function empty(): Counts {
  return {
    requests: 0,
    input: 0,
    output: 0,
    read: 0,
    written: 0,
    success: 0,
    throttled: 0,
    cancelled: 0,
    unpriced: 0,
    timed: 0,
    latency: 0,
    slow: 0,
    fast: 0,
    cost: '0',
  };
}
export function add(a: Counts, b: Counts) {
  for (const k of sums) a[k] += b[k];
  a.cost = new Decimal(a.cost).plus(b.cost).toFixed();
  return a;
}
export function amount(r: Counts, m: Metric): number | null {
  switch (m) {
    case 'requests':
      return r.requests;
    case 'tokens':
      return r.input + r.output;
    case 'cost':
      return r.requests && r.requests === r.unpriced ? null : Number(r.cost);
    case 'success':
      return r.requests > r.throttled ? (100 * r.success) / (r.requests - r.throttled) : null;
    case 'latency':
      return r.timed ? r.latency / r.timed : null;
    case 'cache':
      return r.input ? (100 * r.read) / r.input : null;
  }
}
export function display(v: number | null, m: Metric, short = false) {
  if (v === null) return '—';
  if (m === 'cost')
    return (
      '$' +
      v.toLocaleString('en-US', { minimumFractionDigits: 2, maximumFractionDigits: v > 0 && v < 1 ? 6 : 2 })
    );
  if (m === 'success' || m === 'cache') return v.toFixed(2) + '%';
  if (m === 'latency') return v >= 1000 ? (v / 1000).toFixed(2) + ' s' : Math.round(v) + ' ms';
  return v.toLocaleString('en-US', { notation: short ? 'compact' : 'standard', maximumFractionDigits: 2 });
}
function addPoint(points: Map<number, Counts>, b: Bucket) {
  points.set(b.bucket, add(points.get(b.bucket) ?? empty(), b));
}
export function summarize(
  rows: Bucket[],
  from: number,
  to: number,
  interval: 'hour' | 'day',
  unknown: string,
) {
  const groups = new Map<string, Group>();
  const points = new Map<number, Counts>();
  const total = empty(),
    previous = empty();
  const step = interval === 'day' ? 86400 : 3600;
  for (let i = Math.floor(from / step) * step; i < to; i += step) points.set(i, empty());
  for (const b of rows) {
    if (!b.bucket) {
      add(previous, b);
      continue;
    }
    const key = JSON.stringify(b.ids);
    let g = groups.get(key);
    if (!g) {
      const labels = b.labels.map((l) => (!l || l === '(none)' ? unknown : l));
      g = { key, name: labels.join(' / '), labels, ids: b.ids, points: new Map(), total: empty() };
      groups.set(key, g);
    }
    add(total, b);
    addPoint(points, b);
    add(g.total, b);
    addPoint(g.points, b);
  }
  return { total, previous, points, groups: [...groups.values()] };
}
export type Summary = ReturnType<typeof summarize>;
export function drillPatch(dims: Dimension[], ids: string[]): Search {
  const patch: Search = {};
  dims.forEach((d, i) => {
    if (!ids[i] || ids[i] === '(none)' || d === 'cost_center' || (d === 'team' && ids[i].includes(',')))
      return;
    patch[d === 'team' ? 'team_id' : d === 'user' ? 'user_id' : d === 'api_key' ? 'api_key_id' : d] = ids[i];
  });
  return patch;
}
export function logSearch(filters: Filters, from: number, to: number) {
  const local = (seconds: number) => format(new Date(seconds * 1000), "yyyy-MM-dd'T'HH:mm:ss");
  return {
    category: 'gateway',
    from: local(from),
    to: local(to - 1) + '.999',
    q: filterKeys
      .filter((key) => filters[key])
      .map((key) => key + ':' + JSON.stringify(filters[key]))
      .join(' '),
  };
}
export function csv(rows: Group[], headers: string[]) {
  function cell(v: string | number) {
    const raw = String(v);
    return '"' + (/^[\s]*[=+@-]/.test(raw) ? "'" : '') + raw.replaceAll('"', '""') + '"';
  }
  const values = rows.map(({ labels, total: r }) => [
    ...labels,
    r.requests,
    r.input,
    r.output,
    r.read,
    r.written,
    r.input + r.output,
    amount(r, 'cost') === null ? '' : r.cost,
    r.unpriced,
    ...(['success', 'latency', 'cache'] as Metric[]).map((m) => amount(r, m)?.toFixed(3) ?? ''),
  ]);
  return '\uFEFF' + [headers, ...values].map((row) => row.map(cell).join(',')).join('\r\n');
}
