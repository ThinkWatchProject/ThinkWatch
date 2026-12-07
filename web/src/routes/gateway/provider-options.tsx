import { useState } from 'react';
import { useTranslation } from 'react-i18next';
import { useQuery } from '@tanstack/react-query';
import { api } from '@/lib/api';
import { Button } from '@/components/ui/button';
import { Input } from '@/components/ui/input';
import { Label } from '@/components/ui/label';
import { Select, SelectContent, SelectItem, SelectTrigger, SelectValue } from '@/components/ui/select';
import { Textarea } from '@/components/ui/textarea';
import { UsageLimitsFields, usageDraft, usageLimits, type LimitDraft, type UsageLimit } from './provider-limits';

const balanceSources = ['auto', 'off', 'openrouter', 'deepseek', 'moonshot', 'sub2api', 'newapi', 'thinkwatch'] as const;
type BalanceSource = typeof balanceSources[number];
export type ProviderProxy = string;

export interface ProviderOptions {
  proxy: ProviderProxy | null;
  forward_client_identity: boolean;
  max_concurrent: number | null;
  limits: UsageLimit[];
  extra_body: Record<string, unknown>;
  balance: BalanceSource;
}

export interface ProviderOptionsDraft extends Omit<ProviderOptions, 'extra_body' | 'max_concurrent' | 'limits'> {
  extraBody: string;
  maxConcurrent: string;
  limits: LimitDraft[];
}

export function optionsDraft(saved?: ProviderOptions): ProviderOptionsDraft {
  return {
    proxy: saved?.proxy ?? null,
    limits: usageDraft(saved?.limits),
    maxConcurrent: saved?.max_concurrent?.toString() ?? '',
    forward_client_identity: saved?.forward_client_identity ?? false,
    balance: saved?.balance ?? 'auto',
    extraBody: Object.keys(saved?.extra_body ?? {}).length ? JSON.stringify(saved?.extra_body, null, 2) : '',
  };
}

function extraBody(text: string): Record<string, unknown> | null {
  try {
    const extra: unknown = text.trim() ? JSON.parse(text) : {};
    return extra && typeof extra === 'object' && !Array.isArray(extra) ? extra as Record<string, unknown> : null;
  } catch {
    return null;
  }
}

function concurrency(value: string): number | null {
  const parsed = Number(value);
  return /^\d+$/.test(value) && parsed >= 1 && parsed <= 1000 ? parsed : null;
}

export function providerOptions(draft: ProviderOptionsDraft): ProviderOptions | null {
  const limit = concurrency(draft.maxConcurrent);
  if (draft.maxConcurrent && limit === null) return null;
  const extra = extraBody(draft.extraBody);
  const limits = usageLimits(draft.limits);
  if (!extra || !limits) return null;
  return {
    proxy: draft.proxy,
    max_concurrent: limit,
    limits,
    forward_client_identity: draft.forward_client_identity,
    balance: draft.balance,
    extra_body: extra,
  };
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

interface SubscriptionQuota {
  windows: { window: string; used_percent: number; resets_at_ms: number | null }[];
  reset_credits: number | null;
}

export function SubscriptionQuotaPreview({ providerId }: { providerId: string }) {
  const { t, i18n } = useTranslation();
  const [loading, setLoading] = useState(false);
  const [quota, setQuota] = useState<SubscriptionQuota | null>(null);
  const [message, setMessage] = useState('');
  const percent = new Intl.NumberFormat(i18n.language, { maximumFractionDigits: 1, style: 'percent' });

  async function read() {
    setLoading(true);
    setMessage('');
    try {
      const result = await api<SubscriptionQuota | null>(`/api/admin/providers/${providerId}/subscription-quota`);
      setQuota(result);
      if (!result?.windows.length && result?.reset_credits == null) setMessage(t('providers.quotaUnavailable'));
    } catch (error) {
      setMessage(error instanceof Error ? error.message : t('providers.quotaUnavailable'));
    } finally {
      setLoading(false);
    }
  }

  return (
    <div className="space-y-2">
      <Button type="button" variant="outline" disabled={loading} onClick={() => void read()}>
        {loading ? t('common.loading') : t('providers.readSubscriptionQuota')}
      </Button>
      <div aria-live="polite" className="space-y-1 text-sm">
        {message && <p>{message}</p>}
        {quota?.windows.map((window) => (
          <div key={window.window} className="space-y-1">
            <div className="flex justify-between gap-2">
              <span>{window.window}</span>
              <span>{percent.format(window.used_percent / 100)}</span>
            </div>
            <progress aria-label={window.window} className="block w-full" max={100} value={window.used_percent} />
            {window.resets_at_ms && <p className="text-muted-foreground">{t('providers.quotaResets', {
              date: new Date(window.resets_at_ms).toLocaleString(i18n.language),
            })}</p>}
          </div>
        ))}
        {quota?.reset_credits != null && <p>{t('providers.quotaResetCredits', { count: quota.reset_credits })}</p>}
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
  const [expanded, setExpanded] = useState(false);
  const proxyNames = useQuery({
    queryKey: ['admin', 'providers', 'proxy-names'],
    queryFn: ({ signal }) => api<string[]>('/api/admin/providers/proxies', { signal }),
    enabled: expanded,
  });
  const customProxy = draft.proxy && !['direct', 'system'].includes(draft.proxy) ? draft.proxy : null;
  return (
    <details onToggle={(event) => setExpanded(event.currentTarget.open)} className="rounded-md border p-3">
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
              {customProxy && !proxyNames.data?.includes(customProxy) && <SelectItem value={customProxy}>{customProxy}</SelectItem>}
              {proxyNames.data?.map((name) => <SelectItem key={name} value={name}>{name}</SelectItem>)}
            </SelectContent>
          </Select>
          {proxyNames.isError && <p className="text-sm text-destructive">{t('providers.proxyNamesFailed')}</p>}
        </div>
        <div className="space-y-2">
          <Label htmlFor={`${id}-concurrency`}>{t('providers.maxConcurrent')}</Label>
          <Input id={`${id}-concurrency`} value={draft.maxConcurrent} inputMode="numeric"
            placeholder={t('providers.unlimitedConcurrency')}
            onChange={(event) => onChange({ ...draft, maxConcurrent: event.target.value })} />
          {draft.maxConcurrent && concurrency(draft.maxConcurrent) === null && (
            <p className="text-sm text-destructive">{t('providers.invalidConcurrency')}</p>
          )}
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
            aria-invalid={!extraBody(draft.extraBody)} onChange={(event) => onChange({ ...draft, extraBody: event.target.value })} />
          {!extraBody(draft.extraBody) && <p className="text-sm text-destructive">{t('providers.extraRequestBodyInvalid')}</p>}
        </div>
        <UsageLimitsFields id={id} drafts={draft.limits} onChange={(limits) => onChange({ ...draft, limits })} />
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
