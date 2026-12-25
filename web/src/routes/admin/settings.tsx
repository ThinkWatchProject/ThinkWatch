import { useEffect, useState, useCallback } from 'react';
import { useTranslation } from 'react-i18next';
import { useNavigate, useSearch } from '@tanstack/react-router';
import { useQuery, useQueryClient } from '@tanstack/react-query';
import Decimal from 'decimal.js';
import { Card, CardContent, CardHeader, CardTitle } from '@/components/ui/card';
import { Badge } from '@/components/ui/badge';
import { Input } from '@/components/ui/input';
import { Label } from '@/components/ui/label';
import { Separator } from '@/components/ui/separator';
import { Tabs, TabsContent, TabsList, TabsTrigger } from '@/components/ui/tabs';
import {
  Select,
  SelectTrigger,
  SelectValue,
  SelectContent,
  SelectItem,
} from '@/components/ui/select';
import { Settings, Shield, Key, Database, Lock, AlertCircle, MemoryStick, BarChart3, Cloud } from 'lucide-react';
import { Alert, AlertDescription } from '@/components/ui/alert';
import { Switch } from '@/components/ui/switch';
import { api, apiPatch } from '@/lib/api';
// Types, value-coercion helpers, and the small NumberField input
// live in the `settings/` sibling directory.
import {
  type AuditConfig,
  AUDIT_LOG_TYPES,
  DEFAULT_AUDIT_CATEGORY_SETTINGS,
  getSettingValue,
  parseAuditCategorySettings,
  type AuditCategorySettings,
  type AuditLogType,
  num,
  type SettingEntry,
  str,
  type SystemInfo,
} from './settings/types';
import { NumberField } from './settings/NumberField';
import { useFieldAutosave } from './settings/useFieldAutosave';
import { SaveIndicator } from './settings/SaveIndicator';
import { OidcWizardCard } from './settings/oidc/OidcWizardCard';

// One PATCH per field, keyed by the backend's dotted setting id. The
// server treats the body as a merge so sending a one-key object is the
// minimum-footprint way to commit an inline edit.
async function patchOne(key: string, value: unknown): Promise<void> {
  await apiPatch('/api/admin/settings', { settings: { [key]: value } });
}

// ---------------------------------------------------------------------------
// Component
// ---------------------------------------------------------------------------

