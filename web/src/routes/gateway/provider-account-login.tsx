import { safeExternalHref } from '@/lib/utils';
import { useEffect, useId, useRef, useState } from 'react';
import { useTranslation } from 'react-i18next';
import { Alert, AlertDescription } from '@/components/ui/alert';
import { Badge } from '@/components/ui/badge';
import { Button } from '@/components/ui/button';
import { Input } from '@/components/ui/input';
import { Label } from '@/components/ui/label';
import { Tabs, TabsContent, TabsList, TabsTrigger } from '@/components/ui/tabs';
import { Textarea } from '@/components/ui/textarea';
import { api, apiDelete, apiPost } from '@/lib/api';
import type { ProviderProxy } from './provider-options-draft';
import { chatgptPlanLabel, type AccountMeta } from './provider-types';

const path = '/api/admin/providers/account-login';
const importPath = '/api/admin/providers/chatgpt-import';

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

interface ImportedResponse {
  id: string;
  account: AccountMeta;
}

export type AccountKind = 'chatgpt' | 'zai' | 'bigmodel';

/** 从 Codex `auth.json` 或常见导出 JSON 中提取 refresh_token / access_token / account_id */
function parseAuthJsonTokens(raw: string): {
  refreshToken: string;
  accessToken: string;
  accountId: string;
} | null {
  try {
    const parsed: unknown = JSON.parse(raw);
    if (!parsed || typeof parsed !== 'object') return null;
    const obj = parsed as Record<string, unknown>;
    const tokens =
      obj.tokens && typeof obj.tokens === 'object'
        ? (obj.tokens as Record<string, unknown>)
        : obj;
    const str = (v: unknown) => (typeof v === 'string' ? v.trim() : '');
    const refreshToken = str(tokens.refresh_token) || str(obj.refresh_token);
    const accessToken = str(tokens.access_token) || str(obj.access_token);
    const accountId = str(tokens.account_id) || str(obj.account_id);
    if (!refreshToken && !accessToken) return null;
    return { refreshToken, accessToken, accountId };
  } catch {
    return null;
  }
}

