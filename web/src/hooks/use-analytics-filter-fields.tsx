import { useMemo } from 'react';
import { useTranslation } from 'react-i18next';
import { Cpu, KeyRound, Server, Users } from 'lucide-react';
import type { FilterField } from '@/components/filters/filter-bar';
import type { AnalyticsKeyOption } from '@/hooks/use-analytics-keys';
import type { TeamSummary } from '@/lib/types';

export interface AnalyticsFilterState {
  apiKeyId: string;
  teamId: string;
  model: string;
  provider: string;
  onApiKeyChange: (val: string) => void;
  onTeamChange: (val: string) => void;
  onModelChange: (val: string) => void;
  onProviderChange: (val: string) => void;
  analyticsKeys: AnalyticsKeyOption[];
  teams: TeamSummary[];
  models: string[];
  providers: string[];
}

/** 构造分析页（成本 / 用量）统一的动态筛选字段声明：API 密钥、团队、模型、提供商。 */
export function useAnalyticsFilterFields({
  apiKeyId,
  teamId,
  model,
  provider,
  onApiKeyChange,
  onTeamChange,
  onModelChange,
  onProviderChange,
  analyticsKeys,
  teams,
  models,
  providers,
}: AnalyticsFilterState): FilterField[] {
  const { t } = useTranslation();

  return useMemo<FilterField[]>(
    () => [
      {
        key: 'api_key_id',
        label: t('analytics.filterField.apiKey'),
        icon: <KeyRound className="h-3.5 w-3.5" />,
        value: apiKeyId,
        onChange: onApiKeyChange,
        searchPlaceholder: t('analytics.searchApiKeys'),
        emptyText: t('analytics.noMatchingApiKeys'),
        fallbackChipLabel: apiKeyId ? `${apiKeyId.slice(0, 8)}…` : undefined,
        options: analyticsKeys.map((k) => {
          const inactive = !k.is_active || k.archived || !!k.disabled_reason;
          const descParts = [`${k.key_prefix}…`, k.user_email].filter(Boolean);
          const tooltipParts = [
            `${k.name} (${k.key_prefix}…)`,
            k.user_email,
            inactive ? t('analytics.inactiveKeyTag') : null,
          ].filter(Boolean);
          return {
            value: k.id,
            aliases: k.lineage_id !== k.id ? [k.lineage_id] : undefined,
            label: k.name,
            chipLabel: k.name,
            description: descParts.join(' · '),
            badge: inactive ? t('analytics.inactiveKeyTag') : undefined,
            keywords: [
              k.name,
              k.key_prefix,
              k.user_email ?? '',
              k.cost_center ?? '',
              k.id,
              k.lineage_id,
            ].join(' '),
            tooltip: tooltipParts.join(' · '),
          };
        }),
      },
      {
        key: 'team_id',
        label: t('analytics.filterField.team'),
        icon: <Users className="h-3.5 w-3.5" />,
        value: teamId,
        onChange: onTeamChange,
        options: teams.map((team) => ({
          value: team.id,
          label: team.name,
        })),
      },
      {
        key: 'model',
        label: t('analytics.filterField.model'),
        icon: <Cpu className="h-3.5 w-3.5" />,
        value: model,
        onChange: onModelChange,
        searchPlaceholder: t('analytics.searchModels'),
        options: models.map((m) => ({
          value: m,
          label: m,
        })),
      },
      {
        key: 'provider',
        label: t('analytics.filterField.provider'),
        icon: <Server className="h-3.5 w-3.5" />,
        value: provider,
        onChange: onProviderChange,
        searchPlaceholder: t('analytics.searchProviders'),
        options: providers.map((p) => ({
          value: p,
          label: p,
        })),
      },
    ],
    [
      analyticsKeys,
      apiKeyId,
      model,
      models,
      onApiKeyChange,
      onModelChange,
      onProviderChange,
      onTeamChange,
      provider,
      providers,
      t,
      teamId,
      teams,
    ],
  );
}
