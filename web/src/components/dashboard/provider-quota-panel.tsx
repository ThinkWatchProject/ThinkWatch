import { useQuery } from '@tanstack/react-query';
import { useNavigate } from '@tanstack/react-router';
import { useTranslation } from 'react-i18next';
import { AlertTriangle, ArrowUpRight } from 'lucide-react';
import { Badge } from '@/components/ui/badge';
import { Button } from '@/components/ui/button';
import { api, hasPermission } from '@/lib/api';
import { chatgptPlanLabel, type ProviderStatusSummary } from '@/routes/gateway/provider-types';

/**
 * 仪表盘中的上游余额与订阅额度紧凑状态条：
 * 仅在存在缓存余额、订阅额度或账号登录失效告警时渲染，避免无数据时占用首屏空间。
 */
export function ProviderQuotaStrip() {
  const { t, i18n } = useTranslation();
  const navigate = useNavigate();
  const canRead = hasPermission('providers:read');
  const query = useQuery({
    queryKey: ['admin', 'providers', 'status-summary'],
    queryFn: ({ signal }) => api<ProviderStatusSummary[]>('/api/admin/providers/status-summary', { signal }),
    enabled: canRead,
    staleTime: 60_000,
  });

  if (!canRead || !query.data) return null;

  const items = query.data.filter(
    (item) =>
      item.is_active
      && (item.account_meta?.needs_login
        || Boolean(item.subscription?.windows.length)
        || Boolean(item.balance?.wallet)
        || Boolean(item.balance?.quota)
        || Boolean(item.balance?.windows?.length)
        || Boolean(item.balance?.spent)),
  );
  if (items.length === 0) return null;

  const numFmt = new Intl.NumberFormat(i18n.language, { maximumFractionDigits: 4 });

  return (
    <div className="shrink-0 rounded-lg border bg-card px-3 py-2">
      <div className="mb-1.5 flex items-center justify-between gap-2">
        <span className="text-[11px] font-medium uppercase tracking-wider text-muted-foreground">
          {t('dashboard.providerQuotaEyebrow')}
        </span>
        <Button
          type="button"
          variant="ghost"
          size="sm"
          className="h-6 px-2 text-xs"
          onClick={() => void navigate({ to: '/gateway/providers' })}
        >
          {t('dashboard.manageProviders')}
          <ArrowUpRight className="ml-1 h-3 w-3" />
        </Button>
      </div>
      <div className="flex flex-wrap gap-2">
        {items.map((item) => {
          const planName = chatgptPlanLabel(item.account_meta?.plan);
          const tightest = item.subscription?.windows.reduce<
            { window: string; used_percent: number } | null
          >((acc, cur) => (!acc || cur.used_percent > acc.used_percent ? cur : acc), null);
          const warning = Boolean(item.account_meta?.needs_login) || (tightest != null && tightest.used_percent >= 90);
          return (
            <div
              key={item.provider_id}
              className={`flex items-center gap-2 rounded-md border px-2.5 py-1 text-xs ${
                warning ? 'border-destructive/50 bg-destructive/5' : 'bg-muted/30'
              }`}
            >
              {warning && <AlertTriangle className="h-3.5 w-3.5 text-destructive shrink-0" />}
              <span className="font-medium">{item.display_name || item.name}</span>
              {planName && <Badge variant="secondary" className="text-[10px] px-1.5 py-0">{planName}</Badge>}
              {item.account_meta?.needs_login && (
                <Badge variant="destructive" className="text-[10px] px-1.5 py-0">
                  {t('providers.accountStatus.needsLogin')}
                </Badge>
              )}
              {tightest && (
                <span className="text-muted-foreground">
                  {tightest.window} {Math.round(tightest.used_percent)}%
                </span>
              )}
              {(item.subscription?.reset_credits ?? 0) > 0 && (
                <Badge variant="outline" className="text-[10px] px-1 py-0">
                  {t('providers.resetCredits.available', { count: item.subscription?.reset_credits ?? 0 })}
                </Badge>
              )}
              {item.balance?.wallet && (
                <span className="text-muted-foreground">
                  {numFmt.format(item.balance.wallet.amount)} {item.balance.wallet.currency}
                </span>
              )}
              {!item.balance?.wallet && item.balance?.quota && (
                <span className="text-muted-foreground">
                  {numFmt.format(item.balance.quota.used)} / {numFmt.format(item.balance.quota.limit)} {item.balance.quota.unit}
                </span>
              )}
              {!item.balance?.wallet && !item.balance?.quota && (item.balance?.windows?.length ?? 0) > 0 && (
                <span className="text-muted-foreground">
                  {item.balance!.windows!.map((w) => `${w.window} ${numFmt.format(w.used)} / ${numFmt.format(w.limit)} ${w.unit}`).join(' · ')}
                </span>
              )}
              {!item.balance?.wallet
                && !item.balance?.quota
                && !(item.balance?.windows?.length)
                && item.balance?.spent && (
                <span className="text-muted-foreground">
                  {t('providers.balanceSpent', {
                    amount: numFmt.format(item.balance.spent.amount),
                    unit: item.balance.spent.currency,
                  })}
                  {' · '}
                  {t(`providers.balancePeriod.${item.balance.spent.period}`)}
                </span>
              )}
            </div>
          );
        })}
      </div>
    </div>
  );
}
