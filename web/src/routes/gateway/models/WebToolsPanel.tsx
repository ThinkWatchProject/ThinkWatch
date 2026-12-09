import { useId, useMemo, useState, type FormEvent } from 'react';
import { useQuery, useQueryClient } from '@tanstack/react-query';
import { useTranslation } from 'react-i18next';
import {
  AlertCircle,
  ArrowDown,
  ArrowUp,
  ChevronRight,
  FlaskConical,
  Globe,
  Settings2,
  X,
} from 'lucide-react';
import { toast } from 'sonner';
import { useResetOnChange } from '@/hooks/use-reset-on-change';
import { Alert, AlertDescription } from '@/components/ui/alert';
import { Badge } from '@/components/ui/badge';
import { Button } from '@/components/ui/button';
import { Card, CardContent } from '@/components/ui/card';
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
import {
  Select,
  SelectContent,
  SelectItem,
  SelectTrigger,
  SelectValue,
} from '@/components/ui/select';
import { Skeleton } from '@/components/ui/skeleton';
import { Switch } from '@/components/ui/switch';
import { Textarea } from '@/components/ui/textarea';
import { api, ApiError, apiPost, apiPut, hasPermission } from '@/lib/api';
import { fetchAllPaginated } from '@/lib/paginated-fetch';
import { cn } from '@/lib/utils';

const ENGINES = ['google_docs', 'duckduckgo', 'bing'] as const;
type Engine = (typeof ENGINES)[number];
const ENGINE_NAMES: Record<Engine, string> = {
  google_docs: 'Google Docs',
  duckduckgo: 'DuckDuckGo',
  bing: 'Bing',
};

const LIMITS = [
  { key: 'max_results', label: 'maxResults', min: 1, max: 20, default: 8 },
  { key: 'read_pages', label: 'readPages', min: 0, max: 5, default: 2 },
  { key: 'max_page_chars', label: 'pageChars', min: 1000, max: 50000, default: 12000 },
  { key: 'timeout_secs', label: 'timeout', min: 1, max: 120, default: 30 },
  { key: 'max_concurrent', label: 'concurrency', min: 1, max: 16, default: 4 },
  { key: 'interval_ms', label: 'interval', min: 250, max: 60000, default: 1000 },
  { key: 'cache_secs', label: 'cache', min: 0, max: 86400, default: 600 },
  { key: 'max_tool_calls', label: 'maxCalls', min: 1, max: 32, default: 8 },
] as const;

export interface HostedWebConfig {
  enabled_lineages?: string[];
  execution?: {
    mode?: 'upstream' | 'core';
    engines?: Engine[];
    proxy?: string;
    language?: string;
    region?: string;
    allowed_domains?: string[];
    blocked_domains?: string[];
    fallback_to_upstream?: boolean;
  } & Partial<Record<(typeof LIMITS)[number]['key'], number>>;
}

interface GatewayKey {
  lineage_id: string;
  key_prefix: string;
  name: string;
  surfaces: string[];
  is_active: boolean;
  expires_at?: string | null;
  grace_period_ends_at?: string | null;
}

type DiagnosticAction = 'search' | 'open_page' | 'find_in_page';

interface DiagnosticResult {
  sources: { url: string; title: string; text: string; engine: string | null }[];
  elapsed_ms: number;
  cached: boolean;
  truncated: boolean;
  warnings: { text: string }[];
}

const WEB_TOOLS_QUERY_KEY = ['admin', 'models', 'web-tools'] as const;

function normalizeWebToolsConfig(raw: unknown): HostedWebConfig {
  if (!raw || typeof raw !== 'object' || Array.isArray(raw)) return {};
  return raw as HostedWebConfig;
}

function parseDomainList(text: string): string[] {
  return [...new Set(text.split(/[,\s]+/).filter(Boolean))];
}

function keyLabel(key: GatewayKey) {
  return `${key.name} (${key.key_prefix})`;
}

function publicLink(value: string): string | undefined {
  try {
    const url = new URL(value);
    return url.protocol === 'https:' || url.protocol === 'http:' ? url.href : undefined;
  } catch {
    return undefined;
  }
}

function useEligibleGatewayKeys(enabled: boolean) {
  return useQuery({
    queryKey: ['admin', 'models', 'web-tool-keys'],
    enabled,
    queryFn: async () => {
      const rows = await fetchAllPaginated<GatewayKey>('/api/keys', 100, 'data');
      const now = Date.now();
      const eligible = new Map<string, GatewayKey>();
      for (const key of rows) {
        if (
          key.lineage_id &&
          key.is_active &&
          key.surfaces.includes('ai_gateway') &&
          (!key.expires_at || Date.parse(key.expires_at) > now) &&
          (!key.grace_period_ends_at || Date.parse(key.grace_period_ends_at) > now) &&
          !eligible.has(key.lineage_id)
        ) {
          eligible.set(key.lineage_id, key);
        }
      }
      return eligible;
    },
  });
}

