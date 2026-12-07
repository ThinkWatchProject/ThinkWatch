import { ComboboxInput } from '@/components/combobox-input';
import { useState, type FormEvent } from 'react';
import { useTranslation } from 'react-i18next';
import i18n from '@/i18n';
import { Button } from '@/components/ui/button';
import { Input } from '@/components/ui/input';
import { Label } from '@/components/ui/label';
import { Select, SelectContent, SelectItem, SelectTrigger, SelectValue } from '@/components/ui/select';
import {
  Dialog,
  DialogContent,
  DialogHeader,
  DialogTitle,
  DialogDescription,
  DialogFooter,
} from '@/components/ui/dialog';
import { AlertCircle, Zap, Loader2, CheckCircle2, XCircle, Check, ChevronDown } from 'lucide-react';
import { HeaderEditor } from '@/components/header-editor';
import { Alert, AlertDescription } from '@/components/ui/alert';
import { apiPost, apiPatch } from '@/lib/api';
import { ScrollArea } from '@/components/ui/scroll-area';
import { Collapsible, CollapsibleContent, CollapsibleTrigger } from '@/components/ui/collapsible';
import { toast } from 'sonner';
import { ProviderAccountLogin, type AccountKind } from './provider-account-login';
import type { Provider, TestResult } from './provider-types';
import { ProviderOptionsFields, SubscriptionQuotaPreview, optionsDraft, providerOptions, type ProviderOptions, type ProviderProxy } from './provider-options';
import { PROVIDER_PRESETS, nameFromAddress, protocolsFor, providerTypeFor, type ProviderPreset, type ProviderProtocol } from './provider-presets';
import { DEFAULT_MIN_SPEED_WINDOW_SECS, minSpeedFields } from './provider-min-speed';

const defaultHeadersForType = (type: string): [string, string][] => {
  switch (type) {
    case 'openai': return [];
    case 'anthropic': return [['x-api-key', ''], ['anthropic-version', '2023-06-01']];
    case 'google': return [['x-goog-api-key', '']];
    case 'azure_v1':
    case 'azure_openai': return [['api-key', '']];
    case 'bedrock': return [];
    default: return [];
  }
};

const authHeaderKey: Record<string, string | null> = {
  openai: 'Authorization',
  anthropic: 'x-api-key',
  google: 'x-goog-api-key',
  azure_openai: 'api-key',
  azure_v1: 'api-key',
  bedrock: null,
  custom: 'x-api-key',
};

type BedrockAuthMode = 'aksk' | 'apikey' | 'imdsv2';

/**
 * The header an API key field edits, if the provider has one. A Bedrock
 * API key is a bearer token in `Authorization`, and a Bedrock provider
 * that sends one is not SigV4-signed, so Bedrock has the field only when
 * it authenticates that way.
 */
const apiKeyHeaderFor = (type: string, bedrockApiKey: boolean) =>
  type === 'bedrock' ? (bedrockApiKey ? 'Authorization' : null) : (authHeaderKey[type] ?? null);

// `Authorization` carries a bearer token; the other auth headers take the
// bare key. An empty field stays empty rather than becoming "Bearer " — a
// blank value is what keeps a saved secret on edit.
const wrapAuthValue = (header: string, token: string) =>
  header.toLowerCase() === 'authorization' && token ? `Bearer ${token}` : token;
const unwrapAuthValue = (header: string, value: string) =>
  header.toLowerCase() === 'authorization' ? value.replace(/^Bearer\s*/i, '') : value;

const baseUrlLabel = (t: (key: string) => string, type: string) =>
  type === 'bedrock' ? t('providers.awsRegion') :
  type === 'azure_openai' || type === 'azure_v1' ? t('providers.azureEndpoint') :
  t('providers.baseUrl');

const protocolLabels: Record<Exclude<ProviderProtocol, ''>, string> = {
  'openai-chat': 'OpenAI Chat Completions',
  'openai-responses': 'OpenAI Responses',
  anthropic: 'Anthropic Messages',
  gemini: 'Google Gemini',
  bedrock: 'Amazon Bedrock',
};

type ProviderConnectionConfig = {
  options?: ProviderOptions;
  preset?: ProviderPreset['id'];
  upstream_protocol?: ProviderProtocol;
  aws_access_key_id?: string;
  aws_secret_access_key?: string;
  aws_session_token?: string;
  aws_instance_role?: boolean;
};

const openAiPreset = PROVIDER_PRESETS.find((preset) => preset.id === 'openai')!;

function TestResultPanel({ testResult }: { testResult: TestResult | null }) {
  const { t } = useTranslation();
  if (!testResult) return null;
  const modelCount = testResult.model_count ?? testResult.models?.length;
  const showStats = testResult.success && testResult.latency_ms != null && modelCount != null;
  return (
    <div className="space-y-2">
      <Alert variant={testResult.success ? 'default' : 'destructive'}>
        {testResult.success ? <CheckCircle2 className="h-4 w-4" /> : <XCircle className="h-4 w-4" />}
        <AlertDescription>
          <div>{testResult.message}</div>
          {showStats && (
            <div className="mt-1 flex items-center gap-1 text-xs text-muted-foreground">
              <Check className="h-3 w-3" aria-hidden="true" />
              <span>
                {t('providers.testResult.latencyAndModels', {
                  latency: testResult.latency_ms,
                  count: modelCount,
                })}
              </span>
            </div>
          )}
        </AlertDescription>
      </Alert>
      {testResult.models && testResult.models.length > 0 && (
        <Collapsible className="space-y-2">
          <CollapsibleTrigger className="group flex items-center gap-1 text-xs text-muted-foreground hover:text-foreground">
            <ChevronDown className="h-3 w-3 transition-transform group-data-[state=open]:rotate-180" />
            {t('providers.testResult.showModels')}
          </CollapsibleTrigger>
          <CollapsibleContent>
            <ScrollArea className="h-32 rounded-md border p-2">
              <ul className="space-y-0.5 text-xs font-mono">
                {testResult.models.map((m) => <li key={m}>{m}</li>)}
              </ul>
            </ScrollArea>
          </CollapsibleContent>
        </Collapsible>
      )}
    </div>
  );
}

