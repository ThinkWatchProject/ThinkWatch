import { describe, expect, it, vi, beforeEach } from 'vitest';
import { screen, waitFor } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { renderWithQueryClient } from '@/test/render';
import { ApiKeyFilter } from '@/components/filters/api-key-filter';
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

beforeEach(() => {
  vi.clearAllMocks();
  mockSearch = {};
});

describe('ApiKeyFilter', () => {
  it('支持按名称或前缀搜索并选择指定 API 密钥', async () => {
    const onChange = vi.fn();
    const user = userEvent.setup();
    renderWithQueryClient(
      <ApiKeyFilter keys={SAMPLE_KEYS} value="" onChange={onChange} />,
    );

    await user.click(screen.getByRole('combobox'));
    const searchInput = screen.getByRole('textbox');
    await user.type(searchInput, 'codex');

    expect(screen.getByText('codex')).toBeInTheDocument();
    expect(screen.queryByText('legacy-bot')).not.toBeInTheDocument();

    await user.click(screen.getByText('codex'));
    expect(onChange).toHaveBeenCalledWith(SAMPLE_KEYS[0].id);
  });
});

describe('UsagePage 按 API 密钥深链筛选', () => {
  it('将 URL 中的 api_key_id 与 range 透传给用量与统计接口', async () => {
    mockSearch = { api_key_id: SAMPLE_KEYS[0].id, range: '7d' };
    mockApi.mockImplementation(async (url: string) => {
      if (url.startsWith('/api/analytics/keys')) return SAMPLE_KEYS;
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
      expect(screen.getByText('gpt-5')).toBeInTheDocument();
    });

    const calledUrls = mockApi.mock.calls.map(([u]) => String(u));
    expect(calledUrls).toContain(
      `/api/analytics/usage?api_key_id=${SAMPLE_KEYS[0].id}&range=7d`,
    );
    expect(calledUrls).toContain(
      `/api/analytics/usage/stats?api_key_id=${SAMPLE_KEYS[0].id}&range=7d`,
    );
    expect(screen.getAllByText('$0.1234').length).toBeGreaterThanOrEqual(2);
  });
});

describe('CostsPage 支持 api_key 维度与密钥筛选', () => {
  it('按 group_by=api_key 与 api_key_id 查询并展示密钥费用行', async () => {
    mockSearch = { api_key_id: SAMPLE_KEYS[0].id, group_by: 'api_key', range: '30d' };
    mockApi.mockImplementation(async (url: string) => {
      if (url.startsWith('/api/analytics/keys')) return SAMPLE_KEYS;
      if (url.startsWith('/api/analytics/costs/stats')) {
        return { total_cost_mtd: '4.50', total_cost: '4.50', budget_usage_pct: null };
      }
      if (url.startsWith('/api/analytics/costs')) {
        return {
          items: [
            {
              dimensions: { api_key: 'codex (tw-a91f…)' },
              request_count: 15,
              input_tokens: 8000,
              output_tokens: 1500,
              total_cost: '4.5000',
            },
          ],
          total: { request_count: 15, input_tokens: 8000, output_tokens: 1500, total_cost: '4.5000' },
        };
      }
      return [];
    });

    renderWithQueryClient(<CostsPage />);

    await waitFor(() => {
      expect(screen.getAllByText('codex (tw-a91f…)').length).toBeGreaterThanOrEqual(2);
    });

    const calledUrls = mockApi.mock.calls.map(([u]) => String(u));
    expect(calledUrls).toContain(
      `/api/analytics/costs?api_key_id=${SAMPLE_KEYS[0].id}&group_by=api_key&range=30d`,
    );
    expect(calledUrls).toContain(
      `/api/analytics/costs/stats?api_key_id=${SAMPLE_KEYS[0].id}&range=30d&compare=true`,
    );
  });
});