function KeyPicker({
  selected,
  keysMap,
  loading,
  isError,
  onRetry,
  onChange,
}: {
  selected: string[];
  keysMap: Map<string, GatewayKey> | undefined;
  loading: boolean;
  isError: boolean;
  onRetry: () => void;
  onChange: (keys: string[]) => void;
}) {
  const { t } = useTranslation();
  const id = useId();
  const [search, setSearch] = useState('');

  const matching = [...(keysMap?.values() ?? [])]
    .filter((key) => !selected.includes(key.lineage_id))
    .filter((key) => keyLabel(key).toLowerCase().includes(search.trim().toLowerCase()));

  return (
    <div className="space-y-2">
      <div className="space-y-1.5">
        <Label htmlFor={id}>{t('models.webTools.keys')}</Label>
        <Input
          id={id}
          placeholder={t('models.webTools.searchKeys')}
          value={search}
          onChange={(e) => setSearch(e.target.value)}
        />
      </div>
      {selected.length > 0 && (
        <ul className="flex flex-wrap gap-1.5">
          {selected.map((lineageId) => {
            const key = keysMap?.get(lineageId);
            return (
              <li
                key={lineageId}
                className="flex items-center gap-1 rounded-md border bg-muted/30 px-2 py-0.5 text-xs"
              >
                <span>
                  {key
                    ? keyLabel(key)
                    : t('models.webTools.unavailableKey', { id: lineageId.slice(0, 8) })}
                </span>
                <Button
                  type="button"
                  variant="ghost"
                  size="icon"
                  className="h-4 w-4"
                  aria-label={t('models.webTools.removeKey', {
                    name: key?.name ?? lineageId.slice(0, 8),
                  })}
                  onClick={() => onChange(selected.filter((item) => item !== lineageId))}
                >
                  <X className="h-3 w-3" />
                </Button>
              </li>
            );
          })}
        </ul>
      )}
      {loading && (
        <p role="status" className="text-xs text-muted-foreground">
          {t('common.loading')}
        </p>
      )}
      {isError && (
        <div className="flex items-center gap-2 text-xs">
          <p role="alert" className="text-destructive">
            {t('models.webTools.keysFailed')}
          </p>
          <Button type="button" variant="outline" size="sm" className="h-6 text-xs" onClick={onRetry}>
            {t('common.retry')}
          </Button>
        </div>
      )}
      {!loading && !isError && matching.length === 0 && (
        <p className="text-xs text-muted-foreground">{t('models.webTools.noKeys')}</p>
      )}
      {matching.length > 0 && (
        <ul className="max-h-40 divide-y overflow-y-auto rounded-md border">
          {matching.map((key) => (
            <li
              key={key.lineage_id}
              className="flex items-center justify-between gap-2 px-3 py-1.5"
            >
              <span className="break-all text-xs">{keyLabel(key)}</span>
              <Button
                type="button"
                variant="outline"
                size="sm"
                className="h-6 text-xs"
                disabled={selected.length >= 256}
                aria-label={t('models.webTools.addKey', { name: keyLabel(key) })}
                onClick={() => onChange([...selected, key.lineage_id])}
              >
                {t('common.add')}
              </Button>
            </li>
          ))}
        </ul>
      )}
      {selected.length === 0 && (
        <p className="text-xs text-muted-foreground">{t('models.webTools.requireKey')}</p>
      )}
    </div>
  );
}

/**
 * 托管网络工具面板（挂在「模型与路由」第 3 Tab，交互对齐 ThinkWatch Lite）：
 * - 顶行直观分段切换「托管执行 / 转发上游」；
 * - 下方仅呈现简洁的当前生效配置摘要；
 * - 详细参数配置与诊断测试拆进两个聚焦弹窗，告别整页平铺长表单。
 */
