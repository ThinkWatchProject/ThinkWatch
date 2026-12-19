import { describe, expect, it, vi, beforeEach } from 'vitest';
import { screen } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { renderWithQueryClient } from '@/test/render';
import type { AnalyticsKeyOption } from '@/hooks/use-analytics-keys';
import { UsagePage } from './index';
import {
  add,
  amount,
  csv,
  drillPatch,
  empty,
  logSearch,
  periodBounds,
  summarize,
  validateSearch,
  validDates,
} from './statistics';

const mockNavigate = vi.fn();
let mockSearch: Record<string, string | undefined> = {};

vi.mock('@tanstack/react-router', () => ({
  useNavigate: () => mockNavigate,
  useSearch: () => mockSearch,
}));

vi.mock('@/lib/api', () => ({
  api: vi.fn(),
  hasPermission: vi.fn(() => true),
}));

import { api, hasPermission } from '@/lib/api';

const mockApi = vi.mocked(api);

const SAMPLE_KEYS: AnalyticsKeyOption[] = [
  {
    id: '11111111-1111-1111-1111-111111111111',
    lineage_id: '11111111-1111-1111-1111-111111111111',
    name: 'codex',
    key_prefix: 'tw-a91f',
    user_id: 'user1',
    user_email: 'alice@example.com',
    cost_center: 'eng',
    is_active: true,
    disabled_reason: null,
    archived: false,
  },
  {
    id: '22222222-2222-2222-2222-222222222222',
    lineage_id: '22222222-2222-2222-2222-222222222222',
    name: 'legacy-bot',
    key_prefix: 'tw-b22e',
    user_id: null,
    user_email: 'bob@example.com',
    cost_center: null,
    is_active: false,
    disabled_reason: 'revoked',
    archived: true,
  },
];

const SAMPLE_FILTERS = {
  models: ['gpt-5', 'claude-4'],
  providers: ['openai', 'anthropic'],
};

const sample = {
  ...empty(),
  requests: 9,
  input: 10000,
  output: 2345,
  cost: '0.1234',
  bucket: 86400,
  ids: ['gpt-5'],
  labels: ['gpt-5'],
};
beforeEach(() => {
  vi.clearAllMocks();
  mockSearch = {};
  vi.mocked(hasPermission).mockReturnValue(true);
  mockApi.mockImplementation(async (url: string) => {
    if (url.startsWith('/api/analytics/keys')) return SAMPLE_KEYS;
    if (url.startsWith('/api/analytics/filters')) return SAMPLE_FILTERS;
    if (url.startsWith('/api/analytics/statistics')) {
      const params = new URL(url, 'http://localhost').searchParams;
      return [
        {
          ...sample,
          bucket: Number(params.get('from')),
          ...(params.get('group_by') === 'api_key'
            ? { ids: [SAMPLE_KEYS[0].id], labels: ['codex (tw-a91f…)'] }
            : {}),
        },
      ];
    }
    if (url.startsWith('/api/analytics/costs/stats')) return { budget_usage_pct: 40 };
    return [];
  });
});
const queries = () =>
  mockApi.mock.calls
    .filter(([url]) => url.startsWith('/api/analytics/statistics'))
    .map(([url]) => Object.fromEntries(new URL(url, 'http://localhost').searchParams));

