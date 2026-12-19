import { useMemo } from 'react';
import { useQuery } from '@tanstack/react-query';
import { api } from '@/lib/api';

export interface AnalyticsFilterOptions {
  models: string[];
  providers: string[];
}

export interface ApiKeyUsageSummary {
  api_key_id: string;
  request_count: number;
  total_tokens: number;
  total_cost: string;
}

const EMPTY_OPTIONS: AnalyticsFilterOptions = { models: [], providers: [] };

/** 加载分析页当前权限与时间窗内真实产生过调用的模型与供应商候选项。 */
export function useAnalyticsFilters(range: string, teamId: string, from: number, to: number) {
  const query = useQuery({
    queryKey: ['analytics', 'filters', { range, team_id: teamId, from, to }],
    queryFn: ({ signal }) => {
      const params = new URLSearchParams({ from: String(from), to: String(to) });
      if (range) params.set('range', range);
      if (teamId) params.set('team_id', teamId);
      const qs = params.toString();
      return api<AnalyticsFilterOptions>(`/api/analytics/filters${qs ? `?${qs}` : ''}`, {
        signal,
      });
    },
  });
  const data = query.data ?? EMPTY_OPTIONS;
  return {
    models: data.models,
    providers: data.providers,
    isLoading: query.isPending,
  };
}

/** 批量获取当前调用方可见范围内各 API 密钥的汇总用量（供 API 密钥列表页一次拉取）。 */
export function useApiKeyUsageSummary(range: string = '30d', enabled = true) {
  const query = useQuery({
    queryKey: ['analytics', 'keys', 'summary', { range }],
    queryFn: ({ signal }) =>
      api<ApiKeyUsageSummary[]>(
        `/api/analytics/keys/summary?range=${encodeURIComponent(range)}`,
        { signal },
      ),
    enabled,
  });

  const summaryByKeyId = useMemo(() => {
    const map = new Map<string, ApiKeyUsageSummary>();
    for (const item of query.data ?? []) {
      map.set(item.api_key_id, item);
    }
    return map;
  }, [query.data]);

  return {
    summaryByKeyId,
    isLoading: enabled && query.isPending,
  };
}
