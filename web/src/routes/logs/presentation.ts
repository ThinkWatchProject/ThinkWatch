export type LogCategory = 'gateway' | 'mcp' | 'audit' | 'access' | 'app';
export interface LogEntry {
  id: string;
  created_at: string;
  [key: string]: unknown;
}
export const requestCategories: LogCategory[] = ['gateway', 'mcp'];
export const systemCategories: LogCategory[] = ['audit', 'access', 'app'];
export type Outcome = 'all' | 'ok' | 'failed' | 'cancelled';
export function outcome(row: LogEntry): Exclude<Outcome, 'all'> | undefined {
  const code = Number(row.status_code);
  if (code === 499 || row.status === 'cancelled' || row.status === 'canceled') return 'cancelled';
  if ((code >= 200 && code < 400) || row.status === 'success' || row.status === 'ok') return 'ok';
  if (code >= 400 || row.status === 'error' || row.status === 'failed' || row.status === 'timeout')
    return 'failed';
}
export function pageCsv(rows: LogEntry[], columns: { label: string; key: string }[]) {
  function cell(value: unknown) {
    const raw = typeof value === 'object' && value !== null ? JSON.stringify(value) : String(value ?? '');
    return '"' + (/^\s*[=+@-]/.test(raw) ? "'" : '') + raw.replaceAll('"', '""') + '"';
  }
  return (
    '\uFEFF' +
    [['ID', ...columns.map((c) => c.label)], ...rows.map((r) => [r.id, ...columns.map((c) => r[c.key])])]
      .map((row) => row.map(cell).join(','))
      .join('\r\n')
  );
}
export function auditDiff(detail: unknown) {
  if (!detail || typeof detail !== 'object') return [];
  const { before, after } = detail as Record<string, unknown>;
  if (!before || !after || typeof before !== 'object' || typeof after !== 'object') return [];
  const a = before as Record<string, unknown>,
    b = after as Record<string, unknown>;
  return Array.from(new Set([...Object.keys(a), ...Object.keys(b)]))
    .filter((k) => JSON.stringify(a[k]) !== JSON.stringify(b[k]))
    .map((k) => ({ key: k, before: a[k], after: b[k] }));
}
