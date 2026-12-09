import { useState, type ReactNode } from 'react';
import { useTranslation } from 'react-i18next';
import { useQuery } from '@tanstack/react-query';
import { AlertCircle } from 'lucide-react';
import { toast } from 'sonner';
import { api, apiPost } from '@/lib/api';
import { Alert, AlertDescription, AlertTitle } from '@/components/ui/alert';
import { Button } from '@/components/ui/button';
import { Checkbox } from '@/components/ui/checkbox';
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from '@/components/ui/dialog';
import { Input } from '@/components/ui/input';
import { Label } from '@/components/ui/label';
import { Progress } from '@/components/ui/progress';
import { Select, SelectContent, SelectItem, SelectTrigger, SelectValue } from '@/components/ui/select';
import { Textarea } from '@/components/ui/textarea';
import { formatCoreMsg, type CoreMsg } from './core-msg';
import { UsageLimitsFields } from './provider-limits';
import {
  balanceSources,
  concurrency,
  extraBody,
  reasoningHistories,
  validReasoningHistoryGroup,
  type OnProxyFail,
  type ProviderOptionsDraft,
  type ProviderProxy,
  type ReasoningHistory,
} from './provider-options-draft';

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
  error: CoreMsg | null;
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
      if (result?.error) setMessage(formatCoreMsg(result.error, t));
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

interface ResetCreditView {
  id: string;
  reset_type: string;
  status: string;
  granted_at: string;
  expires_at?: string | null;
  title?: string | null;
  description?: string | null;
}

interface ResetCredits {
  available_count: number;
  credits: ResetCreditView[];
}

interface ResetCreditUsed {
  code: string;
  windows_reset: number;
}

/** 上游定义的可核销状态值，只有该状态允许使用 */
const RESET_CREDIT_AVAILABLE = 'available';

/** 生成一次核销操作的幂等键，供失败重试时复用 */
function newResetIdempotencyKey(providerId: string, creditId: string): string {
  return `${providerId}:${creditId}:${Date.now()}`;
}

