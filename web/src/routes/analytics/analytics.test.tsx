import { describe, expect, it, vi, beforeEach } from 'vitest';
import { screen, waitFor } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { renderWithQueryClient } from '@/test/render';
import type { AnalyticsKeyOption } from '@/hooks/use-analytics-keys';
import { UsagePage } from './usage';
import { CostsPage } from './costs';

const mockNavigate = vi.fn();
let mockSearch: Record<string, string | undefined> = {};

vi.mock('@tanstack/react-router', () => ({
  useNavigate: () => mockNavigate,
  useSearch: () => mockSearch,
}));

vi.mock('@/hooks/use-teams', () => ({
  useTeams: () => ({ teams: [], isLoading: false }),
}));

vi.mock('@/lib/api', () => ({
  api: vi.fn(),
  hasPermission: vi.fn(() => true),
}));

import { api } from '@/lib/api';

const mockApi = vi.mocked(api);

const SAMPLE_KEYS: AnalyticsKeyOption[] = [
  {
    id: '11111111-1111-1111-1111-111111111111',
    lineage_id: '11111111-1111-1111-1111-111111111111',
    name: 'codex',
    key_prefix: 'tw-a91f',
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

beforeEach(() => {
  vi.clearAllMocks();
  mockSearch = {};
});

describe('UsagePage 动态筛选与点击下钻', () => {
  it('将 URL 中的 api_key_id、model、provider 与 range 透传给用量与统计接口，并支持点击模型快速过滤', async () => {
    const user = userEvent.setup();
    mockSearch = { api_key_id: SAMPLE_KEYS[0].id, provider: 'openai', range: '7d' };
    mockApi.mockImplementation(async (url: string) => {
      if (url.startsWith('/api/analytics/keys')) return SAMPLE_KEYS;
      if (url.startsWith('/api/analytics/filters')) return SAMPLE_FILTERS;
      if (url.startsWith('/api/analytics/usage/stats')) {
        return { total_tokens: 12345, total_requests: 9 };
      }
      if (url.startsWith('/api/analytics/usage')) {
        return [
          {
            date: '2026-12-08',
            model_id: 'gpt-5',
            request_count: 9,
            input_tokens: 10000,
            output_tokens: 2345,
            total_cost: '0.1234',
          },
        ];
      }
      return [];
    });

    renderWithQueryClient(<UsagePage />);

    await waitFor(() => {
      expect(screen.getByRole('button', { name: 'gpt-5' })).toBeInTheDocument();
    });

    const calledUrls = mockApi.mock.calls.map(([u]) => String(u));
    expect(calledUrls).toContain(
      `/api/analytics/usage?api_key_id=${SAMPLE_KEYS[0].id}&provider=openai&range=7d`,
    );
    expect(calledUrls).toContain(
      `/api/analytics/usage/stats?api_key_id=${SAMPLE_KEYS[0].id}&provider=openai&range=7d`,
    );
    expect(screen.getAllByText('$0.1234').length).toBeGreaterThanOrEqual(2);

    // 点击明细表中的模型，添加 model 筛选 Chip
    await user.click(screen.getByRole('button', { name: 'gpt-5' }));
    expect(mockNavigate).toHaveBeenCalledWith(
      expect.objectContaining({
        to: '/analytics/usage',
        search: expect.objectContaining({
          api_key_id: SAMPLE_KEYS[0].id,
          provider: 'openai',
          model: 'gpt-5',
          range: '7d',
        }),
      }),
    );
  });
});

describe('CostsPage 动态筛选与点击下钻', () => {
  it('按 group_by=api_key 与多维筛选查询，点击密钥行自动下钻到该密钥的模型成本拆解', async () => {
    const user = userEvent.setup();
    mockSearch = { group_by: 'api_key', range: '30d' };
    mockApi.mockImplementation(async (url: string) => {
      if (url.startsWith('/api/analytics/keys')) return SAMPLE_KEYS;
      if (url.startsWith('/api/analytics/filters')) return SAMPLE_FILTERS;
      if (url.startsWith('/api/analytics/costs/stats')) {
        return { total_cost_mtd: '4.50', total_cost: '4.50', budget_usage_pct: null };
      }
      if (url.startsWith('/api/analytics/costs')) {
        return {
          items: [
            {
              dimensions: { api_key: 'codex (tw-a91f…)' },
              dimension_ids: { api_key: SAMPLE_KEYS[0].id },
              request_count: 15,
              input_tokens: 8000,
              output_tokens: 1500,
              total_cost: '4.5000',
            },
          ],
          total: {
            request_count: 15,
            input_tokens: 8000,
            output_tokens: 1500,
            total_cost: '4.5000',
          },
        };
      }
      return [];
    });

    renderWithQueryClient(<CostsPage />);

    const drillBtn = await screen.findByRole('button', { name: 'codex (tw-a91f…)' });
    await user.click(drillBtn);

    // 默认按 api_key 维度点击后，加上 api_key_id 并切回默认 model 维度（URL 省略 group_by）
    expect(mockNavigate).toHaveBeenCalledWith(
      expect.objectContaining({
        to: '/analytics/costs',
        search: {
          api_key_id: SAMPLE_KEYS[0].id,
          range: '30d',
        },
      }),
    );
  });
});