function TestConnectionButton({
  testing,
  disabled,
  onClick,
}: {
  testing: boolean;
  disabled: boolean;
  onClick: () => void;
}) {
  const { t } = useTranslation();
  return (
    <Button type="button" variant="outline" disabled={disabled} onClick={onClick}>
      {testing ? <Loader2 className="mr-1 h-4 w-4 animate-spin" /> : <Zap className="mr-1 h-4 w-4" />}
      {testing ? t('providers.testing') : t('providers.testConnection')}
    </Button>
  );
}

interface TestRequest {
  provider_type: string;
  base_url: string;
  headers: [string, string][];
  /** Bedrock access keys, as the create request carries them. */
  config?: ProviderConnectionConfig;
  /**
   * Set when testing an already-saved provider: the server fills any
   * blank header value, and access keys the request has none of, from
   * that provider's stored secrets, which the edit dialog never sees
   * (they come back redacted).
   */
  provider_id?: string;
  proxy?: ProviderProxy | null;
}

async function handleTestConnection(
  { headers, ...req }: TestRequest,
  setTesting: (v: boolean) => void,
  setTestResult: (v: TestResult | null) => void,
) {
  setTesting(true);
  setTestResult(null);
  try {
    const res = await apiPost<TestResult>('/api/admin/providers/test', {
      ...req,
      headers: headers.filter(([k]) => k.trim()).map(([k, v]) => ({ key: k, value: v })),
    });
    setTestResult(res);
  } catch (err) {
    setTestResult({ success: false, message: err instanceof Error ? err.message : i18n.t('common.error') });
  } finally {
    setTesting(false);
  }
}

const headerPresets = (t: (key: string) => string) => [
  { label: t('mcpServers.presetUserId'), header: ['X-User-Id', '{{user_id}}'] as [string, string] },
  { label: t('mcpServers.presetUserEmail'), header: ['X-User-Email', '{{user_email}}'] as [string, string] },
];

// ---------------------------------------------------------------------------
// Create Provider Dialog
// ---------------------------------------------------------------------------

/**
 * "Stop when generation is slower than [ ] tokens/s for [20] s": the
 * provider's minimum generation speed, checked as it is typed.
 */
function MinSpeedRow({ id, rate, window, onRateChange, onWindowChange }: {
  id: string;
  rate: string;
  window: string;
  onRateChange: (v: string) => void;
  onWindowChange: (v: string) => void;
}) {
  const { t } = useTranslation();
  const valid = minSpeedFields(rate, window) !== null;
  return (
    <div className="space-y-2">
      <Label htmlFor={id}>{t('providers.minSpeed')}</Label>
      <div className="flex flex-wrap items-center gap-2 text-sm">
        <span>{t('providers.minSpeedBefore')}</span>
        <Input
          id={id}
          className="w-20"
          inputMode="numeric"
          aria-label={t('providers.minSpeedRate')}
          aria-invalid={!valid}
          value={rate}
          onChange={(e) => onRateChange(e.target.value)}
        />
        <span>{t('providers.minSpeedMiddle')}</span>
        <Input
          className="w-16"
          inputMode="numeric"
          aria-label={t('providers.minSpeedWindow')}
          aria-invalid={!valid}
          value={window}
          onChange={(e) => onWindowChange(e.target.value)}
        />
        <span>{t('providers.minSpeedAfter')}</span>
      </div>
      {valid ? (
        <p className="text-xs text-muted-foreground">{t('providers.minSpeedHint')}</p>
      ) : (
        <p className="text-xs text-destructive">{t('providers.minSpeedInvalid')}</p>
      )}
    </div>
  );
}

interface CreateProviderDialogProps {
  open: boolean;
  onOpenChange: (open: boolean) => void;
  onSuccess: () => Promise<void>;
}