describe('UsagePage', () => {
  it('switches the range and the trend interval separately without losing filters', async () => {
    const user = userEvent.setup();
    mockSearch = { range: '7d', provider: 'openai', metric: 'cost', interval: 'hour' };
    renderWithQueryClient(<UsagePage />);
    await screen.findByRole('table');
    expect(screen.getByRole('radio', { name: '7d', checked: true })).toBeVisible();
    await user.click(screen.getByRole('radio', { name: 'Day' }));
    expect(mockNavigate).toHaveBeenLastCalledWith({
      to: '/analytics/usage',
      search: { ...mockSearch, interval: 'day' },
    });
    await user.click(screen.getByRole('radio', { name: '30d' }));
    expect(mockNavigate).toHaveBeenLastCalledWith({
      to: '/analytics/usage',
      search: {
        range: '30d',
        provider: 'openai',
        metric: 'cost',
        interval: undefined,
        start: undefined,
        end: undefined,
      },
    });
    localStorage.removeItem('analytics.period');
  });
  it('retains filters on model drilldown and switches to provider breakdown', async () => {
    const user = userEvent.setup();
    mockSearch = { range: '7d', provider: 'openai', api_key_id: SAMPLE_KEYS[0].id };
    renderWithQueryClient(<UsagePage />);
    const model = await screen.findByRole('button', { name: 'gpt-5' });
    expect(queries()).toEqual([
      expect.objectContaining({
        api_key_id: SAMPLE_KEYS[0].id,
        provider: 'openai',
        group_by: 'model',
        interval: 'hour',
      }),
    ]);
    expect(screen.getAllByText('$0.1234').length).toBeGreaterThanOrEqual(2);
    await user.click(model);
    expect(mockNavigate).toHaveBeenCalledWith({
      to: '/analytics/usage',
      search: { ...mockSearch, model: 'gpt-5', group_by: 'provider' },
    });
  });
  it('drills from key cost into models using the stable ID', async () => {
    mockSearch = { range: '30d', group_by: 'api_key', metric: 'cost' };
    renderWithQueryClient(<UsagePage />);
    await userEvent.click(await screen.findByRole('button', { name: 'codex (tw-a91f…)' }));
    expect(queries()[0]).toMatchObject({ group_by: 'api_key', interval: 'day' });
    expect(mockNavigate).toHaveBeenCalledWith({
      to: '/analytics/usage',
      search: { ...mockSearch, group_by: 'model', api_key_id: SAMPLE_KEYS[0].id },
    });
  });
  it('uses a single source for metrics, with no privileged queries for own usage', async () => {
    vi.mocked(hasPermission).mockReturnValue(false);
    mockSearch = { group_by: 'provider', metric: 'requests', range: '7d', user_id: 'user1' };
    renderWithQueryClient(<UsagePage />);
    await screen.findByRole('table');
    await userEvent.click(screen.getByRole('button', { name: 'Estimated cost', pressed: false }));
    expect(mockNavigate).toHaveBeenCalledWith({
      to: '/analytics/usage',
      search: { ...mockSearch, metric: 'cost' },
    });
    expect(queries()).toHaveLength(1);
    expect(mockApi.mock.calls.some(([url]) => url.startsWith('/api/admin/'))).toBe(false);
  });
});
describe('statistics', () => {
  it('validates UTC dates and limits the range to 90 calendar days', () => {
    expect(validDates('2026-01-01', '2026-03-31')).toBe(true);
    expect(validDates('2026-01-01', '2026-04-01')).toBe(false);
    expect(validDates('2026-02-29', '2026-03-01')).toBe(false);
    expect(periodBounds('yesterday', undefined, undefined, Date.parse('2026-05-01T03:00Z'))).toEqual(
      periodBounds('custom', '2026-04-30', '2026-04-30'),
    );
    expect(
      validateSearch({ range: 'custom', start: 'x', group_by: 'bad,model,user,model', provider: ' test ' }),
    ).toEqual({ group_by: 'model,user', provider: 'test' });
  });
  it('combines duplicate dimensions and buckets, excluding the comparison from totals', () => {
    const result = summarize(
      [sample, { ...sample, cost: '0.1' }, { ...sample, bucket: 0 }],
      86400,
      93600,
      'hour',
      'unknown',
    );
    expect(result.groups).toHaveLength(1);
    expect(result.previous.requests).toBe(9);
    expect(result.total).toMatchObject({ requests: 18, cost: '0.2234' });
    expect(result.points.get(90000)?.requests).toBe(0);
    expect(amount(result.total, 'tokens')).toBe(24690);
  });
  it('uses weighted denominators and distinguishes unknown cost from zero', () => {
    const a = add(
      { ...empty(), requests: 2, success: 1, throttled: 1, input: 100, read: 50, timed: 1, latency: 200 },
      { ...empty(), requests: 4, success: 3, input: 400, read: 100, timed: 3, latency: 1000 },
    );
    expect(amount(a, 'success')).toBe(80);
    expect(amount(a, 'latency')).toBe(300);
    expect(amount(a, 'cache')).toBe(30);
    expect(amount(a, 'cost')).toBe(0);
    expect(amount({ ...a, unpriced: 6 }, 'cost')).toBeNull();
    expect(amount(empty(), 'success')).toBeNull();
  });
  it('exports safely quoted UTF-8 CSV with decimal precision and blank unpriced costs', () => {
    const { groups } = summarize([{ ...sample, labels: ['=a,"b"'], unpriced: 9 }], 86400, 90000, 'hour', '?');
    expect(csv(groups, ['model'])).toContain(`"'=a,""b"""`);
    expect(csv(groups, ['model'])).toContain('"12345","","9"');
    expect(csv(summarize([sample], 86400, 90000, 'hour', '?').groups, [])).toContain('"0.1234"');
  });
  it('keeps both dimensions when opening logs, without treating combined teams as one UUID', () => {
    const p = drillPatch(['team', 'provider'], ['abc', 'Account 01']);
    expect(logSearch(p, 86400, 90000).q).toBe('team_id:"abc" provider:"Account 01"');
    expect(logSearch(p, 86400, 90000).to).toMatch(/59\.999$/);
    expect(drillPatch(['team'], ['a,b'])).toEqual({});
  });
});