export function SettingsPage() {
  const { t } = useTranslation();

  // URL is the source of truth for the active tab — makes the page
  // deep-linkable and keeps the browser back/forward buttons honest.
  // Typed via the route's `validateSearch` in router.tsx — schema
  // changes flip into compile errors here.
  const search = useSearch({ from: '/admin/settings' });
  const activeTab = search.tab ?? 'general';
  const navigate = useNavigate();
  const setTab = (tab: string) => {
    navigate({
      to: '/admin/settings',
      // Tab is re-validated in router.tsx so the cast is safe — anything
      // unknown falls through to undefined there.
      search: { tab: tab === 'general' ? undefined : (tab as 'auth') },
      replace: true,
    });
  };

  // Read-only state from dedicated endpoints
  const [systemInfo, setSystemInfo] = useState<SystemInfo | null>(null);
  const [health, setHealth] = useState<{ postgres: boolean; redis: boolean; clickhouse: boolean | null; s3: boolean | null } | null>(null);
  const [auditConfig, setAuditConfig] = useState<AuditConfig | null>(null);

  const [loading, setLoading] = useState(true);
  // Names of endpoints whose initial fetch failed. Surfaced as a single
  // banner so admins can tell a half-loaded page from a half-permission'd
  // one. Empty when everything loaded.
  const [loadErrors, setLoadErrors] = useState<string[]>([]);

  // --- Editable form state ---
  // General
  const [siteName, setSiteName] = useState('');
  const [publicProtocol, setPublicProtocol] = useState('');
  const [publicHost, setPublicHost] = useState('');
  const [publicPort, setPublicPort] = useState(0);
  // Auth
  const [accessTtl, setAccessTtl] = useState(3600);
  const [refreshTtl, setRefreshTtl] = useState(7);
  const [signatureDrift, setSignatureDrift] = useState(300);
  const [nonceTtl, setNonceTtl] = useState(300);
  const [allowRegistration, setAllowRegistration] = useState(false);
  const [defaultRole, setDefaultRole] = useState('');
  const [availableRoles, setAvailableRoles] = useState<{ id: string; name: string }[]>([]);
  // MCP Store
  const [registryUrl, setRegistryUrl] = useState('');
  const [mcpHealthInterval, setMcpHealthInterval] = useState(300);
  const [mcpSessionTtl, setMcpSessionTtl] = useState(3600);
  const [mcpCacheTtl, setMcpCacheTtl] = useState(0);
  // Gateway
  const [cacheTtl, setCacheTtl] = useState(0);
  const [requestTimeout, setRequestTimeout] = useState(30);
  const [bodyLimit, setBodyLimit] = useState(1048576);
  // Routing strategy + circuit-breaker tunables (gateway.* keys).
  const [defaultRoutingStrategy, setDefaultRoutingStrategy] = useState('weighted');
  const [defaultAffinityMode, setDefaultAffinityMode] = useState('provider');
  const [defaultAffinityTtlSecs, setDefaultAffinityTtlSecs] = useState(300);
  const [latencyStrategyK, setLatencyStrategyK] = useState(2.0);
  const [retryWaitSecs, setRetryWaitSecs] = useState(120);
  const [cbEnabled, setCbEnabled] = useState(true);
  const [cbErrorPct, setCbErrorPct] = useState(50);
  const [cbMinSamples, setCbMinSamples] = useState(10);
  const [cbWindowSecs, setCbWindowSecs] = useState(60);
  const [cbOpenSecs, setCbOpenSecs] = useState(30);
  // Security
  const [rateLimitFailClosed, setRateLimitFailClosed] = useState(false);
  const [clientIpSource, setClientIpSource] = useState('xff');
  const [clientIpXffPosition, setClientIpXffPosition] = useState('left');
  const [clientIpXffDepth, setClientIpXffDepth] = useState(1);
  // API Keys config
  const [defaultExpiry, setDefaultExpiry] = useState(90);
  const [inactivityTimeout, setInactivityTimeout] = useState(0);
  const [rotationPeriod, setRotationPeriod] = useState(0);
  const [gracePeriod, setGracePeriod] = useState(24);
  // Enterprise log controls
  const [auditLoggingEnabled, setAuditLoggingEnabled] = useState(true);
  const [auditCategorySettings, setAuditCategorySettings] = useState<AuditCategorySettings>(DEFAULT_AUDIT_CATEGORY_SETTINGS);
  const [captureRequestBodies, setCaptureRequestBodies] = useState(true);
  const [captureResponseBodies, setCaptureResponseBodies] = useState(true);
  const [captureToolArguments, setCaptureToolArguments] = useState(true);
  const [captureToolResults, setCaptureToolResults] = useState(true);

  // Data retention
  const [auditRetention, setAuditRetention] = useState(90);
  const [gatewayRetention, setGatewayRetention] = useState(90);
  const [mcpRetention, setMcpRetention] = useState(90);
  const [accessRetention, setAccessRetention] = useState(30);
  const [appRetention, setAppRetention] = useState(30);
  const [bodyRetention, setBodyRetention] = useState(30);
  const [bodyS3Lifecycle, setBodyS3Lifecycle] = useState(60);
  // Performance tuning
  const [perfHttpClientSecs, setPerfHttpClientSecs] = useState(15);
  const [perfMcpPoolSecs, setPerfMcpPoolSecs] = useState(30);
  const [perfConsoleRequestSecs, setPerfConsoleRequestSecs] = useState(30);
  const [perfDashboardWsIoSecs, setPerfDashboardWsIoSecs] = useState(5);
  const [perfDashboardWsTickSecs, setPerfDashboardWsTickSecs] = useState(4);
  const [perfDashboardWsMaxPerUser, setPerfDashboardWsMaxPerUser] = useState(4);

  // ---------------------------------------------------------------------------
  // Load
  // ---------------------------------------------------------------------------

  const populateForm = useCallback((data: Record<string, SettingEntry[]>) => {
    setSiteName(str(getSettingValue(data, 'setup', 'site_name'), ''));
    setPublicProtocol(str(getSettingValue(data, 'general', 'public_protocol'), ''));
    setPublicHost(str(getSettingValue(data, 'general', 'public_host'), ''));
    setPublicPort(num(getSettingValue(data, 'general', 'public_port'), 0));
    setAccessTtl(num(getSettingValue(data, 'auth', 'jwt_access_ttl_secs'), 900));
    setRefreshTtl(num(getSettingValue(data, 'auth', 'jwt_refresh_ttl_days'), 7));
    setSignatureDrift(num(getSettingValue(data, 'security', 'signature_drift_secs'), 300));
    setNonceTtl(num(getSettingValue(data, 'security', 'signature_nonce_ttl_secs'), 600));
    setAllowRegistration(getSettingValue(data, 'auth', 'allow_registration') === true);
    setDefaultRole(str(getSettingValue(data, 'auth', 'default_role'), ''));
    setRegistryUrl(str(getSettingValue(data, 'mcp_store', 'registry_url'), ''));
    setMcpHealthInterval(num(getSettingValue(data, 'mcp', 'health_interval_secs'), 300));
    setMcpSessionTtl(num(getSettingValue(data, 'mcp', 'session_ttl_secs'), 3600));
    setMcpCacheTtl(num(getSettingValue(data, 'mcp', 'cache_ttl_secs'), 0));
    setCacheTtl(num(getSettingValue(data, 'gateway', 'cache_ttl_secs'), 3600));
    setRequestTimeout(num(getSettingValue(data, 'gateway', 'request_timeout_secs'), 120));
    setBodyLimit(num(getSettingValue(data, 'gateway', 'body_limit_bytes'), 10485760));
    setDefaultRoutingStrategy(str(getSettingValue(data, 'gateway', 'default_routing_strategy'), 'weighted'));
    setDefaultAffinityMode(str(getSettingValue(data, 'gateway', 'default_affinity_mode'), 'provider'));
    setDefaultAffinityTtlSecs(num(getSettingValue(data, 'gateway', 'default_affinity_ttl_secs'), 300));
    setLatencyStrategyK(Number(getSettingValue(data, 'gateway', 'latency_strategy_k')) || 2.0);
    setRetryWaitSecs(num(getSettingValue(data, 'gateway', 'retry_wait_secs'), 120));
    setCbEnabled(getSettingValue(data, 'gateway', 'cb_enabled') !== false);
    setCbErrorPct(num(getSettingValue(data, 'gateway', 'cb_error_pct'), 50));
    setCbMinSamples(num(getSettingValue(data, 'gateway', 'cb_min_samples'), 10));
    setCbWindowSecs(num(getSettingValue(data, 'gateway', 'cb_window_secs'), 60));
    setCbOpenSecs(num(getSettingValue(data, 'gateway', 'cb_open_secs'), 30));

    setClientIpSource(str(getSettingValue(data, 'security', 'client_ip_source'), 'xff'));
    setClientIpXffPosition(str(getSettingValue(data, 'security', 'client_ip_xff_position'), 'left'));
    setClientIpXffDepth(num(getSettingValue(data, 'security', 'client_ip_xff_depth'), 1));
    setRateLimitFailClosed(getSettingValue(data, 'security', 'rate_limit_fail_closed') === true);

    setDefaultExpiry(num(getSettingValue(data, 'api_keys', 'default_expiry_days'), 90));
    setInactivityTimeout(num(getSettingValue(data, 'api_keys', 'inactivity_timeout_days'), 0));
    setRotationPeriod(num(getSettingValue(data, 'api_keys', 'rotation_period_days'), 0));
    setGracePeriod(num(getSettingValue(data, 'api_keys', 'rotation_grace_period_hours'), 24));

    setAuditLoggingEnabled(getSettingValue(data, 'audit', 'enabled') !== false);
    setAuditCategorySettings(parseAuditCategorySettings(getSettingValue(data, 'audit', 'category_settings')));
    setCaptureRequestBodies(getSettingValue(data, 'audit', 'capture_request_bodies') !== false);
    setCaptureResponseBodies(getSettingValue(data, 'audit', 'capture_response_bodies') !== false);
    setCaptureToolArguments(getSettingValue(data, 'audit', 'capture_tool_arguments') !== false);
    setCaptureToolResults(getSettingValue(data, 'audit', 'capture_tool_results') !== false);

    setAuditRetention(num(getSettingValue(data, 'data', 'retention_days_audit'), 90));
    setGatewayRetention(num(getSettingValue(data, 'data', 'retention_days_gateway'), 90));
    setMcpRetention(num(getSettingValue(data, 'data', 'retention_days_mcp'), 90));
    setAccessRetention(num(getSettingValue(data, 'data', 'retention_days_access'), 30));
    setAppRetention(num(getSettingValue(data, 'data', 'retention_days_app'), 30));
    setBodyRetention(num(getSettingValue(data, 'audit', 'body_retention_days'), 30));
    setBodyS3Lifecycle(num(getSettingValue(data, 'audit', 'body_s3_lifecycle_days'), 60));

    setPerfHttpClientSecs(num(getSettingValue(data, 'perf', 'http_client_secs'), 15));
    setPerfMcpPoolSecs(num(getSettingValue(data, 'perf', 'mcp_pool_secs'), 30));
    setPerfConsoleRequestSecs(num(getSettingValue(data, 'perf', 'console_request_secs'), 30));
    setPerfDashboardWsIoSecs(num(getSettingValue(data, 'perf', 'dashboard_ws_io_secs'), 5));
    setPerfDashboardWsTickSecs(num(getSettingValue(data, 'perf', 'dashboard_ws_tick_secs'), 4));
    setPerfDashboardWsMaxPerUser(num(getSettingValue(data, 'perf', 'dashboard_ws_max_per_user'), 4));
  }, []);

  useEffect(() => {
    // Each catch tags itself so a banner can name what failed without
    // collapsing every error into one opaque "loading failed".
    const failures: string[] = [];
    const tag = <T,>(label: string, fallback: T) => (err: unknown) => {
      failures.push(label);
      console.error(`settings: failed to load ${label}:`, err);
      return fallback;
    };
    Promise.all([
      api<SystemInfo>('/api/admin/settings/system').catch(tag('serverInfo', null)),
      api<AuditConfig>('/api/admin/settings/audit').catch(tag('auditConfig', null)),
      api<Record<string, SettingEntry[]>>('/api/admin/settings').catch(tag('settings', {})),
      api<{ postgres: boolean; redis: boolean; clickhouse: boolean | null; s3: boolean | null }>('/api/health').catch(tag('health', null)),
      api<{ items: { id: string; name: string }[] }>('/api/admin/roles').catch(tag('roles', { items: [] })),
    ])
      .then(([sys, audit, settings, hp, rolesData]) => {
        if (rolesData) setAvailableRoles(rolesData.items);
        setSystemInfo(sys);
        setHealth(hp);
        setAuditConfig(audit);
        populateForm(settings ?? {});
        setLoadErrors(failures);
      })
      .finally(() => setLoading(false));
  }, [populateForm]);

  // ---------------------------------------------------------------------------
  // Inline autosave — one hook per editable scalar. Text/number fields
  // debounce 600ms; switches and selects pass 0 so a toggle commits
  // immediately. The readOnly gateway fields (requestTimeout, bodyLimit)
  // need a restart to apply so they don't autosave.
  // ---------------------------------------------------------------------------
  const isLoaded = !loading;

  // General
  const siteNameSave = useFieldAutosave({ value: siteName, isLoaded, persist: (v) => patchOne('setup.site_name', v) });
  const publicProtocolSave = useFieldAutosave({ value: publicProtocol, isLoaded, persist: (v) => patchOne('general.public_protocol', v), debounceMs: 0 });
  const publicHostSave = useFieldAutosave({ value: publicHost, isLoaded, persist: (v) => patchOne('general.public_host', v) });
  const publicPortSave = useFieldAutosave({ value: publicPort, isLoaded, persist: (v) => patchOne('general.public_port', v) });
  // Auth
  const accessTtlSave = useFieldAutosave({ value: accessTtl, isLoaded, persist: (v) => patchOne('auth.jwt_access_ttl_secs', v) });
  const refreshTtlSave = useFieldAutosave({ value: refreshTtl, isLoaded, persist: (v) => patchOne('auth.jwt_refresh_ttl_days', v) });
  const allowRegistrationSave = useFieldAutosave({ value: allowRegistration, isLoaded, persist: (v) => patchOne('auth.allow_registration', v), debounceMs: 0 });
  const defaultRoleSave = useFieldAutosave({ value: defaultRole, isLoaded, persist: (v) => patchOne('auth.default_role', v), debounceMs: 0 });
  // Security
  const signatureDriftSave = useFieldAutosave({ value: signatureDrift, isLoaded, persist: (v) => patchOne('security.signature_drift_secs', v) });
  const nonceTtlSave = useFieldAutosave({ value: nonceTtl, isLoaded, persist: (v) => patchOne('security.signature_nonce_ttl_secs', v) });
  const clientIpSourceSave = useFieldAutosave({ value: clientIpSource, isLoaded, persist: (v) => patchOne('security.client_ip_source', v), debounceMs: 0 });
  const clientIpXffPositionSave = useFieldAutosave({ value: clientIpXffPosition, isLoaded, persist: (v) => patchOne('security.client_ip_xff_position', v), debounceMs: 0 });
  const clientIpXffDepthSave = useFieldAutosave({ value: clientIpXffDepth, isLoaded, persist: (v) => patchOne('security.client_ip_xff_depth', v) });
  const rateLimitFailClosedSave = useFieldAutosave({ value: rateLimitFailClosed, isLoaded, persist: (v) => patchOne('security.rate_limit_fail_closed', v), debounceMs: 0 });
  // MCP Store + runtime
  const registryUrlSave = useFieldAutosave({ value: registryUrl, isLoaded, persist: (v) => patchOne('mcp_store.registry_url', v) });
  const mcpHealthIntervalSave = useFieldAutosave({ value: mcpHealthInterval, isLoaded, persist: (v) => patchOne('mcp.health_interval_secs', v) });
  const mcpSessionTtlSave = useFieldAutosave({ value: mcpSessionTtl, isLoaded, persist: (v) => patchOne('mcp.session_ttl_secs', v) });
  const mcpCacheTtlSave = useFieldAutosave({ value: mcpCacheTtl, isLoaded, persist: (v) => patchOne('mcp.cache_ttl_secs', v) });
  // Gateway
  const cacheTtlSave = useFieldAutosave({ value: cacheTtl, isLoaded, persist: (v) => patchOne('gateway.cache_ttl_secs', v) });
  // Routing strategy + circuit-breaker
  const defaultRoutingStrategySave = useFieldAutosave({ value: defaultRoutingStrategy, isLoaded, persist: (v) => patchOne('gateway.default_routing_strategy', v), debounceMs: 0 });
  const defaultAffinityModeSave = useFieldAutosave({ value: defaultAffinityMode, isLoaded, persist: (v) => patchOne('gateway.default_affinity_mode', v), debounceMs: 0 });
  const defaultAffinityTtlSave = useFieldAutosave({ value: defaultAffinityTtlSecs, isLoaded, persist: (v) => patchOne('gateway.default_affinity_ttl_secs', v) });
  const latencyStrategyKSave = useFieldAutosave({ value: latencyStrategyK, isLoaded, persist: (v) => patchOne('gateway.latency_strategy_k', v) });
  const retryWaitSecsSave = useFieldAutosave({ value: retryWaitSecs, isLoaded, persist: (v) => patchOne('gateway.retry_wait_secs', v) });
  const cbEnabledSave = useFieldAutosave({ value: cbEnabled, isLoaded, persist: (v) => patchOne('gateway.cb_enabled', v), debounceMs: 0 });
  const cbErrorPctSave = useFieldAutosave({ value: cbErrorPct, isLoaded, persist: (v) => patchOne('gateway.cb_error_pct', v) });
  const cbMinSamplesSave = useFieldAutosave({ value: cbMinSamples, isLoaded, persist: (v) => patchOne('gateway.cb_min_samples', v) });
  const cbWindowSecsSave = useFieldAutosave({ value: cbWindowSecs, isLoaded, persist: (v) => patchOne('gateway.cb_window_secs', v) });
  const cbOpenSecsSave = useFieldAutosave({ value: cbOpenSecs, isLoaded, persist: (v) => patchOne('gateway.cb_open_secs', v) });
  // API Keys
  const defaultExpirySave = useFieldAutosave({ value: defaultExpiry, isLoaded, persist: (v) => patchOne('api_keys.default_expiry_days', v) });
  const inactivityTimeoutSave = useFieldAutosave({ value: inactivityTimeout, isLoaded, persist: (v) => patchOne('api_keys.inactivity_timeout_days', v) });
  const rotationPeriodSave = useFieldAutosave({ value: rotationPeriod, isLoaded, persist: (v) => patchOne('api_keys.rotation_period_days', v) });
  const gracePeriodSave = useFieldAutosave({ value: gracePeriod, isLoaded, persist: (v) => patchOne('api_keys.rotation_grace_period_hours', v) });
  // Enterprise log controls
  const auditLoggingEnabledSave = useFieldAutosave({ value: auditLoggingEnabled, isLoaded, persist: (v) => patchOne('audit.enabled', v), debounceMs: 0 });
  const auditCategorySettingsSave = useFieldAutosave({ value: auditCategorySettings, isLoaded, persist: (v) => patchOne('audit.category_settings', v), debounceMs: 0 });
  const captureRequestBodiesSave = useFieldAutosave({ value: captureRequestBodies, isLoaded, persist: (v) => patchOne('audit.capture_request_bodies', v), debounceMs: 0 });
  const captureResponseBodiesSave = useFieldAutosave({ value: captureResponseBodies, isLoaded, persist: (v) => patchOne('audit.capture_response_bodies', v), debounceMs: 0 });
  const captureToolArgumentsSave = useFieldAutosave({ value: captureToolArguments, isLoaded, persist: (v) => patchOne('audit.capture_tool_arguments', v), debounceMs: 0 });
  const captureToolResultsSave = useFieldAutosave({ value: captureToolResults, isLoaded, persist: (v) => patchOne('audit.capture_tool_results', v), debounceMs: 0 });

  // Data retention
  const auditRetentionSave = useFieldAutosave({ value: auditRetention, isLoaded, persist: (v) => patchOne('data.retention_days_audit', v) });
  const gatewayRetentionSave = useFieldAutosave({ value: gatewayRetention, isLoaded, persist: (v) => patchOne('data.retention_days_gateway', v) });
  const mcpRetentionSave = useFieldAutosave({ value: mcpRetention, isLoaded, persist: (v) => patchOne('data.retention_days_mcp', v) });
  const accessRetentionSave = useFieldAutosave({ value: accessRetention, isLoaded, persist: (v) => patchOne('data.retention_days_access', v) });
  const appRetentionSave = useFieldAutosave({ value: appRetention, isLoaded, persist: (v) => patchOne('data.retention_days_app', v) });
  const bodyRetentionSave = useFieldAutosave({ value: bodyRetention, isLoaded, persist: (v) => patchOne('audit.body_retention_days', v) });
  const bodyS3LifecycleSave = useFieldAutosave({ value: bodyS3Lifecycle, isLoaded, persist: (v) => patchOne('audit.body_s3_lifecycle_days', v) });
  // Performance
  const perfHttpClientSave = useFieldAutosave({ value: perfHttpClientSecs, isLoaded, persist: (v) => patchOne('perf.http_client_secs', v) });
  const perfMcpPoolSave = useFieldAutosave({ value: perfMcpPoolSecs, isLoaded, persist: (v) => patchOne('perf.mcp_pool_secs', v) });
  const perfConsoleRequestSave = useFieldAutosave({ value: perfConsoleRequestSecs, isLoaded, persist: (v) => patchOne('perf.console_request_secs', v) });
  const perfDashboardWsIoSave = useFieldAutosave({ value: perfDashboardWsIoSecs, isLoaded, persist: (v) => patchOne('perf.dashboard_ws_io_secs', v) });
  const perfDashboardWsTickSave = useFieldAutosave({ value: perfDashboardWsTickSecs, isLoaded, persist: (v) => patchOne('perf.dashboard_ws_tick_secs', v) });
  const perfDashboardWsMaxPerUserSave = useFieldAutosave({ value: perfDashboardWsMaxPerUser, isLoaded, persist: (v) => patchOne('perf.dashboard_ws_max_per_user', v) });


  const updateAuditCategory = (type: AuditLogType, update: Partial<AuditCategorySettings[AuditLogType]>) => {
    setAuditCategorySettings((current) => ({
      ...current,
      [type]: { ...current[type], ...update },
    }));
  };

  const auditCategoryLabelKey: Record<AuditLogType, string> = {
    audit: 'settings.logging.categories.audit',
    gateway: 'settings.logging.categories.gateway',
    mcp: 'settings.logging.categories.mcp',
    access: 'settings.logging.categories.access',
    app: 'settings.logging.categories.app',
  };

  // ---------------------------------------------------------------------------
  // Render
  // ---------------------------------------------------------------------------

  return (
    <div className="space-y-6">
      <div>
        <h1 className="text-2xl font-semibold tracking-tight">{t('settingsPage.title')}</h1>
        <p className="text-muted-foreground">
          {t('settingsPage.subtitle')} <span className="text-xs">· {t('settings.autosaveHint')}</span>
        </p>
      </div>

      {loadErrors.length > 0 && (
        <Alert variant="destructive">
          <AlertCircle className="h-4 w-4" />
          <AlertDescription>
            {t('settingsPage.partialLoadFailure', {
              what: loadErrors.map((k) => t(`settingsPage.loadKey.${k}`)).join(', '),
            })}
          </AlertDescription>
        </Alert>
      )}

      <Tabs value={activeTab} onValueChange={setTab}>
        <TabsList>
          <TabsTrigger value="general">
            <Settings className="h-4 w-4" />
            {t('settings.general')}
          </TabsTrigger>
          <TabsTrigger value="auth">
            <Shield className="h-4 w-4" />
            {t('settings.auth')}
          </TabsTrigger>
          <TabsTrigger value="gateway">
            <Lock className="h-4 w-4" />
            {t('settings.gateway')}
          </TabsTrigger>
          <TabsTrigger value="security">
            <Shield className="h-4 w-4" />
            {t('settings.security')}
          </TabsTrigger>
          <TabsTrigger value="apikeys">
            <Key className="h-4 w-4" />
            {t('settings.apiKeysConfig')}
          </TabsTrigger>
          <TabsTrigger value="audit">
            <Database className="h-4 w-4" />
            {t('settings.auditConfig')}
          </TabsTrigger>
          <TabsTrigger value="perf">
            <Settings className="h-4 w-4" />
            {t('settings.perf')}
          </TabsTrigger>
        </TabsList>

        {/* ---------------------------------------------------------------- */}
        {/* General Tab                                                       */}
        {/* ---------------------------------------------------------------- */}
        <TabsContent value="general">
          <div className="space-y-6">
            {/* System info — read-only */}
            <Card>
              <CardHeader>
                <CardTitle className="text-base">{t('settingsPage.serverInfo')}</CardTitle>
              </CardHeader>
              <CardContent>
                {loading ? (
                  <p className="text-sm text-muted-foreground">{t('common.loading')}</p>
                ) : (
                  <div className="space-y-4">
                    <div className="grid gap-4 sm:grid-cols-3">
                      <div>
                        <Label className="text-xs text-muted-foreground">{t('settingsPage.version')}</Label>
                        <p className="text-sm font-medium">{systemInfo?.version ?? '—'}</p>
                      </div>
                      <div>
                        <Label className="text-xs text-muted-foreground">{t('settingsPage.uptime')}</Label>
                        <p className="text-sm font-medium">{systemInfo?.uptime ?? '—'}</p>
                      </div>
                      <div>
                        <Label className="text-xs text-muted-foreground">{t('settingsPage.rustVersion')}</Label>
                        <p className="text-sm font-medium">{systemInfo?.rust_version ?? '—'}</p>
                      </div>
                    </div>
                    <div className="grid gap-4 sm:grid-cols-3 mt-4">
                      <div>
                        <Label className="text-xs text-muted-foreground">{t('settingsPage.serverHost')}</Label>
                        <p className="text-sm font-medium font-mono">{systemInfo?.server_host ?? '—'}</p>
                      </div>
                      <div>
                        <Label className="text-xs text-muted-foreground">{t('settingsPage.gatewayPort')}</Label>
                        <p className="text-sm font-medium font-mono">{systemInfo?.gateway_port ?? '—'}</p>
                      </div>
                      <div>
                        <Label className="text-xs text-muted-foreground">{t('settingsPage.consolePort')}</Label>
                        <p className="text-sm font-medium font-mono">{systemInfo?.console_port ?? '—'}</p>
                      </div>
                    </div>
                    <Separator className="my-4" />
                    <div>
                      <Label className="text-xs text-muted-foreground">{t('dashboard.systemStatus')}</Label>
                      <div className="mt-2 grid gap-2 sm:grid-cols-2 lg:grid-cols-4">
                        {[
                          { name: 'PostgreSQL', key: 'postgres' as const, icon: Database },
                          { name: 'Redis', key: 'redis' as const, icon: MemoryStick },
                          { name: 'ClickHouse', key: 'clickhouse' as const, icon: BarChart3 },
                          { name: 'S3', key: 's3' as const, icon: Cloud },
                        ].map((svc) => {
                          const raw = health?.[svc.key];
                          const notConfigured = raw === null;
                          const ok = raw === true;
                          return (
                            <div key={svc.key} className="flex items-center justify-between rounded-md border px-3 py-2">
                              <div className="flex items-center gap-2">
                                <svc.icon className="h-4 w-4 text-muted-foreground" />
                                <span className="text-sm font-medium">{svc.name}</span>
                              </div>
                              <Badge variant={notConfigured ? 'outline' : ok ? 'default' : 'destructive'}>
                                {notConfigured
                                  ? t('settingsPage.notConfigured')
                                  : ok
                                    ? t('common.healthy')
                                    : t('dashboard.unreachable')}
                              </Badge>
                            </div>
                          );
                        })}
                      </div>
                    </div>
                  </div>
                )}
              </CardContent>
            </Card>

            {/* Site name — editable */}
            <Card>
              <CardHeader>
                <CardTitle className="text-base flex items-center gap-2">
                  {t('settings.siteName')}
                  <SaveIndicator state={siteNameSave.state} error={siteNameSave.error} />
                </CardTitle>
              </CardHeader>
              <CardContent>
                <div className="max-w-sm">
                  <Input
                    value={siteName}
                    onChange={(e) => setSiteName(e.target.value)}
                    placeholder="ThinkWatch"
                  />
                </div>
              </CardContent>
            </Card>

            {/* Public Gateway URL — editable */}
            <Card>
              <CardHeader>
                <CardTitle className="text-base">{t('settings.publicGatewayUrl')}</CardTitle>
                <p className="text-xs text-muted-foreground mt-1">
                  {t('settings.publicGatewayUrlHint')}
                </p>
              </CardHeader>
              <CardContent>
                <div className="grid gap-4 sm:grid-cols-3">
                  <div>
                    <div className="flex items-center justify-between gap-2">
                      <Label className="text-sm">{t('settings.publicProtocol')}</Label>
                      <SaveIndicator state={publicProtocolSave.state} error={publicProtocolSave.error} />
                    </div>
                    <Select value={publicProtocol || 'auto'} onValueChange={(v) => setPublicProtocol(v === 'auto' ? '' : v)}>
                      <SelectTrigger className="mt-1">
                        <SelectValue />
                      </SelectTrigger>
                      <SelectContent>
                        <SelectItem value="auto">{t('settings.auto')}</SelectItem>
                        <SelectItem value="http">http</SelectItem>
                        <SelectItem value="https">https</SelectItem>
                      </SelectContent>
                    </Select>
                  </div>
                  <div>
                    <div className="flex items-center justify-between gap-2">
                      <Label className="text-sm">{t('settings.publicHost')}</Label>
                      <SaveIndicator state={publicHostSave.state} error={publicHostSave.error} />
                    </div>
                    <Input
                      className="mt-1"
                      value={publicHost}
                      onChange={(e) => setPublicHost(e.target.value)}
                      placeholder={t('settings.publicHostPlaceholder')}
                    />
                  </div>
                  <div>
                    <div className="flex items-center justify-between gap-2">
                      <Label className="text-sm">{t('settings.publicPort')}</Label>
                      <SaveIndicator state={publicPortSave.state} error={publicPortSave.error} />
                    </div>
                    <Input
                      className="mt-1"
                      type="number"
                      min={0}
                      max={65535}
                      value={publicPort}
                      onChange={(e) => setPublicPort(Number(e.target.value) || 0)}
                      placeholder="0"
                    />
                    <p className="text-xs text-muted-foreground mt-1">{t('settings.publicPortHint')}</p>
                  </div>
                </div>
              </CardContent>
            </Card>

          </div>
        </TabsContent>

        {/* ---------------------------------------------------------------- */}
        {/* Auth Tab                                                          */}
        {/* ---------------------------------------------------------------- */}
        <TabsContent value="auth">
          <div className="space-y-6">
            <Card>
              <CardHeader>
                <CardTitle className="text-base">{t('settings.auth')}</CardTitle>
              </CardHeader>
              <CardContent>
                <div className="grid gap-6 sm:grid-cols-2 max-w-2xl">
                  <NumberField label={t('settings.accessTtl')} value={accessTtl} onChange={setAccessTtl} min={60} max={86400}
                    indicator={<SaveIndicator state={accessTtlSave.state} error={accessTtlSave.error} />} />
                  <NumberField label={t('settings.refreshTtl')} value={refreshTtl} onChange={setRefreshTtl} min={1} max={365}
                    indicator={<SaveIndicator state={refreshTtlSave.state} error={refreshTtlSave.error} />} />
                  <NumberField label={t('settings.signatureDrift')} value={signatureDrift} onChange={setSignatureDrift} min={0} max={3600}
                    indicator={<SaveIndicator state={signatureDriftSave.state} error={signatureDriftSave.error} />} />
                  <NumberField label={t('settings.nonceTtl')} value={nonceTtl} onChange={setNonceTtl} min={0} max={3600}
                    indicator={<SaveIndicator state={nonceTtlSave.state} error={nonceTtlSave.error} />} />
                </div>
                <Separator className="my-6" />
                <div className="flex items-center justify-between max-w-2xl">
                  <div>
                    <Label className="text-sm">{t('settings.allowRegistration')}</Label>
                    <p className="text-xs text-muted-foreground mt-0.5">{t('settings.allowRegistrationHint')}</p>
                  </div>
                  <div className="flex items-center gap-2">
                    <SaveIndicator state={allowRegistrationSave.state} error={allowRegistrationSave.error} />
                    <Switch checked={allowRegistration} onCheckedChange={setAllowRegistration} />
                  </div>
                </div>
                <Separator className="my-6" />
                <div className="space-y-2 max-w-2xl">
                  <div className="flex items-center justify-between gap-2">
                    <Label className="text-sm">{t('settings.defaultRole')}</Label>
                    <SaveIndicator state={defaultRoleSave.state} error={defaultRoleSave.error} />
                  </div>
                  <p className="text-xs text-muted-foreground">{t('settings.defaultRoleHint')}</p>
                  <Select value={defaultRole || '__none__'} onValueChange={(v) => setDefaultRole(v === '__none__' ? '' : v)}>
                    <SelectTrigger className="w-64">
                      <SelectValue placeholder={t('settings.noRole')} />
                    </SelectTrigger>
                    <SelectContent>
                      <SelectItem value="__none__">{t('settings.noRole')}</SelectItem>
                      {availableRoles.map((r) => (
                        <SelectItem key={r.id} value={r.name}>{r.name}</SelectItem>
                      ))}
                    </SelectContent>
                  </Select>
                </div>
              </CardContent>
            </Card>

            <OidcWizardCard />
          </div>
        </TabsContent>

        {/* ---------------------------------------------------------------- */}
        {/* Gateway Tab                                                       */}
        {/* ---------------------------------------------------------------- */}
        <TabsContent value="gateway" className="space-y-6">
          <Card>
            <CardHeader>
              <CardTitle className="text-base">{t('settings.gateway')}</CardTitle>
            </CardHeader>
            <CardContent>
              <div className="grid gap-6 sm:grid-cols-2 max-w-2xl">
                <NumberField
                  label={t('settings.cacheTtl')}
                  value={cacheTtl}
                  onChange={setCacheTtl}
                  min={0}
                  max={86400}
                  hint={t('settings.zeroDisabled')}
                  indicator={<SaveIndicator state={cacheTtlSave.state} error={cacheTtlSave.error} />}
                />
                <NumberField
                  label={`${t('settingsPage.gatewayPort')} — Request Timeout (s)`}
                  value={requestTimeout}
                  onChange={setRequestTimeout}
                  min={1}
                  max={600}
                  readOnly
                  hint={t('settings.requiresRestart')}
                />
                <NumberField
                  label="Body Limit (bytes)"
                  value={bodyLimit}
                  onChange={setBodyLimit}
                  min={1024}
                  max={104857600}
                  readOnly
                  hint={t('settings.requiresRestart')}
                />
              </div>
            </CardContent>
          </Card>

          {/* Routing strategy: gateway-wide defaults that per-model
              configs override. Touching these flips the strategy for
              every model that hasn't set its own. */}
          <Card>
            <CardHeader>
              <CardTitle className="text-base">{t('settings.routingTitle')}</CardTitle>
            </CardHeader>
            <CardContent>
              <div className="grid gap-4 sm:grid-cols-2 max-w-2xl">
                <div className="space-y-2">
                  <div className="flex items-center justify-between gap-2">
                    <Label className="text-sm">{t('settings.defaultRoutingStrategy')}</Label>
                    <SaveIndicator state={defaultRoutingStrategySave.state} error={defaultRoutingStrategySave.error} />
                  </div>
                  <Select value={defaultRoutingStrategy} onValueChange={setDefaultRoutingStrategy}>
                    <SelectTrigger><SelectValue /></SelectTrigger>
                    <SelectContent>
                      <SelectItem value="weighted">{t('settings.strategy.weighted')}</SelectItem>
                      <SelectItem value="latency">{t('settings.strategy.latency')}</SelectItem>
                      <SelectItem value="health">{t('settings.strategy.health')}</SelectItem>
                      <SelectItem value="latency_health">{t('settings.strategy.latency_health')}</SelectItem>
                    </SelectContent>
                  </Select>
                  <p className="text-xs text-muted-foreground">{t('settings.defaultRoutingStrategyHint')}</p>
                </div>
                <div className="space-y-2">
                  <div className="flex items-center justify-between gap-2">
                    <Label className="text-sm">{t('settings.defaultAffinityMode')}</Label>
                    <SaveIndicator state={defaultAffinityModeSave.state} error={defaultAffinityModeSave.error} />
                  </div>
                  <Select value={defaultAffinityMode} onValueChange={setDefaultAffinityMode}>
                    <SelectTrigger><SelectValue /></SelectTrigger>
                    <SelectContent>
                      <SelectItem value="none">{t('settings.affinity.none')}</SelectItem>
                      <SelectItem value="provider">{t('settings.affinity.provider')}</SelectItem>
                      <SelectItem value="route">{t('settings.affinity.route')}</SelectItem>
                    </SelectContent>
                  </Select>
                  <p className="text-xs text-muted-foreground">{t('settings.defaultAffinityModeHint')}</p>
                </div>
                <NumberField
                  label={t('settings.defaultAffinityTtl')}
                  value={defaultAffinityTtlSecs}
                  onChange={setDefaultAffinityTtlSecs}
                  min={0}
                  max={86400}
                  hint={t('settings.defaultAffinityTtlHint')}
                  indicator={<SaveIndicator state={defaultAffinityTtlSave.state} error={defaultAffinityTtlSave.error} />}
                />
                <div className="space-y-2">
                  <div className="flex items-center justify-between gap-2">
                    <Label className="text-sm">{t('settings.latencyStrategyK')}</Label>
                    <SaveIndicator state={latencyStrategyKSave.state} error={latencyStrategyKSave.error} />
                  </div>
                  <Input
                    type="number"
                    min={0.5}
                    max={8}
                    step={0.5}
                    value={latencyStrategyK}
                    onChange={(e) => setLatencyStrategyK(Number(e.target.value) || 0)}
                  />
                  <p className="text-xs text-muted-foreground">{t('settings.latencyStrategyKHint')}</p>
                </div>
                <NumberField
                  label={t('settings.retryWaitSecs')}
                  value={retryWaitSecs}
                  onChange={setRetryWaitSecs}
                  min={0}
                  max={600}
                  hint={t('settings.retryWaitSecsHint')}
                  indicator={<SaveIndicator state={retryWaitSecsSave.state} error={retryWaitSecsSave.error} />}
                />
              </div>
            </CardContent>
          </Card>

          {/* Circuit breaker: trip routes whose recent error rate
              crosses the threshold so they stop receiving traffic
              until the cooldown elapses. Disabling skips the trip
              check entirely (routes always selectable). */}
          <Card>
            <CardHeader>
              <CardTitle className="text-base">{t('settings.cbTitle')}</CardTitle>
            </CardHeader>
            <CardContent>
              <div className="space-y-4 max-w-2xl">
                <div className="flex items-center gap-2">
                  <Switch checked={cbEnabled} onCheckedChange={setCbEnabled} id="cb-enabled" />
                  <Label htmlFor="cb-enabled" className="text-sm">
                    {t('settings.cbEnabled')}
                  </Label>
                  <SaveIndicator state={cbEnabledSave.state} error={cbEnabledSave.error} />
                </div>
                <div className="grid gap-4 sm:grid-cols-2">
                  <NumberField
                    label={t('settings.cbErrorPct')}
                    value={cbErrorPct}
                    onChange={setCbErrorPct}
                    min={1}
                    max={100}
                    hint={t('settings.cbErrorPctHint')}
                    indicator={<SaveIndicator state={cbErrorPctSave.state} error={cbErrorPctSave.error} />}
                  />
                  <NumberField
                    label={t('settings.cbMinSamples')}
                    value={cbMinSamples}
                    onChange={setCbMinSamples}
                    min={1}
                    max={100000}
                    hint={t('settings.cbMinSamplesHint')}
                    indicator={<SaveIndicator state={cbMinSamplesSave.state} error={cbMinSamplesSave.error} />}
                  />
                  <NumberField
                    label={t('settings.cbWindowSecs')}
                    value={cbWindowSecs}
                    onChange={setCbWindowSecs}
                    min={5}
                    max={3600}
                    hint={t('settings.cbWindowSecsHint')}
                    indicator={<SaveIndicator state={cbWindowSecsSave.state} error={cbWindowSecsSave.error} />}
                  />
                  <NumberField
                    label={t('settings.cbOpenSecs')}
                    value={cbOpenSecs}
                    onChange={setCbOpenSecs}
                    min={1}
                    max={3600}
                    hint={t('settings.cbOpenSecsHint')}
                    indicator={<SaveIndicator state={cbOpenSecsSave.state} error={cbOpenSecsSave.error} />}
                  />
                </div>
              </div>
            </CardContent>
          </Card>

          <Card>
            <CardHeader>
              <CardTitle className="text-base">{t('settings.mcpStoreTitle')}</CardTitle>
            </CardHeader>
            <CardContent>
              <div className="space-y-2 max-w-2xl">
                <div className="flex items-center justify-between gap-2">
                  <Label className="text-sm">{t('settings.registryUrl')}</Label>
                  <SaveIndicator state={registryUrlSave.state} error={registryUrlSave.error} />
                </div>
                <p className="text-xs text-muted-foreground">{t('settings.registryUrlHint')}</p>
                <Input value={registryUrl} onChange={(e) => setRegistryUrl(e.target.value)} placeholder="https://thinkwatch.dev/registry/mcp-templates.json" />
              </div>
            </CardContent>
          </Card>

          {/* Background health-check cadence — read on every loop tick
              so changes here propagate to the next probe round without
              a server restart. */}
          <Card>
            <CardHeader>
              <CardTitle className="text-base">{t('settings.mcpRuntimeTitle')}</CardTitle>
            </CardHeader>
            <CardContent>
              <div className="space-y-2 max-w-md">
                <div className="flex items-center justify-between gap-2">
                  <Label className="text-sm">{t('settings.mcpHealthIntervalLabel')}</Label>
                  <SaveIndicator state={mcpHealthIntervalSave.state} error={mcpHealthIntervalSave.error} />
                </div>
                <p className="text-xs text-muted-foreground">{t('settings.mcpHealthIntervalHint')}</p>
                <Input
                  type="number"
                  min={5}
                  step={5}
                  value={mcpHealthInterval}
                  onChange={(e) => setMcpHealthInterval(Number(e.target.value) || 0)}
                />
              </div>
              <div className="space-y-2 max-w-md mt-4">
                <div className="flex items-center justify-between gap-2">
                  <Label className="text-sm">{t('settings.mcpSessionTtlLabel')}</Label>
                  <SaveIndicator state={mcpSessionTtlSave.state} error={mcpSessionTtlSave.error} />
                </div>
                <p className="text-xs text-muted-foreground">{t('settings.mcpSessionTtlHint')}</p>
                <Input
                  type="number"
                  min={60}
                  step={60}
                  value={mcpSessionTtl}
                  onChange={(e) => setMcpSessionTtl(Number(e.target.value) || 0)}
                />
              </div>
              <div className="space-y-2 max-w-md mt-4">
                <div className="flex items-center justify-between gap-2">
                  <Label className="text-sm">{t('settings.mcpCacheTtlLabel')}</Label>
                  <SaveIndicator state={mcpCacheTtlSave.state} error={mcpCacheTtlSave.error} />
                </div>
                <p className="text-xs text-muted-foreground">{t('settings.mcpCacheTtlHint')}</p>
                <Input
                  type="number"
                  min={0}
                  step={60}
                  value={mcpCacheTtl}
                  onChange={(e) => setMcpCacheTtl(Number(e.target.value) || 0)}
                />
              </div>
            </CardContent>
          </Card>

          <PlatformPricingCard />
        </TabsContent>

        {/* ---------------------------------------------------------------- */}
        {/* Security Tab                                                      */}
        {/* ---------------------------------------------------------------- */}
        <TabsContent value="security">
          <div className="space-y-6">
            {/* Client IP resolution */}
            <Card>
              <CardHeader>
                <CardTitle className="text-base">{t('settings.clientIpTitle')}</CardTitle>
              </CardHeader>
              <CardContent>
                <div className="grid gap-6 sm:grid-cols-2 max-w-2xl">
                  <div className="space-y-1">
                    <div className="flex items-center justify-between gap-2">
                      <Label className="text-sm">{t('settings.clientIpSource')}</Label>
                      <SaveIndicator state={clientIpSourceSave.state} error={clientIpSourceSave.error} />
                    </div>
                    <Select value={clientIpSource} onValueChange={setClientIpSource}>
                      <SelectTrigger>
                        <SelectValue />
                      </SelectTrigger>
                      <SelectContent>
                        <SelectItem value="connection">{t('settings.ipSourceConnection')}</SelectItem>
                        <SelectItem value="xff">{t('settings.ipSourceXff')}</SelectItem>
                        <SelectItem value="x-real-ip">{t('settings.ipSourceXRealIp')}</SelectItem>
                      </SelectContent>
                    </Select>
                    <p className="text-xs text-muted-foreground">{t('settings.clientIpSourceHint')}</p>
                  </div>
                  {clientIpSource === 'xff' && (
                    <>
                      <div className="space-y-1">
                        <div className="flex items-center justify-between gap-2">
                          <Label className="text-sm">{t('settings.xffPosition')}</Label>
                          <SaveIndicator state={clientIpXffPositionSave.state} error={clientIpXffPositionSave.error} />
                        </div>
                        <Select value={clientIpXffPosition} onValueChange={setClientIpXffPosition}>
                          <SelectTrigger>
                            <SelectValue />
                          </SelectTrigger>
                          <SelectContent>
                            <SelectItem value="left">{t('settings.xffPositionLeft')}</SelectItem>
                            <SelectItem value="right">{t('settings.xffPositionRight')}</SelectItem>
                          </SelectContent>
                        </Select>
                      </div>
                      <NumberField
                        label={t('settings.xffDepth')}
                        value={clientIpXffDepth}
                        onChange={setClientIpXffDepth}
                        min={1}
                        max={20}
                        hint={t('settings.xffDepthHint')}
                        indicator={<SaveIndicator state={clientIpXffDepthSave.state} error={clientIpXffDepthSave.error} />}
                      />
                    </>
                  )}
                </div>
              </CardContent>
            </Card>

            {/* Rate limiter failure mode */}
            <Card>
              <CardHeader>
                <CardTitle className="text-base">{t('settings.rateLimiter.title')}</CardTitle>
              </CardHeader>
              <CardContent>
                <div className="flex items-start justify-between max-w-2xl gap-4">
                  <div>
                    <Label className="text-sm">{t('settings.rateLimiter.failClosed')}</Label>
                    <p className="text-xs text-muted-foreground mt-0.5 max-w-xl">
                      {t('settings.rateLimiter.failClosedHint')}
                    </p>
                  </div>
                  <div className="flex items-center gap-2">
                    <SaveIndicator state={rateLimitFailClosedSave.state} error={rateLimitFailClosedSave.error} />
                    <Switch
                      checked={rateLimitFailClosed}
                      onCheckedChange={setRateLimitFailClosed}
                    />
                  </div>
                </div>
              </CardContent>
            </Card>

          </div>
        </TabsContent>

        {/* ---------------------------------------------------------------- */}
        {/* Budget Tab                                                        */}
        {/* ---------------------------------------------------------------- */}
        {/* ---------------------------------------------------------------- */}
        {/* API Keys Config Tab                                               */}
        {/* ---------------------------------------------------------------- */}
        <TabsContent value="apikeys">
          <Card>
            <CardHeader>
              <CardTitle className="text-base">{t('settings.apiKeysConfig')}</CardTitle>
            </CardHeader>
            <CardContent>
              <div className="grid gap-6 sm:grid-cols-2 max-w-2xl">
                <NumberField label={t('settings.defaultExpiry')} value={defaultExpiry} onChange={setDefaultExpiry} min={0} max={3650} hint={t('settings.zeroDisabled')}
                  indicator={<SaveIndicator state={defaultExpirySave.state} error={defaultExpirySave.error} />} />
                <NumberField label={t('settings.inactivityTimeout')} value={inactivityTimeout} onChange={setInactivityTimeout} min={0} max={365} hint={t('settings.zeroDisabled')}
                  indicator={<SaveIndicator state={inactivityTimeoutSave.state} error={inactivityTimeoutSave.error} />} />
                <NumberField label={t('settings.rotationPeriod')} value={rotationPeriod} onChange={setRotationPeriod} min={0} max={365} hint={t('settings.zeroDisabled')}
                  indicator={<SaveIndicator state={rotationPeriodSave.state} error={rotationPeriodSave.error} />} />
                <NumberField label={t('settings.gracePeriod')} value={gracePeriod} onChange={setGracePeriod} min={0} max={720}
                  indicator={<SaveIndicator state={gracePeriodSave.state} error={gracePeriodSave.error} />} />
              </div>
            </CardContent>
          </Card>
        </TabsContent>

        {/* ---------------------------------------------------------------- */}
        {/* Audit Tab                                                         */}
        {/* ---------------------------------------------------------------- */}
        <TabsContent value="audit">
          <div className="space-y-6">
            {/* Global log switch + per-category policy */}
            <Card>
              <CardHeader>
                <div className="flex items-start justify-between gap-4">
                  <div>
                    <CardTitle className="text-base">{t('settings.logging.title')}</CardTitle>
                    <p className="text-xs text-muted-foreground mt-1 max-w-2xl">
                      {t('settings.logging.hint')}
                    </p>
                  </div>
                  <div className="flex items-center gap-2 shrink-0">
                    <SaveIndicator state={auditLoggingEnabledSave.state} error={auditLoggingEnabledSave.error} />
                    <Switch
                      checked={auditLoggingEnabled}
                      onCheckedChange={setAuditLoggingEnabled}
                      aria-label={t('settings.logging.enabled')}
                    />
                  </div>
                </div>
              </CardHeader>
              <CardContent>
                <div className="rounded-md border divide-y">
                  <div className="grid grid-cols-[minmax(0,1fr)_auto_8rem] items-center gap-4 px-4 py-3 text-xs font-medium text-muted-foreground">
                    <span>{t('settings.logging.category')}</span>
                    <span>{t('settings.logging.recording')}</span>
                    <span>{t('settings.logging.sampleRate')}</span>
                  </div>
                  {AUDIT_LOG_TYPES.map((type) => {
                    const category = auditCategorySettings[type];
                    return (
                      <div key={type} className="grid grid-cols-[minmax(0,1fr)_auto_8rem] items-center gap-4 px-4 py-3">
                        <div className="min-w-0">
                          <Label className="text-sm">{t(auditCategoryLabelKey[type])}</Label>
                          <p className="text-xs text-muted-foreground mt-0.5">
                            {t(`settings.logging.categoryHints.${type}`)}
                          </p>
                        </div>
                        <Switch
                          checked={category.enabled}
                          disabled={!auditLoggingEnabled}
                          onCheckedChange={(enabled) => updateAuditCategory(type, { enabled })}
                          aria-label={t('settings.logging.categoryToggle', { category: t(auditCategoryLabelKey[type]) })}
                        />
                        <div className="relative">
                          <Input
                            type="number"
                            min={0}
                            max={100}
                            step={1}
                            value={Math.round(category.sample_rate * 100)}
                            disabled={!auditLoggingEnabled || !category.enabled}
                            onChange={(event) => {
                              const value = Math.min(100, Math.max(0, Number(event.target.value) || 0));
                              updateAuditCategory(type, { sample_rate: value / 100 });
                            }}
                            aria-label={t('settings.logging.sampleRateFor', { category: t(auditCategoryLabelKey[type]) })}
                          />
                          <span className="absolute right-3 top-1/2 -translate-y-1/2 text-xs text-muted-foreground">%</span>
                        </div>
                      </div>
                    );
                  })}
                </div>
                <div className="mt-3 flex items-center gap-2 text-xs text-muted-foreground">
                  <SaveIndicator state={auditCategorySettingsSave.state} error={auditCategorySettingsSave.error} />
                  <span>{t('settings.logging.sampleHint')}</span>
                </div>
                <Separator className="my-5" />
                <div>
                  <h3 className="text-sm font-medium">{t('settings.logging.detailTitle')}</h3>
                  <p className="text-xs text-muted-foreground mt-1">{t('settings.logging.detailHint')}</p>
                  <div className="mt-3 grid gap-3 sm:grid-cols-2">
                    <div className="flex items-center justify-between rounded-md border px-4 py-3">
                      <div className="min-w-0 pr-4">
                        <Label className="text-sm">{t('settings.logging.gatewayRequestDetails')}</Label>
                        <p className="text-xs text-muted-foreground mt-0.5">{t('settings.logging.gatewayRequestDetailsHint')}</p>
                      </div>
                      <div className="flex items-center gap-2 shrink-0">
                        <SaveIndicator state={captureRequestBodiesSave.state} error={captureRequestBodiesSave.error} />
                        <Switch checked={captureRequestBodies} onCheckedChange={setCaptureRequestBodies} aria-label={t('settings.logging.gatewayRequestDetails')} />
                      </div>
                    </div>
                    <div className="flex items-center justify-between rounded-md border px-4 py-3">
                      <div className="min-w-0 pr-4">
                        <Label className="text-sm">{t('settings.logging.gatewayResponseDetails')}</Label>
                        <p className="text-xs text-muted-foreground mt-0.5">{t('settings.logging.gatewayResponseDetailsHint')}</p>
                      </div>
                      <div className="flex items-center gap-2 shrink-0">
                        <SaveIndicator state={captureResponseBodiesSave.state} error={captureResponseBodiesSave.error} />
                        <Switch checked={captureResponseBodies} onCheckedChange={setCaptureResponseBodies} aria-label={t('settings.logging.gatewayResponseDetails')} />
                      </div>
                    </div>
                    <div className="flex items-center justify-between rounded-md border px-4 py-3">
                      <div className="min-w-0 pr-4">
                        <Label className="text-sm">{t('settings.logging.mcpArgumentsDetails')}</Label>
                        <p className="text-xs text-muted-foreground mt-0.5">{t('settings.logging.mcpArgumentsDetailsHint')}</p>
                      </div>
                      <div className="flex items-center gap-2 shrink-0">
                        <SaveIndicator state={captureToolArgumentsSave.state} error={captureToolArgumentsSave.error} />
                        <Switch checked={captureToolArguments} onCheckedChange={setCaptureToolArguments} aria-label={t('settings.logging.mcpArgumentsDetails')} />
                      </div>
                    </div>
                    <div className="flex items-center justify-between rounded-md border px-4 py-3">
                      <div className="min-w-0 pr-4">
                        <Label className="text-sm">{t('settings.logging.mcpResultDetails')}</Label>
                        <p className="text-xs text-muted-foreground mt-0.5">{t('settings.logging.mcpResultDetailsHint')}</p>
                      </div>
                      <div className="flex items-center gap-2 shrink-0">
                        <SaveIndicator state={captureToolResultsSave.state} error={captureToolResultsSave.error} />
                        <Switch checked={captureToolResults} onCheckedChange={setCaptureToolResults} aria-label={t('settings.logging.mcpResultDetails')} />
                      </div>
                    </div>
                  </div>
                </div>
              </CardContent>
            </Card>

            {/* ClickHouse status — read-only */}
            <Card>
              <CardHeader>
                <CardTitle className="text-base">{t('settingsPage.auditTitle')}</CardTitle>
              </CardHeader>
              <CardContent>
                {loading ? (
                  <p className="text-sm text-muted-foreground">{t('common.loading')}</p>
                ) : (
                  <div className="space-y-4">
                    <div className="flex items-center justify-between">
                      <div>
                        <Label className="text-sm">{t('settingsPage.clickhouse')}</Label>
                        <p className="text-xs text-muted-foreground mt-0.5">
                          {auditConfig?.clickhouse_url || '—'}
                        </p>
                      </div>
                      <Badge variant={auditConfig?.connected ? 'default' : 'destructive'}>
                        {auditConfig?.connected ? t('settingsPage.connected') : t('dashboard.unreachable')}
                      </Badge>
                    </div>
                    <Separator />
                    <div className="flex items-center justify-between">
                      <div>
                        <Label className="text-sm">{t('settingsPage.logForwarding')}</Label>
                        <p className="text-xs text-muted-foreground mt-0.5">
                          {t('settingsPage.logForwardingHint')}
                        </p>
                      </div>
                      <a href="/logs/forwarders" className="text-sm text-primary hover:underline">
                        {t('settingsPage.manage')}
                      </a>
                    </div>
                  </div>
                )}
              </CardContent>
            </Card>

            {/* Retention */}
            <Card>
              <CardHeader>
                <CardTitle className="text-base">{t('settings.retention.title')}</CardTitle>
                <p className="text-xs text-muted-foreground mt-1">
                  {t('settings.retention.intro')}
                </p>
              </CardHeader>
              <CardContent className="space-y-6">
                <div>
                  <Label className="text-xs uppercase tracking-wide text-muted-foreground mb-3 block">
                    {t('settings.retention.clickhouseGroup')}
                  </Label>
                  <div className="grid gap-6 sm:grid-cols-2 lg:grid-cols-3 max-w-3xl">
                    <NumberField
                      label={t('settings.retention.audit')}
                      hint={t('settings.retention.auditHint')}
                      value={auditRetention}
                      onChange={setAuditRetention}
                      min={1}
                      max={3650}
                      indicator={<SaveIndicator state={auditRetentionSave.state} error={auditRetentionSave.error} />}
                    />
                    <NumberField
                      label={t('settings.retention.gateway')}
                      hint={t('settings.retention.gatewayHint')}
                      value={gatewayRetention}
                      onChange={setGatewayRetention}
                      min={1}
                      max={3650}
                      indicator={<SaveIndicator state={gatewayRetentionSave.state} error={gatewayRetentionSave.error} />}
                    />
                    <NumberField
                      label={t('settings.retention.mcp')}
                      hint={t('settings.retention.mcpHint')}
                      value={mcpRetention}
                      onChange={setMcpRetention}
                      min={1}
                      max={3650}
                      indicator={<SaveIndicator state={mcpRetentionSave.state} error={mcpRetentionSave.error} />}
                    />
                    <NumberField
                      label={t('settings.retention.access')}
                      hint={t('settings.retention.accessHint')}
                      value={accessRetention}
                      onChange={setAccessRetention}
                      min={1}
                      max={3650}
                      indicator={<SaveIndicator state={accessRetentionSave.state} error={accessRetentionSave.error} />}
                    />
                    <NumberField
                      label={t('settings.retention.app')}
                      hint={t('settings.retention.appHint')}
                      value={appRetention}
                      onChange={setAppRetention}
                      min={1}
                      max={3650}
                      indicator={<SaveIndicator state={appRetentionSave.state} error={appRetentionSave.error} />}
                    />
                    <NumberField
                      label={t('settings.retention.body')}
                      hint={t('settings.retention.bodyHint')}
                      value={bodyRetention}
                      onChange={setBodyRetention}
                      min={1}
                      max={3650}
                      indicator={<SaveIndicator state={bodyRetentionSave.state} error={bodyRetentionSave.error} />}
                    />
                    <NumberField
                      label={t('settings.retention.bodyS3Lifecycle')}
                      hint={t('settings.retention.bodyS3LifecycleHint')}
                      value={bodyS3Lifecycle}
                      onChange={setBodyS3Lifecycle}
                      min={1}
                      max={3650}
                      indicator={<SaveIndicator state={bodyS3LifecycleSave.state} error={bodyS3LifecycleSave.error} />}
                    />
                  </div>
                </div>
              </CardContent>
            </Card>
          </div>
        </TabsContent>

        {/* ---------------------------------------------------------------- */}
        {/* Performance Tuning Tab                                           */}
        {/* ---------------------------------------------------------------- */}
        <TabsContent value="perf">
          <div className="space-y-6">
            <Card>
              <CardHeader>
                <CardTitle className="text-base">{t('settings.perf')}</CardTitle>
                <p className="text-xs text-muted-foreground mt-1">
                  {t('settingsPage.perfHint')}
                </p>
              </CardHeader>
              <CardContent>
                <div className="grid gap-6 sm:grid-cols-2 max-w-2xl">
                  <NumberField label={t('settingsPage.perfHttpClient')} value={perfHttpClientSecs} onChange={setPerfHttpClientSecs} min={1} max={300} hint={t('settingsPage.perfHttpClientHint')}
                    indicator={<SaveIndicator state={perfHttpClientSave.state} error={perfHttpClientSave.error} />} />
                  <NumberField label={t('settingsPage.perfMcpPool')} value={perfMcpPoolSecs} onChange={setPerfMcpPoolSecs} min={1} max={300} hint={t('settingsPage.perfMcpPoolHint')}
                    indicator={<SaveIndicator state={perfMcpPoolSave.state} error={perfMcpPoolSave.error} />} />
                  <NumberField label={t('settingsPage.perfConsoleRequest')} value={perfConsoleRequestSecs} onChange={setPerfConsoleRequestSecs} min={1} max={300} hint={t('settingsPage.perfConsoleRequestHint')}
                    indicator={<SaveIndicator state={perfConsoleRequestSave.state} error={perfConsoleRequestSave.error} />} />
                  <NumberField label={t('settingsPage.perfWsIo')} value={perfDashboardWsIoSecs} onChange={setPerfDashboardWsIoSecs} min={1} max={60} hint={t('settingsPage.perfWsIoHint')}
                    indicator={<SaveIndicator state={perfDashboardWsIoSave.state} error={perfDashboardWsIoSave.error} />} />
                  <NumberField label={t('settingsPage.perfWsTick')} value={perfDashboardWsTickSecs} onChange={setPerfDashboardWsTickSecs} min={1} max={60} hint={t('settingsPage.perfWsTickHint')}
                    indicator={<SaveIndicator state={perfDashboardWsTickSave.state} error={perfDashboardWsTickSave.error} />} />
                  <NumberField label={t('settingsPage.perfWsMax')} value={perfDashboardWsMaxPerUser} onChange={setPerfDashboardWsMaxPerUser} min={1} max={50} hint={t('settingsPage.perfWsMaxHint')}
                    indicator={<SaveIndicator state={perfDashboardWsMaxPerUserSave.state} error={perfDashboardWsMaxPerUserSave.error} />} />
                </div>
              </CardContent>
            </Card>
          </div>
        </TabsContent>
      </Tabs>

    </div>
  );
}