export function WebToolsPanel({
  configOpen,
  onConfigOpenChange,
  testOpen,
  onTestOpenChange,
}: {
  configOpen: boolean;
  onConfigOpenChange: (open: boolean) => void;
  testOpen: boolean;
  onTestOpenChange: (open: boolean) => void;
}) {
  const { t } = useTranslation();
  const queryClient = useQueryClient();
  const canWrite = hasPermission('models:write');
  const canReadKeys = hasPermission('api_keys:read');
  const canReadProviders = hasPermission('providers:read');

  const [toggling, setToggling] = useState(false);
  const [toggleError, setToggleError] = useState('');
  const [pendingEnableCore, setPendingEnableCore] = useState(false);

  const webQuery = useQuery({
    queryKey: WEB_TOOLS_QUERY_KEY,
    queryFn: async ({ signal }) =>
      normalizeWebToolsConfig(await api<unknown>('/api/admin/models/web-tools', { signal })),
  });
  const config = webQuery.data ?? {};
  const mode: 'core' | 'upstream' = config.execution?.mode === 'core' ? 'core' : 'upstream';
  const enabledLineages = config.enabled_lineages ?? [];

  const keysQuery = useEligibleGatewayKeys(
    canReadKeys && (configOpen || (mode === 'core' && enabledLineages.length > 0)),
  );
  const proxiesQuery = useQuery({
    queryKey: ['admin', 'providers', 'proxy-names'],
    enabled: configOpen && canReadProviders,
    queryFn: ({ signal }) => api<string[]>('/api/admin/providers/proxies', { signal }),
  });

  const persistConfig = async (next: HostedWebConfig, expected: HostedWebConfig) => {
    const saved = normalizeWebToolsConfig(
      await apiPut<unknown>('/api/admin/models/web-tools', { value: next, expected }),
    );
    queryClient.setQueryData(WEB_TOOLS_QUERY_KEY, saved);
    return saved;
  };

  const handleModeSwitch = async (nextMode: 'core' | 'upstream') => {
    if (!canWrite || toggling || nextMode === mode) return;
    setToggleError('');

    // 首次启用托管执行时若尚未授权任何密钥，自动打开配置弹窗并预置为托管模式。
    if (nextMode === 'core' && enabledLineages.length === 0) {
      setPendingEnableCore(true);
      onConfigOpenChange(true);
      return;
    }

    const nextConfig: HostedWebConfig = {
      ...config,
      execution: { ...(config.execution ?? {}), mode: nextMode },
    };
    setToggling(true);
    try {
      await persistConfig(nextConfig, config);
      toast.success(
        nextMode === 'core'
          ? t('models.webTools.switchedCoreToast')
          : t('models.webTools.switchedUpstreamToast'),
      );
    } catch (err) {
      if (err instanceof ApiError && err.status === 409) {
        await queryClient.invalidateQueries({ queryKey: WEB_TOOLS_QUERY_KEY });
        setToggleError(t('models.webTools.conflict'));
      } else {
        setToggleError(err instanceof Error ? err.message : t('common.error'));
      }
    } finally {
      setToggling(false);
    }
  };

  const engineSummary = useMemo(() => {
    const order = config.execution?.engines ?? [];
    if (order.length === 0) return t('models.webTools.autoEnginesLabel');
    return order.map((item) => ENGINE_NAMES[item] ?? item).join(' → ');
  }, [config.execution?.engines, t]);

  const proxySummary = useMemo(() => {
    const p = config.execution?.proxy ?? 'system';
    if (p === 'system') return t('models.webTools.systemProxy');
    if (p === 'direct') return t('models.webTools.direct');
    return p;
  }, [config.execution?.proxy, t]);

  const localeSummary = useMemo(() => {
    const lang = config.execution?.language?.trim();
    const region = config.execution?.region?.trim();
    if (!lang && !region) return t('models.capability.auto');
    return [lang, region].filter(Boolean).join(' / ');
  }, [config.execution?.language, config.execution?.region, t]);

  const allowedCount = config.execution?.allowed_domains?.length ?? 0;
  const blockedCount = config.execution?.blocked_domains?.length ?? 0;

  if (webQuery.isPending) {
    return (
      <div className="space-y-3">
        <Skeleton className="h-24 w-full" />
        <Skeleton className="h-32 w-full" />
      </div>
    );
  }

  if (webQuery.isError) {
    return (
      <Alert variant="destructive">
        <AlertCircle className="h-4 w-4" />
        <AlertDescription className="flex items-center justify-between gap-2">
          <span>{webQuery.error instanceof Error ? webQuery.error.message : t('common.error')}</span>
          <Button variant="outline" size="sm" onClick={() => void webQuery.refetch()}>
            {t('common.retry')}
          </Button>
        </AlertDescription>
      </Alert>
    );
  }

  return (
    <div className="space-y-4">
      {toggleError && (
        <Alert variant="destructive">
          <AlertCircle className="h-4 w-4" />
          <AlertDescription>{toggleError}</AlertDescription>
        </Alert>
      )}

      <Card className="py-0">
        <CardContent className="p-5 space-y-5">
          {/* 顶行：Lite 风格状态说明 + 右侧两档分段开关 */}
          <div className="flex flex-col gap-4 sm:flex-row sm:items-start sm:justify-between">
            <div className="space-y-1.5">
              <div className="flex flex-wrap items-center gap-2">
                <Globe className="h-4 w-4 text-muted-foreground" />
                <h2 className="text-sm font-semibold">{t('models.webTools.title')}</h2>
                <Badge variant={mode === 'core' ? 'default' : 'outline'} className="text-[11px]">
                  {mode === 'core'
                    ? t('models.webTools.modeCore')
                    : t('models.webTools.modeUpstream')}
                </Badge>
              </div>
              <p className="text-xs text-muted-foreground max-w-2xl">
                {mode === 'core'
                  ? t('models.webTools.coreHelp')
                  : t('models.webTools.upstreamHelp')}
              </p>
            </div>

            <div className="flex shrink-0 items-center gap-2">
              <div
                role="radiogroup"
                aria-label={t('models.webTools.title')}
                className="inline-flex h-8 items-center rounded-md border bg-muted/40 p-0.5"
              >
                {(['core', 'upstream'] as const).map((option) => {
                  const active = mode === option;
                  return (
                    <button
                      key={option}
                      type="button"
                      role="radio"
                      aria-checked={active}
                      disabled={!canWrite || toggling}
                      onClick={() => void handleModeSwitch(option)}
                      className={cn(
                        'inline-flex h-7 items-center rounded-sm px-2.5 text-xs font-medium transition-colors',
                        active
                          ? 'bg-background text-foreground shadow-xs'
                          : 'text-muted-foreground hover:text-foreground',
                        (!canWrite || toggling) && 'cursor-not-allowed opacity-60',
                      )}
                    >
                      {option === 'core'
                        ? t('models.webTools.modeCore')
                        : t('models.webTools.modeUpstream')}
                    </button>
                  );
                })}
              </div>
            </div>
          </div>

          {/* 开启托管模式时呈现紧凑的配置摘要网格 */}
          {mode === 'core' && (
            <div className="grid gap-3 border-t pt-4 sm:grid-cols-2 lg:grid-cols-3 text-xs">
              <div className="space-y-1 rounded-md border bg-muted/20 p-3">
                <div className="text-muted-foreground">{t('models.webTools.sources')}</div>
                <div className="font-medium">{engineSummary}</div>
              </div>
              <div className="space-y-1 rounded-md border bg-muted/20 p-3">
                <div className="text-muted-foreground">{t('models.webTools.keys')}</div>
                <div className="flex flex-wrap items-center gap-1">
                  <span className="font-medium">
                    {t('models.webTools.keyCount', { count: enabledLineages.length })}
                  </span>
                  {enabledLineages.slice(0, 2).map((id) => {
                    const key = keysQuery.data?.get(id);
                    return (
                      <Badge key={id} variant="secondary" className="text-[10px] font-normal">
                        {key ? key.name : id.slice(0, 8)}
                      </Badge>
                    );
                  })}
                  {enabledLineages.length > 2 && (
                    <span className="text-[10px] text-muted-foreground">
                      +{enabledLineages.length - 2}
                    </span>
                  )}
                </div>
              </div>
              <div className="space-y-1 rounded-md border bg-muted/20 p-3">
                <div className="text-muted-foreground">{t('models.webTools.proxy')}</div>
                <div className="font-medium font-mono">{proxySummary}</div>
              </div>
              <div className="space-y-1 rounded-md border bg-muted/20 p-3">
                <div className="text-muted-foreground">{t('models.webTools.localeSummary')}</div>
                <div className="font-medium font-mono">{localeSummary}</div>
              </div>
              <div className="space-y-1 rounded-md border bg-muted/20 p-3">
                <div className="text-muted-foreground">{t('models.webTools.domainsSummary')}</div>
                <div className="font-medium">
                  {allowedCount === 0 && blockedCount === 0
                    ? t('models.webTools.domainsUnrestricted')
                    : t('models.webTools.domainsCount', {
                        allow: allowedCount,
                        block: blockedCount,
                      })}
                </div>
              </div>
              <div className="space-y-1 rounded-md border bg-muted/20 p-3">
                <div className="text-muted-foreground">{t('models.webTools.fallbackLabel')}</div>
                <div className="font-medium">
                  {config.execution?.fallback_to_upstream ? t('common.yes') : t('common.no')}
                </div>
              </div>
            </div>
          )}

          {/* 便捷行动提示 */}
          <div className="flex flex-wrap items-center justify-between gap-2 border-t pt-3 text-xs text-muted-foreground">
            <span>{t('models.webTools.footerHint')}</span>
            <div className="flex items-center gap-2">
              <Button
                type="button"
                variant="outline"
                size="sm"
                className="h-7 text-xs"
                disabled={!canWrite || mode !== 'core'}
                onClick={() => onTestOpenChange(true)}
              >
                <FlaskConical className="h-3.5 w-3.5" />
                {t('models.webTools.testButton')}
              </Button>
              <Button
                type="button"
                variant="outline"
                size="sm"
                className="h-7 text-xs"
                disabled={!canWrite}
                onClick={() => {
                  setPendingEnableCore(false);
                  onConfigOpenChange(true);
                }}
              >
                <Settings2 className="h-3.5 w-3.5" />
                {t('models.webTools.configureButton')}
              </Button>
            </div>
          </div>
        </CardContent>
      </Card>

      <WebToolsConfigDialog
        open={configOpen}
        config={config}
        forceCoreMode={pendingEnableCore}
        namedProxies={Array.isArray(proxiesQuery.data) ? proxiesQuery.data : []}
        keysMap={keysQuery.data}
        keysLoading={keysQuery.isPending}
        keysError={keysQuery.isError}
        onRetryKeys={() => void keysQuery.refetch()}
        onClose={() => {
          setPendingEnableCore(false);
          onConfigOpenChange(false);
        }}
        onSave={persistConfig}
        onReload={async () => {
          await queryClient.invalidateQueries({ queryKey: WEB_TOOLS_QUERY_KEY });
        }}
      />

      <WebToolsTestDialog
        open={testOpen}
        disabled={mode !== 'core' || !canWrite}
        onClose={() => onTestOpenChange(false)}
      />
    </div>
  );
}

