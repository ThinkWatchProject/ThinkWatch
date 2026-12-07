import { useEffect, useRef, useState } from 'react';
import { useTranslation } from 'react-i18next';
import { Alert, AlertDescription } from '@/components/ui/alert';
import { Button } from '@/components/ui/button';
import { api, apiDelete, apiPost } from '@/lib/api';
import type { ProviderProxy } from './provider-options-draft';

const path = '/api/admin/providers/account-login';

interface Challenge {
  id: string;
  user_code?: string;
  verification_url?: string;
  authorize_url?: string;
}

interface Status {
  status: 'pending' | 'approved' | 'failed';
  message?: string;
}

export type AccountKind = 'chatgpt' | 'zai' | 'bigmodel';

export function ProviderAccountLogin({ kind, providerId, proxy, onAuthorized }: {
  kind: AccountKind;
  providerId?: string;
  proxy?: ProviderProxy | null;
  onAuthorized: (id: string | null) => void;
}) {
  const { t } = useTranslation();
  const [challenge, setChallenge] = useState<Challenge | null>(null);
  const [status, setStatus] = useState<Status | null>(null);
  const [starting, setStarting] = useState(false);
  const id = useRef<string | null>(null);
  const generation = useRef(0);

  useEffect(() => () => {
    generation.current += 1;
    if (id.current) void apiDelete(path + '/' + id.current).catch(() => {});
    id.current = null;
  }, []);

  function cancel() {
    generation.current += 1;
    onAuthorized(null);
    if (id.current) void apiDelete(path + '/' + id.current).catch(() => {});
    id.current = null;
    setChallenge(null);
    setStatus(null);
    setStarting(false);
  }

  async function start() {
    cancel();
    const current = generation.current;
    setStarting(true);
    try {
      const next = await apiPost<Challenge>(path, { kind, provider_id: providerId, proxy });
      if (generation.current !== current) {
        void apiDelete(path + '/' + next.id).catch(() => {});
        return;
      }
      id.current = next.id;
      setChallenge(next);
      setStatus({ status: 'pending' });
    } catch (error) {
      if (generation.current === current) {
        setStatus({ status: 'failed', message: error instanceof Error ? error.message : undefined });
      }
    } finally {
      if (generation.current === current) setStarting(false);
    }
  }

  const pendingId = status?.status === 'pending' ? challenge?.id : undefined;
  useEffect(() => {
    if (!pendingId) return;
    const controller = new AbortController();
    let timer: ReturnType<typeof setTimeout>;
    async function poll() {
      try {
        const next = await api<Status>(path + '/' + pendingId, { signal: controller.signal });
        if (controller.signal.aborted) return;
        setStatus(next);
        if (next.status === 'approved') onAuthorized(pendingId ?? null);
        if (next.status === 'pending') timer = setTimeout(poll, 2000);
      } catch (error) {
        if (!controller.signal.aborted) {
          setStatus({ status: 'failed', message: error instanceof Error ? error.message : undefined });
        }
      }
    }
    timer = setTimeout(poll, 2000);
    return () => {
      clearTimeout(timer);
      controller.abort();
    };
  }, [pendingId, onAuthorized]);

  const isChatgpt = kind === 'chatgpt';
  return (
    <div className="space-y-2">
      {!isChatgpt && <p className="text-xs text-muted-foreground">{t('providers.zaiAccountHelp')}</p>}
      {status?.status === 'approved' && (
        <Alert><AlertDescription>{t('providers.accountApproved')}</AlertDescription></Alert>
      )}
      <Button type="button" variant="outline" disabled={starting || status?.status === 'pending'} onClick={() => void start()}>
        {starting ? t('common.loading') : t(providerId || status?.status === 'approved'
          ? 'providers.accountReconnect'
          : 'providers.accountSignIn')}
      </Button>
      {status?.status === 'pending' && challenge && (
        <div className="space-y-2 rounded-md border p-3" aria-live="polite">
          {challenge.user_code && (
            <>
              <p className="text-sm text-muted-foreground">{t('providers.chatgptDeviceHelp')}</p>
              <code className="block select-all text-lg font-semibold">{challenge.user_code}</code>
            </>
          )}
          <Button variant="secondary" asChild>
            <a href={challenge.verification_url ?? challenge.authorize_url} target="_blank" rel="noreferrer">
              {t('providers.openAuthorization')}
            </a>
          </Button>
          <Button type="button" variant="ghost" onClick={cancel}>{t('common.cancel')}</Button>
        </div>
      )}
      {status?.status === 'failed' && (
        <Alert variant="destructive">
          <AlertDescription>{status.message || t('providers.accountFailed')}</AlertDescription>
        </Alert>
      )}
    </div>
  );
}