/* ---------- Platform pricing card ---------- */

// Pricing comes from the backend as a `Decimal(18,10)` string —
// routing it through JS `Number` clips at ~15 significant digits
// and silently mis-displays prices like `0.00000012345` once they
// scale up to per-million. Stay in decimal.js end-to-end on this
// form to match the rest of the cost surface.
function toPerMillion(p: {
  input_price_per_token: string;
  output_price_per_token: string;
  currency: string;
}) {
  return {
    inputPerM: new Decimal(p.input_price_per_token).mul(1_000_000).toString(),
    outputPerM: new Decimal(p.output_price_per_token).mul(1_000_000).toString(),
    currency: p.currency,
  };
}

// The baseline `$/token` that Models use as `cost = baseline × weight × tokens`.
// Self-contained: own fetch, own autosave. Lives under the gateway tab
// because costs are an AI-Gateway concern.
function PlatformPricingCard() {
  const { t } = useTranslation();
  const queryClient = useQueryClient();
  const pricingQuery = useQuery({
    queryKey: ['admin', 'platform-pricing'],
    queryFn: ({ signal }) =>
      api<{
        input_price_per_token: string;
        output_price_per_token: string;
        currency: string;
      }>('/api/admin/platform-pricing', { signal }),
    select: toPerMillion,
  });
  const error = pricingQuery.error?.message ?? '';
  // Edit in $/1M tokens because 0.0000025 is unreadable — multiply
  // by 1e6 on load and divide by 1e6 on save.
  const [inputPerM, setInputPerM] = useState('');
  const [outputPerM, setOutputPerM] = useState('');
  const [currency, setCurrency] = useState('USD');

  // The form is a draft of the server's pricing, seeded once: from the
  // first response this card fetched itself — never from a cached copy
  // that could predate another admin's save — and never again after, so
  // no refetch lands under the cursor mid-edit.
  const [seeded, setSeeded] = useState(false);
  if (!seeded && pricingQuery.isFetchedAfterMount) {
    setSeeded(true);
    if (pricingQuery.data) {
      setInputPerM(pricingQuery.data.inputPerM);
      setOutputPerM(pricingQuery.data.outputPerM);
      setCurrency(pricingQuery.data.currency);
    }
  }
  const loading = !seeded;

  // Endpoint takes the full payload, so each field's autosave PATCHes
  // the whole thing using the latest state. Per-field SaveIndicator
  // gives the user the same inline-feedback as the rest of the page.
  const persistAll = useCallback(async () => {
    // Decimal.js round-trips the user input as a string so the payload
    // matches what the backend's `Decimal(18,10)` column will store
    // byte-for-byte. The previous `Number(x) / 1_000_000` path silently
    // rebased small per-million inputs (`0.123`) into precision-lossy
    // f64 land before reaching the wire.
    let inputDec: Decimal;
    let outputDec: Decimal;
    try {
      inputDec = new Decimal(inputPerM);
      outputDec = new Decimal(outputPerM);
    } catch {
      throw new Error(t('settingsPage.platformPricing.invalid'));
    }
    if (
      !inputDec.isFinite() ||
      !outputDec.isFinite() ||
      inputDec.isNegative() ||
      outputDec.isNegative()
    ) {
      throw new Error(t('settingsPage.platformPricing.invalid'));
    }
    await apiPatch('/api/admin/platform-pricing', {
      input_price_per_token: inputDec.div(1_000_000).toString(),
      output_price_per_token: outputDec.div(1_000_000).toString(),
      currency,
    });
    // The Models page's cost preview reads this entry. Refetch it while the
    // card still has it on screen, so it is current when that page mounts;
    // the form was seeded once and ignores the refetch.
    void queryClient.invalidateQueries({ queryKey: ['admin', 'platform-pricing'] });
  }, [inputPerM, outputPerM, currency, queryClient, t]);

  const isLoaded = !loading;
  const inputSave = useFieldAutosave({ value: inputPerM, isLoaded, persist: persistAll });
  const outputSave = useFieldAutosave({ value: outputPerM, isLoaded, persist: persistAll });
  const currencySave = useFieldAutosave({ value: currency, isLoaded, persist: persistAll, debounceMs: 0 });

  return (
    <Card>
      <CardHeader>
        <CardTitle className="text-base">
          {t('settingsPage.platformPricing.title')}
        </CardTitle>
      </CardHeader>
      <CardContent className="space-y-4">
        <p className="text-sm text-muted-foreground">
          {t('settingsPage.platformPricing.hint')}
        </p>
        {error && (
          <Alert variant="destructive">
            <AlertCircle className="h-4 w-4" />
            <AlertDescription>{error}</AlertDescription>
          </Alert>
        )}
        {loading ? (
          <p className="text-xs italic text-muted-foreground">{t('common.loading')}</p>
        ) : (
          <div className="grid gap-4 sm:grid-cols-3 max-w-2xl">
            <div className="space-y-1.5">
              <div className="flex items-center justify-between gap-2">
                <Label htmlFor="pp_input">
                  {t('settingsPage.platformPricing.inputPerM')}
                </Label>
                <SaveIndicator state={inputSave.state} error={inputSave.error} />
              </div>
              <Input
                id="pp_input"
                value={inputPerM}
                onChange={(e) => setInputPerM(e.target.value)}
                inputMode="decimal"
                placeholder="2.0"
              />
            </div>
            <div className="space-y-1.5">
              <div className="flex items-center justify-between gap-2">
                <Label htmlFor="pp_output">
                  {t('settingsPage.platformPricing.outputPerM')}
                </Label>
                <SaveIndicator state={outputSave.state} error={outputSave.error} />
              </div>
              <Input
                id="pp_output"
                value={outputPerM}
                onChange={(e) => setOutputPerM(e.target.value)}
                inputMode="decimal"
                placeholder="8.0"
              />
            </div>
            <div className="space-y-1.5">
              <div className="flex items-center justify-between gap-2">
                <Label htmlFor="pp_currency">
                  {t('settingsPage.platformPricing.currency')}
                </Label>
                <SaveIndicator state={currencySave.state} error={currencySave.error} />
              </div>
              <Input
                id="pp_currency"
                value={currency}
                onChange={(e) => setCurrency(e.target.value.toUpperCase())}
                maxLength={3}
              />
            </div>
          </div>
        )}
      </CardContent>
    </Card>
  );
}