export function CreateProviderDialog({ open, onOpenChange, onSuccess }: CreateProviderDialogProps) {
  const { t } = useTranslation();

  const [name, setName] = useState('');
  const [displayName, setDisplayName] = useState('');
  const [preset, setPreset] = useState<ProviderPreset>(openAiPreset);
  const [chatgpt, setChatgpt] = useState(false);
  const [accountLoginId, setAccountLoginId] = useState<string | null>(null);
  const [protocol, setProtocol] = useState<ProviderProtocol>(openAiPreset.protocol);
  const [zaiAccount, setZaiAccount] = useState(false);
  const [zaiSite, setZaiSite] = useState<'zai' | 'bigmodel'>('zai');
  const [baseUrl, setBaseUrl] = useState('');
  const [headers, setHeaders] = useState<[string, string][]>(defaultHeadersForType('openai'));
  const [bedrockAuthMode, setBedrockAuthMode] = useState<BedrockAuthMode>('aksk');
  const [awsAccessKeyId, setAwsAccessKeyId] = useState('');
  const [awsSecretKey, setAwsSecretKey] = useState('');
  const [awsSessionToken, setAwsSessionToken] = useState('');
  const [optionsForm, setOptionsForm] = useState(() => optionsDraft());
  const [minSpeedRate, setMinSpeedRate] = useState('');
  const [minSpeedWindow, setMinSpeedWindow] = useState(String(DEFAULT_MIN_SPEED_WINDOW_SECS));
  const [formError, setFormError] = useState('');
  const [submitting, setSubmitting] = useState(false);
  const [testing, setTesting] = useState(false);
  const [testResult, setTestResult] = useState<TestResult | null>(null);

  const accountKind: AccountKind | null = chatgpt ? 'chatgpt' : zaiAccount ? zaiSite : null;
  const providerType = chatgpt ? 'chatgpt' : providerTypeFor(preset, protocol);
  const apiKeyHeader = 'keyHeader' in preset ? preset.keyHeader : apiKeyHeaderFor(providerType, bedrockAuthMode === 'apikey');
  const defaultAddress = 'defaultRegion' in preset ? preset.defaultRegion
    : 'sites' in preset ? preset.sites[zaiSite]
    : preset.baseUrl;
  const effectiveBaseUrl = baseUrl.trim() || defaultAddress;
  const effectiveName = name.trim() || (chatgpt ? 'chatgpt' : preset.name || nameFromAddress(effectiveBaseUrl));
  const presetLabel = (entry: ProviderPreset) => entry.id === 'custom' ? t('providers.customPreset') : entry.label;
  const protocolOptions = protocolsFor(preset);

  const changeProtocol = (next: ProviderProtocol) => {
    const nextType = providerTypeFor(preset, next);
    if (nextType !== providerType) setHeaders(defaultHeadersForType(nextType));
    setProtocol(next);
    setTestResult(null);
  };

  const changePreset = (next: ProviderPreset) => {
    setPreset(next);
    setChatgpt(false);
    setZaiAccount(false);
    setAccountLoginId(null);
    setProtocol(next.protocol);
    setZaiSite('zai');
    setBaseUrl('');
    setBedrockAuthMode('aksk');
    setHeaders(defaultHeadersForType(providerTypeFor(next, next.protocol)));
    setTestResult(null);
  };

  const awsKeys = providerType === 'bedrock' && bedrockAuthMode === 'aksk'
    ? {
      aws_access_key_id: awsAccessKeyId,
      aws_secret_access_key: awsSecretKey,
      ...(awsSessionToken.trim() ? { aws_session_token: awsSessionToken.trim() } : {}),
    }
    : undefined;
  const canForwardIdentity = !chatgpt && providerType !== 'bedrock';
  const canReadBalance = !accountKind && providerType !== 'bedrock';
  const options = providerOptions({
    ...optionsForm,
    forward_client_identity: canForwardIdentity && optionsForm.forward_client_identity,
  });
  const config: ProviderConnectionConfig = {
    ...awsKeys,
    ...(options && (options.proxy || options.max_concurrent || options.limits.length || options.forward_client_identity || Object.keys(options.extra_body).length || options.balance !== 'auto')
      ? { options }
      : {}),
    ...(preset.id !== 'openai' && preset.id !== 'bedrock' ? { preset: preset.id } : {}),
    ...(!chatgpt && protocol && (protocolOptions.length > 0 || preset.id === 'deepseek' || preset.id === 'zai')
      ? { upstream_protocol: protocol }
      : {}),
  };
  const connectionConfig = Object.keys(config).length > 0 ? config : undefined;
  // Until the chosen credential is filled in, a Bedrock test would be
  // signed with the instance role, and fail over something this form
  // never asked for.
  const keyRequired = !accountKind && apiKeyHeader !== null && preset.key === 'required';
  const keyValue = apiKeyHeader ? unwrapAuthValue(apiKeyHeader, headers.find(([k]) => k === apiKeyHeader)?.[1] ?? '') : '';
  const credentialMissing = (accountKind !== null && !accountLoginId) || (keyRequired && !keyValue.trim())
    || (providerType === 'bedrock' && bedrockAuthMode === 'aksk' && (!awsAccessKeyId || !awsSecretKey));


  const changeBedrockAuthMode = (mode: BedrockAuthMode) => {
    setBedrockAuthMode(mode);
    // A Bedrock provider that sends `Authorization` is not signed, so the
    // key has to go when API key mode does.
    if (mode !== 'apikey') setHeaders(headers.filter(([k]) => k !== 'Authorization'));
  };

  const resetForm = () => {
    setName('');
    setOptionsForm(optionsDraft());
    setDisplayName('');
    setPreset(openAiPreset);
    setChatgpt(false);
    setZaiAccount(false);
    setAccountLoginId(null);
    setProtocol(openAiPreset.protocol);
    setZaiSite('zai');
    setBaseUrl('');
    setHeaders(defaultHeadersForType('openai'));
    setBedrockAuthMode('aksk');
    setAwsAccessKeyId('');
    setAwsSecretKey('');
    setAwsSessionToken('');
    setMinSpeedRate('');
    setMinSpeedWindow(String(DEFAULT_MIN_SPEED_WINDOW_SECS));
    setFormError('');
    setTestResult(null);
  };

  const minSpeed = minSpeedFields(minSpeedRate, minSpeedWindow);

  const handleCreate = async (e: FormEvent) => {
    e.preventDefault();
    if (!minSpeed || !options || !effectiveName || (!chatgpt && !effectiveBaseUrl) || credentialMissing) return;
    setFormError('');
    setSubmitting(true);
    try {
      await apiPost('/api/admin/providers', {
        name: effectiveName,
        display_name: displayName,
        provider_type: providerType,
        base_url: chatgpt ? '' : effectiveBaseUrl,
        headers: (chatgpt ? [] : headers).filter(([k]) => k.trim() && (!zaiAccount || k !== apiKeyHeader)).map(([k, v]) => ({ key: k, value: v })),
        ...(connectionConfig ? { config: connectionConfig } : {}),
        ...(accountLoginId ? { account_login_id: accountLoginId } : {}),
        ...minSpeed,
      });
      onOpenChange(false);
      resetForm();
      toast.success(t('providers.providerCreated'));
      await onSuccess();
    } catch (err) {
      setFormError(err instanceof Error ? err.message : t('common.error'));
    } finally {
      setSubmitting(false);
    }
  };

  const handleOpenChange = (v: boolean) => {
    if (!v) resetForm();
    onOpenChange(v);
  };

  return (
    <Dialog open={open} onOpenChange={handleOpenChange}>
      <DialogContent className="sm:max-w-md max-h-[90vh] overflow-y-auto">
        <DialogHeader>
          <DialogTitle>{t('providers.addProvider')}</DialogTitle>
          <DialogDescription>{t('providers.dialogDescription')}</DialogDescription>
        </DialogHeader>
        <form onSubmit={handleCreate} className="space-y-4">
          <div className="space-y-2">
            <Label htmlFor="prov-name">{t('common.name')}</Label>
            <Input id="prov-name" value={name} onChange={(e) => setName(e.target.value)} placeholder={effectiveName || "my-provider"} />
          </div>
          <div className="space-y-2">
            <Label htmlFor="prov-display">{t('providers.displayName')}</Label>
            <Input id="prov-display" value={displayName} onChange={(e) => setDisplayName(e.target.value)} placeholder="OpenAI Production" />
          </div>
          <div className="space-y-2">
            <Label htmlFor="prov-type">{t('providers.providerType')}</Label>
            <ComboboxInput
              id="prov-type"
              value={presetLabel(preset)}
              options={PROVIDER_PRESETS.map(presetLabel)}
              groups={new Map(PROVIDER_PRESETS.map((entry) => [
                presetLabel(entry),
                entry.group === 'vendor' ? t('providers.presetGroups.vendor')
                  : entry.group === 'platform' ? t('providers.presetGroups.platform')
                    : t('providers.presetGroups.local'),
              ]))}
              searchTerms={new Map(PROVIDER_PRESETS.map((entry) => [presetLabel(entry), entry.keywords.join(' ')]))}
              selectOnly
              noResultsText={t('common.noResults')}
              onChange={(label) => {
                const next = PROVIDER_PRESETS.find((entry) => presetLabel(entry) === label);
                if (next) changePreset(next);
              }}
            />
          </div>
          {preset.id === 'openai' && (
            <div className="space-y-2">
              <Label htmlFor="prov-openai-auth">{t('providers.awsAuthMode')}</Label>
              <Select value={chatgpt ? 'chatgpt' : 'key'} onValueChange={(value) => {
                setChatgpt(value === 'chatgpt');
                setAccountLoginId(null);
                setTestResult(null);
              }}>
                <SelectTrigger id="prov-openai-auth"><SelectValue /></SelectTrigger>
                <SelectContent>
                  <SelectItem value="key">{t('providers.apiKey')}</SelectItem>
                  <SelectItem value="chatgpt">{t('providers.chatgptAccount')}</SelectItem>
                </SelectContent>
              </Select>
            </div>
          )}

          {!chatgpt && protocolOptions.length > 0 && (
            <div className="space-y-2">
              <Label htmlFor="prov-protocol">{t('providers.protocol')}</Label>
              <Select value={protocol || 'auto'} onValueChange={(value) => changeProtocol(value === 'auto' ? '' : value as ProviderProtocol)}>
                <SelectTrigger id="prov-protocol"><SelectValue /></SelectTrigger>
                <SelectContent>
                  {protocolOptions.map((option) => (
                    <SelectItem key={option || 'auto'} value={option || 'auto'}>
                      {option ? protocolLabels[option] : t('providers.protocolAuto')}
                    </SelectItem>
                  ))}
                </SelectContent>
              </Select>
            </div>
          )}
          {!chatgpt && (preset.id === 'zai' ? (
            <div className="space-y-2">
              <Label htmlFor="prov-zai-site">{t('providers.site')}</Label>
              <Select value={zaiSite} onValueChange={(value) => {
                setZaiSite(value === 'bigmodel' ? 'bigmodel' : 'zai');
                setAccountLoginId(null);
                setTestResult(null);
              }}>
                <SelectTrigger id="prov-zai-site"><SelectValue /></SelectTrigger>
                <SelectContent>
                  <SelectItem value="zai">Z.ai</SelectItem>
                  <SelectItem value="bigmodel">BigModel</SelectItem>
                </SelectContent>
              </Select>
            </div>
          ) : (
            <div className="space-y-2">
              <Label htmlFor="prov-url">{baseUrlLabel(t, providerType)}</Label>
              <Input id="prov-url" value={baseUrl} onChange={(e) => setBaseUrl(e.target.value)} placeholder={
                defaultAddress || ('urlPlaceholder' in preset ? preset.urlPlaceholder : 'https://api.example.com')
              } />
            </div>
          ))}
          {preset.id === 'zai' && (
            <div className="space-y-2">
              <Label htmlFor="prov-zai-auth">{t('providers.awsAuthMode')}</Label>
              <Select value={zaiAccount ? 'account' : 'key'} onValueChange={(value) => {
                setZaiAccount(value === 'account');
                setAccountLoginId(null);
                setTestResult(null);
              }}>
                <SelectTrigger id="prov-zai-auth"><SelectValue /></SelectTrigger>
                <SelectContent>
                  <SelectItem value="key">{t('providers.apiKey')}</SelectItem>
                  <SelectItem value="account">{t('providers.zaiAccount')}</SelectItem>
                </SelectContent>
              </Select>
            </div>
          )}
          {accountKind && open && (
            <ProviderAccountLogin key={accountKind} kind={accountKind} proxy={optionsForm.proxy} onAuthorized={setAccountLoginId} />
          )}
          {providerType === 'bedrock' && (
            <>
              <div className="space-y-2">
                <Label htmlFor="prov-aws-auth">{t('providers.awsAuthMode')}</Label>
                <Select value={bedrockAuthMode} onValueChange={(v) => changeBedrockAuthMode(v as BedrockAuthMode)}>
                  <SelectTrigger id="prov-aws-auth"><SelectValue /></SelectTrigger>
                  <SelectContent>
                    <SelectItem value="aksk">{t('providers.awsAuthAkSk')}</SelectItem>
                    <SelectItem value="apikey">{t('providers.awsAuthApiKey')}</SelectItem>
                    <SelectItem value="imdsv2">{t('providers.awsAuthImdsv2')}</SelectItem>
                  </SelectContent>
                </Select>
              </div>
              {bedrockAuthMode === 'aksk' && (
                <>
                  <div className="space-y-2">
                    <Label htmlFor="prov-ak">Access Key ID</Label>
                    <Input id="prov-ak" value={awsAccessKeyId} onChange={(e) => setAwsAccessKeyId(e.target.value)} placeholder="AKIA..." required />
                  </div>
                  <div className="space-y-2">
                    <Label htmlFor="prov-sk">Secret Access Key</Label>
                    <Input id="prov-sk" value={awsSecretKey} onChange={(e) => setAwsSecretKey(e.target.value)} placeholder="wJalr..." required />
                  </div>
                  <div className="space-y-2">
                    <Label htmlFor="prov-session-token">{t('providers.awsSessionToken')}</Label>
                    <Input id="prov-session-token" type="password" autoComplete="off" value={awsSessionToken} onChange={(e) => setAwsSessionToken(e.target.value)} />
                  </div>
                </>
              )}
              {bedrockAuthMode === 'imdsv2' && (
                <p className="text-xs text-muted-foreground">{t('providers.awsImdsv2Hint')}</p>
              )}
            </>
          )}
          {apiKeyHeader && !accountKind && (
            <div className="space-y-2">
              <Label htmlFor="prov-apikey">{t('providers.apiKey')}</Label>
              <Input
                id="prov-apikey"
                type="password"
                autoComplete="off"
                required={keyRequired}
                value={keyValue}
                onChange={(e) => {
                  const wrapped = wrapAuthValue(apiKeyHeader, e.target.value);
                  const exists = headers.some(([k]) => k === apiKeyHeader);
                  if (exists) {
                    setHeaders(headers.map(([k, v]) => k === apiKeyHeader ? [k, wrapped] : [k, v]));
                  } else {
                    setHeaders([[apiKeyHeader, wrapped], ...headers]);
                  }
                }}
                placeholder={
                  providerType === 'openai' ? 'sk-...' :
                  providerType === 'bedrock' ? 'ABSK...' :
                  t('providers.apiKey')
                }
              />
              {providerType === 'bedrock' && (
                <p className="text-xs text-muted-foreground">{t('providers.awsApiKeyHint')}</p>
              )}
            </div>
          )}
          {!chatgpt && (
          <div className="space-y-2">
            <Label>{t('providers.headers')}</Label>
            <p className="text-xs text-muted-foreground">{t('providers.headersDesc')}</p>
            <HeaderEditor
              headers={headers.filter(([key]) => key !== apiKeyHeader)}
              onChange={(extra) => setHeaders([...headers.filter(([key]) => key === apiKeyHeader), ...extra])}
              presets={headerPresets(t)}
            />
          </div>
          )}
          <ProviderOptionsFields id="prov" draft={optionsForm} onChange={setOptionsForm}
            forwardIdentity={canForwardIdentity} readBalance={canReadBalance} />
          <MinSpeedRow
            id="prov-min-speed"
            rate={minSpeedRate}
            window={minSpeedWindow}
            onRateChange={setMinSpeedRate}
            onWindowChange={setMinSpeedWindow}
          />
          <TestResultPanel testResult={testResult} />
          {formError && (
            <Alert variant="destructive">
              <AlertCircle className="h-4 w-4" />
              <AlertDescription>{formError}</AlertDescription>
            </Alert>
          )}
          <DialogFooter>
            {!accountKind && <TestConnectionButton
              testing={testing}
              disabled={testing || !effectiveBaseUrl || credentialMissing}
              onClick={() => handleTestConnection(
                { provider_type: providerType, base_url: effectiveBaseUrl, headers, config: connectionConfig, ...(optionsForm.proxy ? { proxy: optionsForm.proxy } : {}) },
                setTesting,
                setTestResult,
              )}
            />}
            <Button type="submit" disabled={submitting || !minSpeed || !options || !effectiveName || (!chatgpt && !effectiveBaseUrl) || credentialMissing}>
              {submitting ? (
                <><Loader2 className="mr-1 h-4 w-4 animate-spin" />{t('providers.creating')}</>
              ) : t('providers.createProvider')}
            </Button>
          </DialogFooter>
        </form>
      </DialogContent>
    </Dialog>
  );
}