export function ProviderAccountLogin({
  kind,
  providerId,
  proxy,
  accountMeta,
  onAuthorized,
}: {
  kind: AccountKind;
  providerId?: string;
  proxy?: ProviderProxy | null;
  accountMeta?: AccountMeta | null;
  onAuthorized: (id: string | null) => void;
}) {
  const { t } = useTranslation();
  const fieldId = useId();
  const [mode, setMode] = useState<'device' | 'token'>('device');
  const [challenge, setChallenge] = useState<Challenge | null>(null);
  const [status, setStatus] = useState<Status | null>(null);
  const [starting, setStarting] = useState(false);

  // 令牌导入表单状态
  const [refreshToken, setRefreshToken] = useState('');
  const [accessToken, setAccessToken] = useState('');
  const [accountId, setAccountId] = useState('');
  const [authJsonText, setAuthJsonText] = useState('');
  const [parseError, setParseError] = useState('');
  const [importing, setImporting] = useState(false);
  const [importedAccount, setImportedAccount] = useState<AccountMeta | null>(null);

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
    setImportedAccount(null);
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

  async function importTokens() {
    const trimmedRefresh = refreshToken.trim();
    if (!trimmedRefresh) return;
    cancel();
    const current = generation.current;
    setImporting(true);
    setParseError('');
    try {
      const res = await apiPost<ImportedResponse>(importPath, {
        provider_id: providerId,
        proxy,
        refresh_token: trimmedRefresh,
        ...(accessToken.trim() ? { access_token: accessToken.trim() } : {}),
        ...(accountId.trim() ? { account_id: accountId.trim() } : {}),
      });
      if (generation.current !== current) {
        void apiDelete(path + '/' + res.id).catch(() => {});
        return;
      }
      id.current = res.id;
      setImportedAccount(res.account);
      setStatus({ status: 'approved' });
      onAuthorized(res.id);
      // 校验通过后立即清空页面上的明文输入框
      setRefreshToken('');
      setAccessToken('');
      setAccountId('');
      setAuthJsonText('');
    } catch (error) {
      if (generation.current === current) {
        setStatus({ status: 'failed', message: error instanceof Error ? error.message : undefined });
      }
    } finally {
      if (generation.current === current) setImporting(false);
    }
  }

  function applyAuthJson() {
    setParseError('');
    const parsed = parseAuthJsonTokens(authJsonText);
    if (!parsed) {
      setParseError(t('providers.tokenImport.invalidAuthJson'));
      return;
    }
    if (parsed.refreshToken) setRefreshToken(parsed.refreshToken);
    if (parsed.accessToken) setAccessToken(parsed.accessToken);
    if (parsed.accountId) setAccountId(parsed.accountId);
    setAuthJsonText('');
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
  const activeMeta = importedAccount ?? accountMeta;
  const planName = chatgptPlanLabel(activeMeta?.plan);

  const existingSummary = isChatgpt && activeMeta && (activeMeta.email || planName || activeMeta.needs_login) ? (
    <div className="flex flex-wrap items-center gap-2 rounded-md border bg-muted/30 px-3 py-2 text-xs">
      {activeMeta.email && <span className="font-medium">{activeMeta.email}</span>}
      {planName && <Badge variant="secondary">{planName}</Badge>}
      {activeMeta.needs_login && (
        <Badge variant="destructive">{t('providers.accountStatus.needsLogin')}</Badge>
      )}
      {activeMeta.needs_login && activeMeta.last_error && (
        <span className="w-full text-destructive">{activeMeta.last_error}</span>
      )}
    </div>
  ) : null;

  const devicePanel = (
    <div className="space-y-2">
      <Button
        type="button"
        variant="outline"
        disabled={starting || status?.status === 'pending'}
        onClick={() => void start()}
      >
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
            <a href={safeExternalHref(challenge.verification_url ?? challenge.authorize_url) ?? '#'} target="_blank" rel="noopener noreferrer">
              {t('providers.openAuthorization')}
            </a>
          </Button>
          <Button type="button" variant="ghost" onClick={cancel}>{t('common.cancel')}</Button>
        </div>
      )}
    </div>
  );

  if (!isChatgpt) {
    return (
      <div className="space-y-2">
        <p className="text-xs text-muted-foreground">{t('providers.zaiAccountHelp')}</p>
        {status?.status === 'approved' && (
          <Alert><AlertDescription>{t('providers.accountApproved')}</AlertDescription></Alert>
        )}
        {devicePanel}
        {status?.status === 'failed' && (
          <Alert variant="destructive">
            <AlertDescription>{status.message || t('providers.accountFailed')}</AlertDescription>
          </Alert>
        )}
      </div>
    );
  }

  return (
    <div className="space-y-2">
      {existingSummary}
      {status?.status === 'approved' && (
        <Alert><AlertDescription>{t('providers.accountApproved')}</AlertDescription></Alert>
      )}
      <Tabs
        value={mode}
        onValueChange={(next) => {
          setMode(next as 'device' | 'token');
          setParseError('');
        }}
      >
        <TabsList>
          <TabsTrigger value="device">{t('providers.tokenImport.modeDevice')}</TabsTrigger>
          <TabsTrigger value="token">{t('providers.tokenImport.modeToken')}</TabsTrigger>
        </TabsList>
        <TabsContent value="device" className="mt-2">
          {devicePanel}
        </TabsContent>
        <TabsContent value="token" className="mt-2 space-y-3 rounded-md border p-3">
          <p className="text-xs text-muted-foreground">{t('providers.tokenImport.hint')}</p>
          <div className="space-y-1.5">
            <Label htmlFor={`${fieldId}-refresh`}>{t('providers.tokenImport.refreshToken')}</Label>
            <Input
              id={`${fieldId}-refresh`}
              type="password"
              autoComplete="off"
              value={refreshToken}
              onChange={(event) => setRefreshToken(event.target.value)}
              placeholder="rt_..."
            />
          </div>
          <div className="space-y-1.5">
            <Label htmlFor={`${fieldId}-access`}>{t('providers.tokenImport.accessToken')}</Label>
            <Input
              id={`${fieldId}-access`}
              type="password"
              autoComplete="off"
              value={accessToken}
              onChange={(event) => setAccessToken(event.target.value)}
              placeholder={t('providers.tokenImport.accessTokenPlaceholder')}
            />
          </div>
          <div className="space-y-1.5">
            <Label htmlFor={`${fieldId}-account-id`}>{t('providers.tokenImport.accountId')}</Label>
            <Input
              id={`${fieldId}-account-id`}
              autoComplete="off"
              value={accountId}
              onChange={(event) => setAccountId(event.target.value)}
              placeholder={t('providers.tokenImport.accountIdPlaceholder')}
            />
          </div>
          <details className="space-y-2 text-xs">
            <summary className="cursor-pointer text-muted-foreground hover:text-foreground">
              {t('providers.tokenImport.pasteAuthJson')}
            </summary>
            <Textarea
              rows={3}
              className="font-mono text-xs"
              value={authJsonText}
              onChange={(event) => setAuthJsonText(event.target.value)}
              placeholder='{"tokens": {"access_token": "...", "refresh_token": "...", "account_id": "..."}}'
            />
            {parseError && <p className="text-destructive">{parseError}</p>}
            <Button type="button" size="sm" variant="secondary" disabled={!authJsonText.trim()} onClick={applyAuthJson}>
              {t('providers.tokenImport.parseAuthJson')}
            </Button>
          </details>
          <Button
            type="button"
            variant="outline"
            disabled={importing || !refreshToken.trim()}
            onClick={() => void importTokens()}
          >
            {importing ? t('common.loading') : t('providers.tokenImport.verifyAndImport')}
          </Button>
        </TabsContent>
      </Tabs>
      {status?.status === 'failed' && (
        <Alert variant="destructive">
          <AlertDescription>{status.message || t('providers.accountFailed')}</AlertDescription>
        </Alert>
      )}
    </div>
  );
}