export function SubscriptionQuotaPreview({
  providerId,
  isChatgpt = false,
}: {
  providerId: string;
  isChatgpt?: boolean;
}) {
  const { t, i18n } = useTranslation();
  const [loading, setLoading] = useState(false);
  const [quota, setQuota] = useState<SubscriptionQuota | null>(null);
  const [message, setMessage] = useState('');
  const [resets, setResets] = useState<ResetCredits | null>(null);
  const [resetsError, setResetsError] = useState('');
  const [confirming, setConfirming] = useState<{
    credit: ResetCreditView;
    idempotencyKey: string;
  } | null>(null);
  const [using, setUsing] = useState(false);
  const [confirmError, setConfirmError] = useState('');
  const percent = new Intl.NumberFormat(i18n.language, { maximumFractionDigits: 1, style: 'percent' });

  const resetStatusLabel = (status: string): string => {
    switch (status) {
      case 'available':
        return t('providers.resetCredits.statusAvailable');
      case 'redeemed':
        return t('providers.resetCredits.statusRedeemed');
      case 'expired':
        return t('providers.resetCredits.statusExpired');
      case 'revoked':
        return t('providers.resetCredits.statusRevoked');
      default:
        return status;
    }
  };

  const resetCodeLabel = (code: string): string => {
    switch (code) {
      case 'reset':
        return t('providers.resetCredits.codeReset');
      case 'nothing_to_reset':
        return t('providers.resetCredits.codeNothingToReset');
      case 'no_credit':
        return t('providers.resetCredits.codeNoCredit');
      case 'already_redeemed':
        return t('providers.resetCredits.codeAlreadyRedeemed');
      default:
        return code;
    }
  };

  async function read() {
    setLoading(true);
    setMessage('');
    setResetsError('');
    try {
      if (!isChatgpt) {
        const result = await api<SubscriptionQuota | null>(`/api/admin/providers/${providerId}/subscription-quota`);
        setQuota(result);
        setResets(null);
        if (!result?.windows.length) setMessage(t('providers.quotaUnavailable'));
        return;
      }
      // ChatGPT 账号并行读取额度窗口与重置卡清单，互不阻塞展示
      const [quotaRes, resetsRes] = await Promise.allSettled([
        api<SubscriptionQuota | null>(`/api/admin/providers/${providerId}/subscription-quota`),
        api<ResetCredits>(`/api/admin/providers/${providerId}/subscription-resets`),
      ]);
      if (quotaRes.status === 'fulfilled') {
        setQuota(quotaRes.value);
        if (!quotaRes.value?.windows.length && resetsRes.status !== 'fulfilled') {
          setMessage(t('providers.quotaUnavailable'));
        }
      } else {
        setQuota(null);
        setMessage(quotaRes.reason instanceof Error ? quotaRes.reason.message : t('providers.quotaUnavailable'));
      }
      if (resetsRes.status === 'fulfilled') {
        setResets(resetsRes.value);
      } else {
        setResets(null);
        setResetsError(
          resetsRes.reason instanceof Error ? resetsRes.reason.message : t('providers.resetCredits.loadFailed'),
        );
      }
    } catch (error) {
      setMessage(error instanceof Error ? error.message : t('providers.quotaUnavailable'));
    } finally {
      setLoading(false);
    }
  }

  function openConfirm(credit: ResetCreditView) {
    setConfirmError('');
    // 幂等键在发起确认时生成一次，失败后在同一弹窗重试时复用，避免重复扣卡
    setConfirming({
      credit,
      idempotencyKey: newResetIdempotencyKey(providerId, credit.id),
    });
  }

  async function consumeResetCredit() {
    if (!confirming) return;
    setUsing(true);
    setConfirmError('');
    try {
      const result = await apiPost<ResetCreditUsed>(
        `/api/admin/providers/${providerId}/subscription-resets`,
        {
          credit_id: confirming.credit.id,
          idempotency_key: confirming.idempotencyKey,
        },
      );
      const said = resetCodeLabel(result.code);
      if (result.code === 'reset') toast.success(said);
      else toast.info(said);
      setConfirming(null);
      await read();
    } catch (error) {
      setConfirmError(error instanceof Error ? error.message : t('providers.resetCredits.useFailed'));
    } finally {
      setUsing(false);
    }
  }

  const creditList = resets?.credits ?? [];
  const availableCount = creditList.filter((credit) => credit.status === RESET_CREDIT_AVAILABLE).length;

  return (
    <div className="space-y-3">
      <Button type="button" variant="outline" disabled={loading} onClick={() => void read()}>
        {loading ? t('common.loading') : t('providers.readSubscriptionQuota')}
      </Button>
      <div aria-live="polite" className="space-y-2 text-sm">
        {message && <p>{message}</p>}
        {quota?.windows.map((window) => (
          <div key={window.window} className="space-y-1">
            <div className="flex justify-between gap-2">
              <span>{window.window}</span>
              <span>{percent.format(window.used_percent / 100)}</span>
            </div>
            <Progress
              aria-label={window.window}
              value={Math.min(100, Math.max(0, window.used_percent))}
            />
            {window.resets_at_ms && <p className="text-muted-foreground">{t('providers.quotaResets', {
              date: new Date(window.resets_at_ms).toLocaleString(i18n.language),
            })}</p>}
          </div>
        ))}
        {isChatgpt && (resets != null || resetsError) && (
          <div className="space-y-2 border-t pt-2">
            <div className="flex items-baseline justify-between gap-2">
              <h4 className="font-medium">
                {t('providers.resetCredits.title')}
                {resets != null && ` · ${t('providers.resetCredits.available', { count: availableCount })}`}
              </h4>
            </div>
            <p className="text-xs text-muted-foreground">{t('providers.resetCredits.note')}</p>
            {resetsError ? (
              <p className="text-destructive">{resetsError}</p>
            ) : creditList.length === 0 ? (
              <p className="text-muted-foreground">{t('providers.resetCredits.empty')}</p>
            ) : (
              <ul className="space-y-2">
                {creditList.map((credit) => (
                  <li
                    key={credit.id}
                    className="flex items-center justify-between gap-2 rounded-md border px-3 py-2"
                  >
                    <div className="min-w-0">
                      <p className="truncate font-medium">
                        {credit.title ?? t('providers.resetCredits.defaultTitle')}
                      </p>
                      <p className="text-xs text-muted-foreground">
                        {resetStatusLabel(credit.status)}
                        {credit.status === RESET_CREDIT_AVAILABLE && credit.expires_at
                          && ` · ${t('providers.resetCredits.expires', { date: credit.expires_at.slice(0, 10) })}`}
                      </p>
                    </div>
                    <Button
                      type="button"
                      variant="outline"
                      size="sm"
                      disabled={credit.status !== RESET_CREDIT_AVAILABLE || using}
                      onClick={() => openConfirm(credit)}
                    >
                      {t('providers.resetCredits.useEllipsis')}
                    </Button>
                  </li>
                ))}
              </ul>
            )}
          </div>
        )}
      </div>

      <Dialog
        open={confirming != null}
        onOpenChange={(open) => {
          if (!open && !using) {
            setConfirming(null);
            setConfirmError('');
          }
        }}
      >
        <DialogContent>
          <DialogHeader>
            <DialogTitle>{t('providers.resetCredits.confirmTitle')}</DialogTitle>
            <DialogDescription>{t('providers.resetCredits.confirmDesc')}</DialogDescription>
          </DialogHeader>
          <Alert>
            <AlertCircle className="h-4 w-4" />
            <AlertTitle>{t('providers.resetCredits.notConsumedTitle')}</AlertTitle>
            <AlertDescription>{t('providers.resetCredits.notConsumedDesc')}</AlertDescription>
          </Alert>
          {confirmError && (
            <Alert variant="destructive">
              <AlertCircle className="h-4 w-4" />
              <AlertDescription>{confirmError}</AlertDescription>
            </Alert>
          )}
          <DialogFooter>
            <Button
              type="button"
              variant="outline"
              disabled={using}
              onClick={() => {
                setConfirming(null);
                setConfirmError('');
              }}
            >
              {t('common.cancel')}
            </Button>
            <Button type="button" disabled={using} onClick={() => void consumeResetCredit()}>
              {using ? t('common.loading') : t('providers.resetCredits.use')}
            </Button>
          </DialogFooter>
        </DialogContent>
      </Dialog>
    </div>
  );
}

