import { useState } from 'react';
import { useTranslation } from 'react-i18next';
import { api } from '@/lib/api';
import { Button } from '@/components/ui/button';
import { Label } from '@/components/ui/label';
import { Select, SelectContent, SelectItem, SelectTrigger, SelectValue } from '@/components/ui/select';
import { Textarea } from '@/components/ui/textarea';

const balanceSources = ['auto', 'off', 'openrouter', 'deepseek', 'moonshot', 'sub2api', 'newapi', 'thinkwatch'] as const;
type BalanceSource = typeof balanceSources[number];
export type ProviderProxy = 'direct' | 'system';

export interface ProviderOptions {
  proxy: ProviderProxy | null;
  forward_client_identity: boolean;
  extra_body: Record<string, unknown>;
  balance: BalanceSource;
}

export interface ProviderOptionsDraft extends Omit<ProviderOptions, 'extra_body'> {
  extraBody: string;
}

export function optionsDraft(saved?: ProviderOptions): ProviderOptionsDraft {
  return {
    proxy: saved?.proxy ?? null,
    forward_client_identity: saved?.forward_client_identity ?? false,
    balance: saved?.balance ?? 'auto',
    extraBody: Object.keys(saved?.extra_body ?? {}).length ? JSON.stringify(saved?.extra_body, null, 2) : '',
  };
}

export function providerOptions(draft: ProviderOptionsDraft): ProviderOptions | null {
  try {
    const extra: unknown = draft.extraBody.trim() ? JSON.parse(draft.extraBody) : {};
    if (!extra || typeof extra !== 'object' || Array.isArray(extra)) return null;
    return {
      proxy: draft.proxy,
      forward_client_identity: draft.forward_client_identity,
      balance: draft.balance,
      extra_body: extra as Record<string, unknown>,
    };
  } catch {
    return null;
  }
}

interface BalanceQuota {
  used: number;
  limit: number;
  unit: string;
}

interface Balance {
  wallet: { amount: number; currency: string } | null;
  quota: BalanceQuota | null;
  windows: (BalanceQuota & { window: string; resets_at_ms: number | null })[];
  spent: { amount: number; currency: string; period: string } | null;
  expires_at_ms: number | null;
  error: { text: string } | null;
}

function BalancePreview({ providerId }: { providerId: string }) {
  const { t, i18n } = useTranslation();
  const [loading, setLoading] = useState(false);
  const [balance, setBalance] = useState<Balance | null>(null);
  const [message, setMessage] = useState('');
  const format = new Intl.NumberFormat(i18n.language, { maximumFractionDigits: 4 });
  const quota = ({ used, limit, unit }: BalanceQuota) => `${format.format(used)} / ${format.format(limit)} ${unit}`;

  async function check() {
    setLoading(true);
    setMessage('');
    setBalance(null);
    try {
      const result = await api<Balance | null>(`/api/admin/providers/${providerId}/balance`);
      if (result?.error) setMessage(result.error.text);
      else if (result) setBalance(result);
      else setMessage(t('providers.balanceUnavailable'));
    } catch (error) {
      setMessage(error instanceof Error ? error.message : t('providers.balanceUnavailable'));
    } finally {
      setLoading(false);
    }
  }

  return (
    <div className="space-y-2">
      <Button type="button" variant="outline" disabled={loading} onClick={() => void check()}>
        {loading ? t('common.loading') : t('providers.readSavedBalance')}
      </Button>
      <div aria-live="polite" className="space-y-1 text-sm">
        {message && <p>{message}</p>}
        {balance?.wallet && <p>{t('providers.balanceWallet', { amount: format.format(balance.wallet.amount), unit: balance.wallet.currency })}</p>}
        {balance?.quota && <p>{t('providers.balanceQuota', { quota: quota(balance.quota) })}</p>}
        {balance?.windows.map((window, index) => <p key={index}>{window.window} · {quota(window)}</p>)}
        {balance?.spent && <p>{t('providers.balanceSpent', { amount: format.format(balance.spent.amount), unit: balance.spent.currency })} · {t(`providers.balancePeriod.${balance.spent.period}`)}</p>}
        {balance?.expires_at_ms && <p>{t('providers.balanceExpiry', { date: new Date(balance.expires_at_ms).toLocaleString(i18n.language) })}</p>}
      </div>
    </div>
  );
}

export function ProviderOptionsFields({ id, draft, onChange, forwardIdentity, readBalance, providerId }: {
  id: string;
  draft: ProviderOptionsDraft;
  onChange: (draft: ProviderOptionsDraft) => void;
  forwardIdentity: boolean;
  readBalance: boolean;
  providerId?: string;
}) {
  const { t } = useTranslation();
  return (
    <details className="rounded-md border p-3">
      <summary className="cursor-pointer text-sm font-medium">{t('providers.advanced')}</summary>
      <div className="mt-3 space-y-4">
        <div className="space-y-2">
          <Label htmlFor={`${id}-proxy`}>{t('providers.outboundProxy')}</Label>
          <Select value={draft.proxy ?? 'default'} onValueChange={(value) => onChange({ ...draft, proxy: value === 'default' ? null : value as ProviderProxy })}>
            <SelectTrigger id={`${id}-proxy`}><SelectValue /></SelectTrigger>
            <SelectContent>
              <SelectItem value="default">{t('providers.defaultProxy')}</SelectItem>
              <SelectItem value="direct">{t('providers.directProxy')}</SelectItem>
              <SelectItem value="system">{t('providers.systemProxy')}</SelectItem>
            </SelectContent>
          </Select>
        </div>
        {forwardIdentity && (
          <label className="flex items-center gap-2 text-sm">
            <input type="checkbox" checked={draft.forward_client_identity}
              onChange={(event) => onChange({ ...draft, forward_client_identity: event.target.checked })} />
            {t('providers.forwardClientIdentity')}
          </label>
        )}
        <div className="space-y-2">
          <Label htmlFor={`${id}-extra-body`}>{t('providers.extraRequestBody')}</Label>
          <Textarea id={`${id}-extra-body`} className="font-mono" value={draft.extraBody} placeholder="{}"
            aria-invalid={!providerOptions(draft)} onChange={(event) => onChange({ ...draft, extraBody: event.target.value })} />
          {!providerOptions(draft) && <p className="text-sm text-destructive">{t('providers.extraRequestBodyInvalid')}</p>}
        </div>
        {readBalance && (
          <div className="space-y-2">
            <Label htmlFor={`${id}-balance`}>{t('providers.balanceSource')}</Label>
            <Select value={draft.balance} onValueChange={(value) => onChange({ ...draft, balance: value as BalanceSource })}>
              <SelectTrigger id={`${id}-balance`}><SelectValue /></SelectTrigger>
              <SelectContent>
                {balanceSources.map((source) => <SelectItem key={source} value={source}>{t(`providers.balanceSources.${source}`)}</SelectItem>)}
              </SelectContent>
            </Select>
            {providerId && <BalancePreview key={providerId} providerId={providerId} />}
          </div>
        )}
      </div>
    </details>
  );
}
