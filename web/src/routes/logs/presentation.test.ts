// @vitest-environment node
import { describe, expect, it } from 'vitest';
import { logSearch } from '../analytics/statistics';
import { parseQuery, removeFilterToken } from './query-parser';
import { auditDiff, outcome, pageCsv } from './presentation';

const entry = { id: '42', created_at: '2026-12-19 12:30:00' };

describe('log explorer', () => {
  it('distinguishes cancellation from failed requests and MCP timeouts', () => {
    expect(outcome({ ...entry, status_code: 499 })).toBe('cancelled');
    expect(outcome({ ...entry, status_code: 429 })).toBe('failed');
    expect(outcome({ ...entry, status: 'timeout' })).toBe('failed');
    expect(outcome({ ...entry, status: 'success' })).toBe('ok');
    expect(outcome(entry)).toBeUndefined();
  });
  it('shows only changed, new and removed audit fields', () => {
    expect(auditDiff({ before: { a: 1, b: false, same: [1] }, after: { a: 2, c: 0, same: [1] } })).toEqual([
      { key: 'a', before: 1, after: 2 },
      { key: 'b', before: false, after: undefined },
      { key: 'c', before: undefined, after: 0 },
    ]);
    expect(auditDiff({ message: 'ok' })).toEqual([]);
  });
  it('exports the selected fields with CSV quoting and formula protection', () => {
    const csv = pageCsv(
      [{ ...entry, name: ' =test,"x"', other: 'hidden' }],
      [{ label: '名称', key: 'name' }],
    );
    expect(csv).toBe('\uFEFF"ID","名称"\r\n"42","\' =test,""x"""');
  });
  it('round-trips a provider containing quotes and backslashes from statistics to logs', () => {
    const filter = { provider: '测试 "A" \\ B', model: 'gpt-5.5' };
    const { q } = logSearch(filter, 100, 200);
    expect(parseQuery(q).params).toEqual(filter);
    expect(removeFilterToken(q, 'provider', false)).toBe('model:"gpt-5.5"');
  });
});