type OptionFieldsProps = {
  id: string;
  draft: ProviderOptionsDraft;
  onChange: (draft: ProviderOptionsDraft) => void;
};

export function RequestOptions({ id, draft, onChange, forwardIdentity }: OptionFieldsProps & { forwardIdentity: boolean }) {
  const { t } = useTranslation();
  const groupValid = validReasoningHistoryGroup(draft.reasoningHistoryGroup);
  const reasoningHistoryLabel = (mode: ReasoningHistory): string => {
    switch (mode) {
      case 'auto':
        return t('providers.reasoningHistoryAuto');
      case 'reasoning-content':
        return t('providers.reasoningHistoryReasoningContent');
      case 'reasoning':
        return t('providers.reasoningHistoryReasoning');
      case 'content-blocks':
        return t('providers.reasoningHistoryContentBlocks');
      case 'disabled':
        return t('providers.reasoningHistoryDisabled');
    }
  };
  return (
    <>
      <div className="space-y-2">
        <Label htmlFor={`${id}-extra-body`}>{t('providers.extraRequestBody')}</Label>
        <Textarea id={`${id}-extra-body`} rows={2} className="min-h-12 font-mono" value={draft.extraBody} placeholder="{}"
          aria-invalid={!extraBody(draft.extraBody)} onChange={(event) => onChange({ ...draft, extraBody: event.target.value })} />
        {!extraBody(draft.extraBody) && <p className="text-sm text-destructive">{t('providers.extraRequestBodyInvalid')}</p>}
      </div>
      <div className="grid gap-3 sm:grid-cols-2">
        <div className="space-y-2">
          <Label htmlFor={`${id}-reasoning-history`}>{t('providers.reasoningHistory')}</Label>
          <Select
            value={draft.reasoning_history}
            onValueChange={(value) => onChange({ ...draft, reasoning_history: value as ReasoningHistory })}
          >
            <SelectTrigger id={`${id}-reasoning-history`}><SelectValue /></SelectTrigger>
            <SelectContent>
              {reasoningHistories.map((mode) => (
                <SelectItem key={mode} value={mode}>{reasoningHistoryLabel(mode)}</SelectItem>
              ))}
            </SelectContent>
          </Select>
        </div>
        <div className="space-y-2">
          <Label htmlFor={`${id}-reasoning-group`}>{t('providers.reasoningHistoryGroup')}</Label>
          <Input
            id={`${id}-reasoning-group`}
            value={draft.reasoningHistoryGroup}
            aria-invalid={!groupValid}
            placeholder={t('providers.reasoningHistoryGroupPlaceholder')}
            onChange={(event) => onChange({ ...draft, reasoningHistoryGroup: event.target.value })}
          />
          {!groupValid && <p className="text-sm text-destructive">{t('providers.reasoningHistoryGroupInvalid')}</p>}
        </div>
      </div>
      <div className="flex flex-col gap-2">
        <div className="flex items-center gap-2">
          <Checkbox
            id={`${id}-prompt-cache-key`}
            checked={draft.use_client_prompt_cache_key}
            onCheckedChange={(checked) =>
              onChange({ ...draft, use_client_prompt_cache_key: checked === true })
            }
          />
          <Label htmlFor={`${id}-prompt-cache-key`} className="font-normal">
            {t('providers.useClientPromptCacheKey')}
          </Label>
        </div>
        {forwardIdentity && (
          <div className="flex items-center gap-2">
            <Checkbox
              id={`${id}-forward-identity`}
              checked={draft.forward_client_identity}
              onCheckedChange={(checked) =>
                onChange({ ...draft, forward_client_identity: checked === true })
              }
            />
            <Label htmlFor={`${id}-forward-identity`} className="font-normal">
              {t('providers.forwardClientIdentity')}
            </Label>
          </div>
        )}
      </div>
    </>
  );
}