function WebToolsConfigDialog({
  open,
  config,
  forceCoreMode,
  namedProxies,
  keysMap,
  keysLoading,
  keysError,
  onRetryKeys,
  onClose,
  onSave,
  onReload,
}: {
  open: boolean;
  config: HostedWebConfig;
  forceCoreMode: boolean;
  namedProxies: string[];
  keysMap: Map<string, GatewayKey> | undefined;
  keysLoading: boolean;
  keysError: boolean;
  onRetryKeys: () => void;
  onClose: () => void;
  onSave: (next: HostedWebConfig, expected: HostedWebConfig) => Promise<HostedWebConfig>;
  onReload: () => Promise<void>;
}) {
  const { t } = useTranslation();
  const baseId = useId();
  const [execution, setExecution] = useState<NonNullable<HostedWebConfig['execution']>>({});
  const [enabledLineages, setEnabledLineages] = useState<string[]>([]);
  const [allowText, setAllowText] = useState('');
  const [blockText, setBlockText] = useState('');
  const [advancedOpen, setAdvancedOpen] = useState(false);
  const [saving, setSaving] = useState(false);
  const [error, setError] = useState('');
  const [conflict, setConflict] = useState(false);

  useResetOnChange(`${open}\u0000${forceCoreMode}\u0000${JSON.stringify(config)}`, () => {
    if (!open) return;
    setExecution({
      ...(config.execution ?? {}),
      ...(forceCoreMode ? { mode: 'core' } : {}),
    });
    setEnabledLineages(config.enabled_lineages ?? []);
    setAllowText((config.execution?.allowed_domains ?? []).join('\n'));
    setBlockText((config.execution?.blocked_domains ?? []).join('\n'));
    setAdvancedOpen(false);
    setError('');
    setConflict(false);
  });

  const enabled = execution.mode === 'core';
  const order = execution.engines ?? [];
  const automatic = order.length === 0;
  const displayed = automatic
    ? ENGINES
    : [...order, ...ENGINES.filter((engine) => !order.includes(engine))];

  const currentProxy = execution.proxy ?? 'system';
  const extraProxies = [
    ...namedProxies,
    ...(!['system', 'direct'].includes(currentProxy) && !namedProxies.includes(currentProxy)
      ? [currentProxy]
      : []),
  ];

  const invalidLimits = LIMITS.some(({ key, min, max, default: fallback }) => {
    const value = execution[key] ?? fallback;
    return !Number.isInteger(value) || value < min || value > max;
  });

  const updateExec = (patch: Partial<NonNullable<HostedWebConfig['execution']>>) => {
    setExecution((prev) => ({ ...prev, ...patch }));
  };

  const moveEngine = (engine: Engine, delta: number) => {
    const next = [...order];
    const from = next.indexOf(engine);
    if (from === -1) return;
    next.splice(from, 1);
    next.splice(from + delta, 0, engine);
    updateExec({ engines: next });
  };

  const handleSubmit = async (e: FormEvent) => {
    e.preventDefault();
    if (invalidLimits) {
      setError(t('models.webTools.invalidLimits'));
      return;
    }
    if (enabled && enabledLineages.length === 0) {
      setError(t('models.webTools.requireKey'));
      return;
    }
    setError('');
    setConflict(false);
    setSaving(true);
    try {
      const next: HostedWebConfig = {
        enabled_lineages: enabledLineages,
        execution: {
          ...execution,
          allowed_domains: parseDomainList(allowText),
          blocked_domains: parseDomainList(blockText),
        },
      };
      await onSave(next, config);
      toast.success(t('models.webTools.savedToast'));
      onClose();
    } catch (err) {
      if (err instanceof ApiError && err.status === 409) {
        setConflict(true);
        setError(t('models.webTools.conflict'));
      } else {
        setError(err instanceof Error ? err.message : t('common.error'));
      }
    } finally {
      setSaving(false);
    }
  };

  return (
    <Dialog open={open} onOpenChange={(o) => !o && !saving && onClose()}>
      <DialogContent className="flex max-h-[90dvh] flex-col sm:max-w-2xl">
        <form className="flex min-h-0 flex-col" onSubmit={(e) => void handleSubmit(e)}>
          <DialogHeader>
            <DialogTitle>{t('models.webTools.configDialogTitle')}</DialogTitle>
            <DialogDescription>{t('models.webTools.configDialogHint')}</DialogDescription>
          </DialogHeader>

          <div className="min-h-0 flex-1 overflow-y-auto py-4 pr-1 space-y-5">
            <div className="flex items-center gap-2">
              <Switch
                id={`${baseId}-enable`}
                checked={enabled}
                disabled={saving}
                onCheckedChange={(checked) => updateExec({ mode: checked ? 'core' : 'upstream' })}
              />
              <Label htmlFor={`${baseId}-enable`}>{t('models.webTools.enable')}</Label>
            </div>

            {enabled && (
              <>
                <div className="space-y-2">
                  <div className="flex items-center justify-between gap-2">
                    <Label>{t('models.webTools.sources')}</Label>
                    <div className="flex items-center gap-2">
                      <Switch
                        id={`${baseId}-auto-engines`}
                        checked={automatic}
                        disabled={saving}
                        onCheckedChange={(checked) =>
                          updateExec({ engines: checked ? [] : [...ENGINES] })
                        }
                      />
                      <Label htmlFor={`${baseId}-auto-engines`} className="text-xs font-normal">
                        {t('models.webTools.autoSources')}
                      </Label>
                    </div>
                  </div>
                  <ol className="divide-y rounded-md border">
                    {displayed.map((engine, i) => {
                      const checked = automatic || order.includes(engine);
                      return (
                        <li
                          key={engine}
                          className="flex items-center justify-between gap-2 px-3 py-2 text-sm"
                        >
                          <div className="flex items-center gap-2">
                            {automatic ? (
                              <span className="w-4 text-xs text-muted-foreground">{i + 1}.</span>
                            ) : (
                              <Checkbox
                                id={`${baseId}-engine-${engine}`}
                                checked={checked}
                                disabled={saving || (checked && order.length === 1)}
                                onCheckedChange={(use) =>
                                  updateExec({
                                    engines: use
                                      ? [...order, engine]
                                      : order.filter((id) => id !== engine),
                                  })
                                }
                              />
                            )}
                            {automatic ? (
                              <span>{ENGINE_NAMES[engine]}</span>
                            ) : (
                              <Label htmlFor={`${baseId}-engine-${engine}`}>
                                {ENGINE_NAMES[engine]}
                              </Label>
                            )}
                          </div>
                          {!automatic && checked && (
                            <div className="flex items-center gap-1">
                              <Button
                                type="button"
                                variant="ghost"
                                size="icon"
                                className="h-7 w-7"
                                disabled={saving || i === 0}
                                aria-label={t('models.webTools.moveUp', {
                                  engine: ENGINE_NAMES[engine],
                                })}
                                onClick={() => moveEngine(engine, -1)}
                              >
                                <ArrowUp className="h-3.5 w-3.5" />
                              </Button>
                              <Button
                                type="button"
                                variant="ghost"
                                size="icon"
                                className="h-7 w-7"
                                disabled={saving || i === order.length - 1}
                                aria-label={t('models.webTools.moveDown', {
                                  engine: ENGINE_NAMES[engine],
                                })}
                                onClick={() => moveEngine(engine, 1)}
                              >
                                <ArrowDown className="h-3.5 w-3.5" />
                              </Button>
                            </div>
                          )}
                        </li>
                      );
                    })}
                  </ol>
                </div>

                <KeyPicker
                  selected={enabledLineages}
                  keysMap={keysMap}
                  loading={keysLoading}
                  isError={keysError}
                  onRetry={onRetryKeys}
                  onChange={setEnabledLineages}
                />

                <div className="grid gap-3 sm:grid-cols-3">
                  <div className="space-y-1.5">
                    <Label htmlFor={`${baseId}-proxy`}>{t('models.webTools.proxy')}</Label>
                    <Select
                      value={currentProxy}
                      disabled={saving}
                      onValueChange={(proxy) => updateExec({ proxy })}
                    >
                      <SelectTrigger id={`${baseId}-proxy`}>
                        <SelectValue />
                      </SelectTrigger>
                      <SelectContent>
                        <SelectItem value="system">{t('models.webTools.systemProxy')}</SelectItem>
                        <SelectItem value="direct">{t('models.webTools.direct')}</SelectItem>
                        {extraProxies.map((name) => (
                          <SelectItem key={name} value={name}>
                            {name}
                          </SelectItem>
                        ))}
                      </SelectContent>
                    </Select>
                  </div>
                  <div className="space-y-1.5">
                    <Label htmlFor={`${baseId}-lang`}>{t('models.webTools.language')}</Label>
                    <Input
                      id={`${baseId}-lang`}
                      placeholder="zh-Hans"
                      disabled={saving}
                      value={execution.language ?? ''}
                      onChange={(e) => updateExec({ language: e.target.value })}
                    />
                  </div>
                  <div className="space-y-1.5">
                    <Label htmlFor={`${baseId}-region`}>{t('models.webTools.region')}</Label>
                    <Input
                      id={`${baseId}-region`}
                      placeholder="CN"
                      maxLength={2}
                      disabled={saving}
                      value={execution.region ?? ''}
                      onChange={(e) => updateExec({ region: e.target.value })}
                    />
                  </div>
                </div>

                <div className="grid gap-3 sm:grid-cols-2">
                  <div className="space-y-1.5">
                    <Label htmlFor={`${baseId}-allow`}>{t('models.webTools.allow')}</Label>
                    <Textarea
                      id={`${baseId}-allow`}
                      rows={2}
                      placeholder="example.org"
                      disabled={saving}
                      value={allowText}
                      onChange={(e) => setAllowText(e.target.value)}
                    />
                  </div>
                  <div className="space-y-1.5">
                    <Label htmlFor={`${baseId}-block`}>{t('models.webTools.block')}</Label>
                    <Textarea
                      id={`${baseId}-block`}
                      rows={2}
                      placeholder="example.org"
                      disabled={saving}
                      value={blockText}
                      onChange={(e) => setBlockText(e.target.value)}
                    />
                  </div>
                </div>

                <div className="border-t pt-3">
                  <button
                    type="button"
                    onClick={() => setAdvancedOpen((prev) => !prev)}
                    className="flex w-full items-center gap-1.5 text-sm font-medium text-muted-foreground hover:text-foreground"
                  >
                    <ChevronRight
                      className={cn('h-4 w-4 transition-transform', advancedOpen && 'rotate-90')}
                    />
                    {t('models.webTools.advanced')}
                  </button>
                  {advancedOpen && (
                    <div className="mt-3 space-y-4">
                      <div className="grid gap-3 sm:grid-cols-2">
                        {LIMITS.map(({ key, label, min, max, default: fallback }) => (
                          <div key={key} className="space-y-1.5">
                            <Label htmlFor={`${baseId}-${key}`}>
                              {t(`models.webTools.${label}`)}
                            </Label>
                            <Input
                              id={`${baseId}-${key}`}
                              type="number"
                              min={min}
                              max={max}
                              disabled={saving}
                              value={Number.isNaN(execution[key]) ? '' : (execution[key] ?? fallback)}
                              onChange={(e) => updateExec({ [key]: e.target.valueAsNumber })}
                            />
                          </div>
                        ))}
                      </div>
                      <div className="flex items-center gap-2">
                        <Switch
                          id={`${baseId}-fallback`}
                          checked={execution.fallback_to_upstream ?? false}
                          disabled={saving}
                          onCheckedChange={(checked) => updateExec({ fallback_to_upstream: checked })}
                        />
                        <Label htmlFor={`${baseId}-fallback`}>{t('models.webTools.fallback')}</Label>
                      </div>
                    </div>
                  )}
                </div>
              </>
            )}

            {error && (
              <Alert variant="destructive">
                <AlertCircle className="h-4 w-4" />
                <AlertDescription className="space-y-2">
                  <p>{error}</p>
                  {conflict && (
                    <Button
                      type="button"
                      variant="outline"
                      size="sm"
                      onClick={() => void onReload()}
                    >
                      {t('models.aliases.reloadLatest')}
                    </Button>
                  )}
                </AlertDescription>
              </Alert>
            )}
          </div>

          <DialogFooter className="border-t pt-3">
            <Button type="button" variant="outline" disabled={saving} onClick={onClose}>
              {t('common.cancel')}
            </Button>
            <Button
              type="submit"
              disabled={saving || conflict || invalidLimits || (enabled && enabledLineages.length === 0)}
            >
              {saving ? t('common.saving') : t('common.save')}
            </Button>
          </DialogFooter>
        </form>
      </DialogContent>
    </Dialog>
  );
}

