import { useQuery } from '@tanstack/react-query';
import { api } from '@/lib/api';

export interface AnalyticsKeyOption {
  user_id: string | null;
  id: string;
  lineage_id: string;
  name: string;
  key_prefix: string;
  user_email: string | null;
  cost_center: string | null;
  is_active: boolean;
  disabled_reason: string | null;
  archived: boolean;
}

/** 按当前所选团队加载调用方分析权限范围内可见的 API 密钥列表（按 lineage_id 去重）。 */
export function useAnalyticsKeys(teamId: string) {
  const query = useQuery({
    queryKey: ['analytics', 'keys', { team_id: teamId }],
    queryFn: ({ signal }) =>
      api<AnalyticsKeyOption[]>(
        `/api/analytics/keys${teamId ? `?team_id=${encodeURIComponent(teamId)}` : ''}`,
        { signal },
      ),
  });
  return {
    keys: query.data ?? [],
    isLoading: query.isPending,
  };
}