export function NetworkOptions({ id, draft, onChange, readBalance, providerId, active = true, children }: OptionFieldsProps & {
  readBalance: boolean;
  providerId?: string;
  active?: boolean;
  children: ReactNode;
}) {
  const { t } = useTranslation();
  const proxyNames = useQuery({
    queryKey: ['admin', 'providers', 'proxy-names'],
    queryFn: ({ signal }) => api<string[]>('/api/admin/providers/proxies', { signal }),
    enabled: active,
  });
  const customProxy = draft.proxy && !['direct', 'system'].includes(draft.proxy) ? draft.proxy : null;
  return (
    <>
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
      {draft.proxy !== 'direct' && (
        <div className="space-y-2">
          <Label htmlFor={`${id}-on-proxy-fail`}>{t('providers.onProxyFail')}</Label>
          <Select
            value={draft.on_proxy_fail}
            onValueChange={(value) => onChange({ ...draft, on_proxy_fail: value as OnProxyFail })}
          >
            <SelectTrigger id={`${id}-on-proxy-fail`}><SelectValue /></SelectTrigger>
            <SelectContent>
              <SelectItem value="fail">{t('providers.onProxyFailFail')}</SelectItem>
              <SelectItem value="direct">{t('providers.onProxyFailDirect')}</SelectItem>
            </SelectContent>
          </Select>
        </div>
      )}
      <div className="space-y-2">
        <Label htmlFor={`${id}-concurrency`}>{t('providers.maxConcurrent')}</Label>
        <Input id={`${id}-concurrency`} value={draft.maxConcurrent} inputMode="numeric"
          aria-invalid={Boolean(draft.maxConcurrent) && concurrency(draft.maxConcurrent) === null}
          placeholder={t('providers.unlimitedConcurrency')}
          onChange={(event) => onChange({ ...draft, maxConcurrent: event.target.value })} />
        {draft.maxConcurrent && concurrency(draft.maxConcurrent) === null && (
          <p className="text-sm text-destructive">{t('providers.invalidConcurrency')}</p>
        )}
      </div>
      {children}
      <UsageLimitsFields id={id} drafts={draft.limits} onChange={(limits) => onChange({ ...draft, limits })} />
      {readBalance && (
        <div className="space-y-2">
          <Label htmlFor={`${id}-balance`}>{t('providers.balanceSource')}</Label>
          <Select value={draft.balance} onValueChange={(value) => onChange({ ...draft, balance: value as ProviderOptionsDraft['balance'] })}>
            <SelectTrigger id={`${id}-balance`}><SelectValue /></SelectTrigger>
            <SelectContent>
              {balanceSources.map((source) => <SelectItem key={source} value={source}>{t(`providers.balanceSources.${source}`)}</SelectItem>)}
            </SelectContent>
          </Select>
          {providerId && <BalancePreview key={providerId} providerId={providerId} />}
        </div>
      )}
    </>
  );
}