function WebToolsTestDialog({
  open,
  disabled,
  onClose,
}: {
  open: boolean;
  disabled: boolean;
  onClose: () => void;
}) {
  const { t } = useTranslation();
  const baseId = useId();
  const [action, setAction] = useState<DiagnosticAction>('search');
  const [input, setInput] = useState('');
  const [pattern, setPattern] = useState('');
  const [busy, setBusy] = useState(false);
  const [result, setResult] = useState<DiagnosticResult | null>(null);
  const [error, setError] = useState('');

  useResetOnChange(open, () => {
    if (!open) return;
    setError('');
    setResult(null);
  });

  const canRun =
    !disabled && !busy && input.trim().length > 0 && (action !== 'find_in_page' || pattern.trim().length > 0);

  const handleSubmit = async (e: FormEvent) => {
    e.preventDefault();
    if (!canRun) return;
    const request =
      action === 'search'
        ? { action, query: input.trim() }
        : action === 'open_page'
          ? { action, url: input.trim() }
          : { action, url: input.trim(), pattern: pattern.trim() };
    setBusy(true);
    setError('');
    setResult(null);
    try {
      const data = await apiPost<DiagnosticResult>('/api/admin/models/web-tools/test', request);
      setResult(data);
    } catch (err) {
      setError(err instanceof Error ? err.message : t('models.webTools.testFailed'));
    } finally {
      setBusy(false);
    }
  };

  return (
    <Dialog open={open} onOpenChange={(o) => !o && !busy && onClose()}>
      <DialogContent className="flex max-h-[85dvh] flex-col sm:max-w-2xl">
        <form className="flex min-h-0 flex-col" onSubmit={(e) => void handleSubmit(e)}>
          <DialogHeader>
            <DialogTitle>{t('models.webTools.diagnostic')}</DialogTitle>
            <DialogDescription>{t('models.webTools.diagnosticHint')}</DialogDescription>
          </DialogHeader>

          <div className="min-h-0 flex-1 overflow-y-auto py-4 space-y-4">
            <div className="grid gap-3 sm:grid-cols-2">
              <div className="space-y-1.5">
                <Label htmlFor={`${baseId}-action`}>{t('models.webTools.testAction')}</Label>
                <Select
                  value={action}
                  disabled={disabled || busy}
                  onValueChange={(value) => {
                    setAction(value as DiagnosticAction);
                    setInput('');
                    setPattern('');
                    setResult(null);
                    setError('');
                  }}
                >
                  <SelectTrigger id={`${baseId}-action`}>
                    <SelectValue />
                  </SelectTrigger>
                  <SelectContent>
                    <SelectItem value="search">{t('models.webTools.testSearch')}</SelectItem>
                    <SelectItem value="open_page">{t('models.webTools.testOpen')}</SelectItem>
                    <SelectItem value="find_in_page">{t('models.webTools.testFind')}</SelectItem>
                  </SelectContent>
                </Select>
              </div>
              <div className="space-y-1.5">
                <Label htmlFor={`${baseId}-input`}>
                  {action === 'search'
                    ? t('models.webTools.testQuery')
                    : t('models.webTools.testUrl')}
                </Label>
                <Input
                  id={`${baseId}-input`}
                  type={action === 'search' ? 'search' : 'url'}
                  value={input}
                  disabled={disabled || busy}
                  onChange={(e) => setInput(e.target.value)}
                  required
                />
              </div>
              {action === 'find_in_page' && (
                <div className="space-y-1.5 sm:col-span-2">
                  <Label htmlFor={`${baseId}-pattern`}>{t('models.webTools.findText')}</Label>
                  <Input
                    id={`${baseId}-pattern`}
                    value={pattern}
                    disabled={disabled || busy}
                    onChange={(e) => setPattern(e.target.value)}
                    required
                  />
                </div>
              )}
            </div>

            {error && (
              <Alert variant="destructive">
                <AlertCircle className="h-4 w-4" />
                <AlertDescription>{error}</AlertDescription>
              </Alert>
            )}

            {result && (
              <div className="space-y-2 border-t pt-3">
                <p role="status" className="text-xs text-muted-foreground">
                  {t('models.webTools.testResult', {
                    count: result.sources.length,
                    ms: result.elapsed_ms,
                  })}
                  {result.cached ? ` · ${t('models.webTools.testCached')}` : ''}
                  {result.truncated ? ` · ${t('models.webTools.testTruncated')}` : ''}
                </p>
                {result.warnings.map((warning, idx) => (
                  <p key={idx} className="text-xs text-muted-foreground">
                    {warning.text}
                  </p>
                ))}
                <ul className="max-h-72 space-y-2 overflow-y-auto">
                  {result.sources.map((source, idx) => {
                    const link = publicLink(source.url);
                    return (
                      <li
                        key={`${source.url}:${idx}`}
                        className="space-y-1 rounded-md border p-3 text-xs"
                      >
                        {link ? (
                          <a
                            href={link}
                            target="_blank"
                            rel="noreferrer"
                            className="break-all font-medium underline"
                          >
                            {source.title || source.url}
                          </a>
                        ) : (
                          <span className="font-medium">{source.title || source.url}</span>
                        )}
                        {source.engine && (
                          <p className="text-[11px] text-muted-foreground">
                            {ENGINE_NAMES[source.engine as Engine] ?? source.engine}
                          </p>
                        )}
                        <p className="max-h-40 overflow-y-auto whitespace-pre-wrap break-words text-muted-foreground">
                          {source.text}
                        </p>
                      </li>
                    );
                  })}
                </ul>
              </div>
            )}
          </div>

          <DialogFooter className="border-t pt-3">
            <Button type="button" variant="outline" disabled={busy} onClick={onClose}>
              {t('common.close')}
            </Button>
            <Button type="submit" disabled={!canRun}>
              {busy ? t('common.loading') : t('models.webTools.runTest')}
            </Button>
          </DialogFooter>
        </form>
      </DialogContent>
    </Dialog>
  );
}