// ---------------------------------------------------------------------------
// Edit Provider Dialog
// ---------------------------------------------------------------------------

interface EditProviderDialogProps {
  open: boolean;
  onOpenChange: (open: boolean) => void;
  provider: Provider | null;
  onSuccess: () => Promise<void>;
}

export function EditProviderDialog({ open, onOpenChange, provider, onSuccess }: EditProviderDialogProps) {
  const { t } = useTranslation();

  const [editDisplayName, setEditDisplayName] = useState('');
  const [editBaseUrl, setEditBaseUrl] = useState('');
  const [accountLoginId, setAccountLoginId] = useState<string | null>(null);
  const [editProtocol, setEditProtocol] = useState('');
  const [editHeaders, setEditHeaders] = useState<[string, string][]>([]);
  /**
   * Header keys the server holds a secret for. Their values come back
   * redacted, so an untouched row stays blank and the PATCH preserves
   * what's stored — this set only drives the "saved" placeholder. Keyed
   * by header name rather than row index so removing or reordering rows
   * can't shift the flags onto the wrong header.
   */
  const [editBedrockMode, setEditBedrockMode] = useState<BedrockAuthMode>('imdsv2');
  const [editAwsAccessKeyId, setEditAwsAccessKeyId] = useState('');
  const [editAwsSecret, setEditAwsSecret] = useState('');
  const [editAwsToken, setEditAwsToken] = useState('');
  const [removeAwsToken, setRemoveAwsToken] = useState(false);
  const [editStoredKeys, setEditStoredKeys] = useState<Set<string>>(new Set());
  const [editSaving, setEditSaving] = useState(false);
  const [editError, setEditError] = useState('');
  const [optionsForm, setOptionsForm] = useState(() => optionsDraft());
  const [minSpeedRate, setMinSpeedRate] = useState('');
  const [minSpeedWindow, setMinSpeedWindow] = useState(String(DEFAULT_MIN_SPEED_WINDOW_SECS));
  const [testing, setTesting] = useState(false);
  const [testResult, setTestResult] = useState<TestResult | null>(null);

  // Sync local state when provider changes (dialog opens with a new provider)
  const [prevProvider, setPrevProvider] = useState<Provider | null>(null);
  if (provider !== prevProvider) {
    setPrevProvider(provider);
    setAccountLoginId(null);
    if (provider) {
      setEditDisplayName(provider.display_name);
      setEditBaseUrl(provider.base_url);
      setOptionsForm(optionsDraft(provider.config_json?.options));
      setEditProtocol(provider.config_json?.upstream_protocol ?? '');
      setMinSpeedRate(provider.min_speed_tokens_per_sec?.toString() ?? '');
      setMinSpeedWindow(String(provider.min_speed_window_secs ?? DEFAULT_MIN_SPEED_WINDOW_SECS));
      setEditError('');
      setTestResult(null);
      const existing = provider.config_json?.headers ?? [];
      // `value` is redacted server-side; coerce defensively so a legacy
      // row that still carries the raw `{"$enc": …}` envelope renders as
      // an empty input instead of the string "[object Object]" — which
      // would then be saved back as the provider's new secret.
      setEditBedrockMode(existing.some((header) => header.key.toLowerCase() === 'authorization')
        ? 'apikey' : provider.config_json?.aws_access_key_id ? 'aksk' : 'imdsv2');
      setEditAwsAccessKeyId(provider.config_json?.aws_access_key_id ?? '');
      setEditAwsSecret('');
      setEditAwsToken('');
      setRemoveAwsToken(false);
      setEditHeaders(
        existing.map(h => [h.key, typeof h.value === 'string' ? h.value : ''] as [string, string]),
      );
      setEditStoredKeys(
        new Set(existing.filter(h => h.encrypted || typeof h.value !== 'string').map(h => h.key)),
      );
    }
  }

  const minSpeed = minSpeedFields(minSpeedRate, minSpeedWindow);

  const type = provider?.provider_type ?? '';
  const isChatgpt = type === 'chatgpt';
  const signedIn = provider?.config_json?.signed_in;
  const accountKind: AccountKind | null = isChatgpt ? 'chatgpt' : signedIn ?? null;
  const canForwardIdentity = !isChatgpt && type !== 'bedrock';
  const options = providerOptions({
    ...optionsForm,
    forward_client_identity: canForwardIdentity && optionsForm.forward_client_identity,
  });

  const savedAccessId = provider?.config_json?.aws_access_key_id ?? '';
  const savedBearerHeader = provider?.config_json?.headers
    ?.find(({ key }) => key.toLowerCase() === 'authorization')?.key;
  const bedrockBearerHeader = savedBearerHeader ?? 'Authorization';
  const savedBedrockMode: BedrockAuthMode = savedBearerHeader ? 'apikey' : savedAccessId ? 'aksk' : 'imdsv2';
  const bedrockAccessChanged = editAwsAccessKeyId.trim() !== savedAccessId || Boolean(editAwsSecret.trim());
  const editBedrockAuth = type === 'bedrock' && (editBedrockMode !== savedBedrockMode
    || (editBedrockMode === 'aksk' && (bedrockAccessChanged || editAwsToken.trim() || removeAwsToken)))
    ? editBedrockMode === 'aksk'
      ? {
        mode: 'access_keys',
        access_key_id: editAwsAccessKeyId,
        secret_access_key: editAwsSecret || undefined,
        session_token: removeAwsToken ? '' : editAwsToken || undefined,
      }
      : { mode: editBedrockMode === 'apikey' ? 'api_key' : 'instance_role' }
    : undefined;
  const bedrockMissing = type === 'bedrock' && (
    (editBedrockMode === 'aksk' && (!editAwsAccessKeyId.trim() || (bedrockAccessChanged && !editAwsSecret.trim())))
    || (editBedrockMode === 'apikey' && !editStoredKeys.has(bedrockBearerHeader)
      && !editHeaders.find(([key]) => key === bedrockBearerHeader)?.[1].trim())
  );
  const testAwsConfig: ProviderConnectionConfig | undefined =
    type === 'bedrock' && editBedrockMode === 'imdsv2' && savedBedrockMode !== 'imdsv2'
      ? { aws_instance_role: true }
      : type === 'bedrock' && editBedrockMode === 'aksk' && (bedrockAccessChanged || editAwsToken.trim() || removeAwsToken)
        ? {
          aws_access_key_id: editAwsAccessKeyId,
          aws_secret_access_key: editAwsSecret,
          aws_session_token: removeAwsToken ? '' : editAwsToken || undefined,
        }
        : undefined;

  const handleEdit = async () => {
    if (!provider || !minSpeed || !options || bedrockMissing) return;
    setEditError('');
    setEditSaving(true);
    try {
      await apiPatch(`/api/admin/providers/${provider.id}`, {
        display_name: editDisplayName,
        base_url: editBaseUrl,
        ...(editBedrockAuth ? { bedrock_auth: editBedrockAuth } : {}),
        ...(JSON.stringify(options) !== JSON.stringify(providerOptions(optionsDraft(provider.config_json?.options))) ? { options } : {}),
        ...(editProtocol !== (provider.config_json?.upstream_protocol ?? '')
          ? { upstream_protocol: editProtocol || null }
          : {}),
        headers: editHeaders.filter(([k]) => k.trim()).map(([k, v]) => ({ key: k, value: v })),
        ...(accountLoginId ? { account_login_id: accountLoginId } : {}),
        ...minSpeed,
      });
      setAccountLoginId(null);
      onOpenChange(false);
      await onSuccess();
    } catch (err) {
      setEditError(err instanceof Error ? err.message : t('common.error'));
    } finally {
      setEditSaving(false);
    }
  };

  const handleOpenChange = (value: boolean) => {
    if (!value) setAccountLoginId(null);
    onOpenChange(value);
  };
  // A Bedrock provider has an API key when it sends `Authorization`.
  const savedPreset = PROVIDER_PRESETS.find((preset) => preset.id === provider?.config_json?.preset);
  const apiKeyHeader = savedPreset && 'keyHeader' in savedPreset ? savedPreset.keyHeader
    : type === 'bedrock' && editBedrockMode === 'apikey'
      ? bedrockBearerHeader
      : apiKeyHeaderFor(type, false);
  const customHeaders = editHeaders.filter(([key]) => key !== apiKeyHeader);

  return (
    <Dialog open={open} onOpenChange={handleOpenChange}>
      <DialogContent className="sm:max-w-2xl max-h-[90vh] overflow-y-auto">
        <DialogHeader>
          <DialogTitle>{t('providers.editProvider')}</DialogTitle>
          <DialogDescription>{t('providers.editDescription')}</DialogDescription>
        </DialogHeader>
        <div className="space-y-4">
          <div className="space-y-2">
            <Label>{t('providers.displayName')}</Label>
            <Input value={editDisplayName} onChange={(e) => setEditDisplayName(e.target.value)} />
          </div>
          {accountKind && open && provider ? (
            <div className="space-y-2">
              <Label>{t(isChatgpt ? 'providers.chatgptAccount' : 'providers.zaiAccount')}</Label>
              <ProviderAccountLogin key={provider.id} kind={accountKind} providerId={provider.id} proxy={optionsForm.proxy} onAuthorized={setAccountLoginId} />
              <SubscriptionQuotaPreview key={provider.id + "-quota"} providerId={provider.id} />
            </div>
          ) : (
          <div className="space-y-2">
            <Label htmlFor="edit-prov-url">{baseUrlLabel(t, type)}</Label>
            <Input id="edit-prov-url" value={editBaseUrl} onChange={(e) => setEditBaseUrl(e.target.value)} />
          </div>
          )}
          {type === 'bedrock' && (
            <div className="space-y-2">
              <Label htmlFor="edit-prov-bedrock-auth">{t('providers.awsAuthMode')}</Label>
              <Select value={editBedrockMode} onValueChange={(value) => {
                const mode = value as BedrockAuthMode;
                setEditBedrockMode(mode);
                if (mode !== 'apikey') setEditHeaders(editHeaders.filter(([key]) => key.toLowerCase() !== 'authorization'));
                else if (editStoredKeys.has(bedrockBearerHeader)) setEditHeaders([[bedrockBearerHeader, ''], ...editHeaders]);
              }}>
                <SelectTrigger id="edit-prov-bedrock-auth"><SelectValue /></SelectTrigger>
                <SelectContent>
                  <SelectItem value="aksk">{t('providers.awsAuthAkSk')}</SelectItem>
                  <SelectItem value="apikey">{t('providers.awsAuthApiKey')}</SelectItem>
                  <SelectItem value="imdsv2">{t('providers.awsAuthImdsv2')}</SelectItem>
                </SelectContent>
              </Select>
              {editBedrockMode === 'aksk' && (
                <>
                  <Label htmlFor="edit-prov-ak">Access Key ID</Label>
                  <Input id="edit-prov-ak" value={editAwsAccessKeyId} onChange={(event) => setEditAwsAccessKeyId(event.target.value)} />
                  <Label htmlFor="edit-prov-sk">Secret Access Key</Label>
                  <Input id="edit-prov-sk" type="password" autoComplete="off" value={editAwsSecret}
                    placeholder={savedAccessId ? t('providers.headerValueStored') : undefined}
                    onChange={(event) => setEditAwsSecret(event.target.value)} />
                  <Label htmlFor="edit-prov-token">{t('providers.awsSessionToken')}</Label>
                  <Input id="edit-prov-token" type="password" autoComplete="off" value={editAwsToken}
                    disabled={removeAwsToken} onChange={(event) => setEditAwsToken(event.target.value)} />
                  {savedAccessId && (
                    <label className="flex items-center gap-2 text-sm">
                      <input type="checkbox" checked={removeAwsToken} onChange={(event) => setRemoveAwsToken(event.target.checked)} />
                      {t('providers.removeAwsSessionToken')}
                    </label>
                  )}
                </>
              )}
            </div>
          )}
          {(type === 'azure_v1' || type === 'openai' || type === 'custom') && (
            <div className="space-y-2">
              <Label htmlFor="edit-prov-protocol">{t('providers.protocol')}</Label>
              <Select value={editProtocol || 'auto'} onValueChange={(value) => setEditProtocol(value === 'auto' ? '' : value)}>
                <SelectTrigger id="edit-prov-protocol"><SelectValue /></SelectTrigger>
                <SelectContent>
                  <SelectItem value="auto">{t('providers.protocolAuto')}</SelectItem>
                  <SelectItem value="openai-chat">{protocolLabels['openai-chat']}</SelectItem>
                  <SelectItem value="openai-responses">{protocolLabels['openai-responses']}</SelectItem>
                </SelectContent>
              </Select>
            </div>
          )}
          {apiKeyHeader && !accountKind && (
            <div className="space-y-2">
              <Label htmlFor="edit-prov-apikey">{t('providers.apiKey')}</Label>
              <Input
                id="edit-prov-apikey"
                type="password"
                autoComplete="off"
                value={unwrapAuthValue(apiKeyHeader, editHeaders.find(([k]) => k === apiKeyHeader)?.[1] ?? '')}
                onChange={(e) => {
                  const wrapped = wrapAuthValue(apiKeyHeader, e.target.value);
                  const exists = editHeaders.some(([k]) => k === apiKeyHeader);
                  if (exists) {
                    setEditHeaders(editHeaders.map(([k, v]) => k === apiKeyHeader ? [k, wrapped] : [k, v]));
                  } else {
                    setEditHeaders([[apiKeyHeader, wrapped], ...editHeaders]);
                  }
                }}
                placeholder={
                  editStoredKeys.has(apiKeyHeader)
                    ? t('providers.headerValueStored')
                    : t('providers.apiKey')
                }
              />
            </div>
          )}
          {!isChatgpt && (
          <div className="space-y-2">
            <Label>{t('providers.headers')}</Label>
            <p className="text-xs text-muted-foreground">{t('providers.headersDesc')}</p>
            <HeaderEditor
              headers={customHeaders}
              onChange={(extra) => setEditHeaders([...editHeaders.filter(([key]) => key === apiKeyHeader), ...extra])}
              valuePlaceholder={(i) => {
                const [key, value] = customHeaders[i];
                return value === '' && editStoredKeys.has(key) ? t('providers.headerValueStored') : undefined;
              }}
              presets={headerPresets(t)}
            />
          </div>
          )}
          {!accountKind && provider?.config_json?.preset === 'zai' && (
            <SubscriptionQuotaPreview key={provider.id + "-quota"} providerId={provider.id} />
          )}
          <ProviderOptionsFields id="edit-prov" draft={optionsForm} onChange={setOptionsForm}
            forwardIdentity={canForwardIdentity} readBalance={!accountKind && type !== 'bedrock'}
            providerId={provider?.id} />
          <MinSpeedRow
            id="edit-prov-min-speed"
            rate={minSpeedRate}
            window={minSpeedWindow}
            onRateChange={setMinSpeedRate}
            onWindowChange={setMinSpeedWindow}
          />
        </div>
        <TestResultPanel testResult={testResult} />
        {editError && (
          <Alert variant="destructive">
            <AlertCircle className="h-4 w-4" />
            <AlertDescription>{editError}</AlertDescription>
          </Alert>
        )}
        <DialogFooter>
          <Button variant="outline" onClick={() => handleOpenChange(false)}>{t('common.cancel')}</Button>
          {/* A saved Bedrock provider's access keys never reach this
              dialog: the server signs the test with the stored ones. */}
          <TestConnectionButton
            testing={testing}
            disabled={testing || !editBaseUrl || bedrockMissing}
            onClick={() => handleTestConnection(
              {
                provider_type: provider!.provider_type,
                base_url: editBaseUrl,
                headers: editHeaders,
                provider_id: provider!.id,
                ...(testAwsConfig ? { config: testAwsConfig } : {}),
                ...(optionsForm.proxy !== (provider?.config_json?.options?.proxy ?? null) ? { proxy: optionsForm.proxy } : {}),
              },
              setTesting,
              setTestResult,
            )}
          />
          <Button onClick={handleEdit} disabled={editSaving || !minSpeed || !options || bedrockMissing}>
            {editSaving ? t('common.loading') : t('common.save')}
          </Button>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  );
}
