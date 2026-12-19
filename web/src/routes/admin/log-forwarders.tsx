import { useState } from 'react';
import { useTranslation } from 'react-i18next';
import { useQuery, useQueryClient } from '@tanstack/react-query';
import { Card, CardContent } from '@/components/ui/card';
import { Button } from '@/components/ui/button';
import { Badge } from '@/components/ui/badge';
import { Input } from '@/components/ui/input';
import { Label } from '@/components/ui/label';
import { Sheet, SheetContent, SheetHeader, SheetTitle, SheetDescription } from '@/components/ui/sheet';
import { ConfirmDialog } from '@/components/confirm-dialog';
import { DataTablePagination } from '@/components/data-table-pagination';
import { PageHeader } from '@/components/layout/page-header';
import { useClientPagination } from '@/hooks/use-client-pagination';
import { Checkbox } from '@/components/ui/checkbox';
import { RadioGroup, RadioGroupItem } from '@/components/ui/radio-group';
import { Select, SelectContent, SelectItem, SelectTrigger, SelectValue } from '@/components/ui/select';
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
  DialogTrigger,
} from '@/components/ui/dialog';
import { Table, TableBody, TableCell, TableHead, TableHeader, TableRow } from '@/components/ui/table';
import {
  Plus,
  Pause,
  Play,
  Trash2,
  TestTube,
  RotateCcw,
  ChevronRight,
  Send,
  AlertCircle,
  Pencil,
  Inbox,
} from 'lucide-react';
import { HeaderEditor } from '@/components/header-editor';
import { api, apiPost, apiPatch, apiDelete, hasPermission } from '@/lib/api';
import { toast } from 'sonner';
import { Skeleton } from '@/components/ui/skeleton';
import { Alert, AlertDescription, AlertAction } from '@/components/ui/alert';
import { OutboxBacklogDialog } from './outbox-backlog-dialog';

interface LogForwarder {
  id: string;
  name: string;
  forwarder_type: string;
  // Backend wire shape is `serde_json::Value` — most adapters are
  // flat string→string, but the webhook adapter nests an object
  // under `custom_headers`. Type as `unknown` per key so callers
  // are forced to be explicit about the shape they expect.
  config: Record<string, unknown>;
  log_types: string[];
  enabled: boolean;
  sent_count: number;
  error_count: number;
  last_sent_at: string | null;
  last_error: string | null;
  created_at: string;
  updated_at: string;
}

interface TestResult {
  success: boolean;
  message: string;
}

const FORWARDER_TYPES = [
  { value: 'syslog', label: 'Syslog' },
  { value: 'kafka', label: 'Kafka (REST Proxy)' },
  { value: 'webhook', label: 'Webhook (HTTP)' },
];

function typeLabel(type_: string): string {
  if (type_ === 'udp_syslog') return 'Syslog (UDP)';
  if (type_ === 'tcp_syslog') return 'Syslog (TCP)';
  return FORWARDER_TYPES.find((t) => t.value === type_)?.label ?? type_;
}

function formatNumber(n: number): string {
  return n.toLocaleString();
}

function formatTime(ts: string | null): string {
  if (!ts) return '—';
  return new Date(ts).toLocaleString();
}

function targetName(f: LogForwarder) {
  const target = String(f.config.url ?? f.config.broker_url ?? f.config.address ?? '');
  if (!target) return '—';
  try {
    return new URL(target.includes('://') ? target : 'tcp://' + target).host || '••••';
  } catch {
    return '••••';
  }
}

function deliveryRate(f: LogForwarder) {
  const n = f.sent_count + f.error_count;
  return n ? ((100 * f.sent_count) / n).toFixed(2) + '%' : '—';
}

const NO_BACKLOG_COUNTS: Record<string, number> = {};

function countsByForwarder(rows: Array<{ forwarder_id: string; count: number }>) {
  const map: Record<string, number> = {};
  for (const r of rows) map[r.forwarder_id] = r.count;
  return map;
}

export function LogForwardersPage() {
  const { t } = useTranslation();
  const queryClient = useQueryClient();
  const forwardersQuery = useQuery({
    queryKey: ['admin', 'log-forwarders'],
    refetchInterval: 10000,
    queryFn: ({ signal }) => api<LogForwarder[]>('/api/admin/log-forwarders', { signal }),
  });
  const forwarders = forwardersQuery.data ?? [];
  const loading = forwardersQuery.isPending;
  const pager = useClientPagination(forwarders, 20);
  const invalidateForwarders = () => queryClient.invalidateQueries({ queryKey: ['admin', 'log-forwarders'] });

  // One dismissable banner for load and action failures alike. Each load
  // outcome writes to it once: a failure shows its message, a success
  // clears whatever the banner held.
  const [error, setError] = useState('');
  const loadOutcomeAt = Math.max(forwardersQuery.dataUpdatedAt, forwardersQuery.errorUpdatedAt);
  const [seenLoadOutcomeAt, setSeenLoadOutcomeAt] = useState(0);
  if (loadOutcomeAt !== seenLoadOutcomeAt) {
    setSeenLoadOutcomeAt(loadOutcomeAt);
    setError(forwardersQuery.error?.message ?? '');
  }
  const [dialogOpen, setDialogOpen] = useState(false);
  const [selectedId, setSelectedId] = useState<string | null>(null);
  const selected = forwarders.find((f) => f.id === selectedId);
  const [scopeStep, setScopeStep] = useState(false);
  const [testing, setTesting] = useState<string | null>(null);
  const [testResult, setTestResult] = useState<TestResult | null>(null);

  // Form state
  const [formName, setFormName] = useState('');
  const [formType, setFormType] = useState('syslog');
  const [formSyslogProto, setFormSyslogProto] = useState<'udp' | 'tcp'>('udp');
  const [formAddress, setFormAddress] = useState('');
  const [formFacility, setFormFacility] = useState('16');
  const [formBrokerUrl, setFormBrokerUrl] = useState('');
  const [formTopic, setFormTopic] = useState('');
  const [formWebhookUrl, setFormWebhookUrl] = useState('');
  const [formHeaders, setFormHeaders] = useState<[string, string][]>([]);
  const [formSigningSecret, setFormSigningSecret] = useState('');
  const [formLogTypes, setFormLogTypes] = useState<Set<string>>(
    new Set(['access', 'app', 'audit', 'gateway', 'mcp']),
  );
  const [creating, setCreating] = useState(false);

  // Edit state
  const [editDialogOpen, setEditDialogOpen] = useState(false);
  const [editForwarder, setEditForwarder] = useState<LogForwarder | null>(null);
  const [editName, setEditName] = useState('');
  const [editAddress, setEditAddress] = useState('');
  const [editFacility, setEditFacility] = useState('16');
  const [editBrokerUrl, setEditBrokerUrl] = useState('');
  const [editTopic, setEditTopic] = useState('');
  const [editWebhookUrl, setEditWebhookUrl] = useState('');
  const [editHeaders, setEditHeaders] = useState<[string, string][]>([]);
  const [editSigningSecret, setEditSigningSecret] = useState('');
  const [editLogTypes, setEditLogTypes] = useState<Set<string>>(new Set());
  const [saving, setSaving] = useState(false);

  // Delete confirmation state
  const [deleteDialogOpen, setDeleteDialogOpen] = useState(false);
  const [deleteTargetId, setDeleteTargetId] = useState<string | null>(null);

  // Per-forwarder outbox backlog counts + the drawer triaging one of them.
  // The counts poll on the same cadence as the drain worker so the
  // operator watching a stuck destination sees it drain down live.
  // Non-critical — the column stays blank if the endpoint hiccups.
  const backlogCountsQuery = useQuery({
    queryKey: ['admin', 'webhook-outbox', 'counts'],
    queryFn: ({ signal }) =>
      api<Array<{ forwarder_id: string; count: number }>>('/api/admin/webhook-outbox/counts', {
        signal,
      }),
    select: countsByForwarder,
    refetchInterval: 10_000,
  });
  const backlogCounts = backlogCountsQuery.data ?? NO_BACKLOG_COUNTS;
  const [backlogForwarderId, setBacklogForwarderId] = useState<string | null>(null);

  const resetForm = () => {
    setScopeStep(false);
    setFormName('');
    setFormType('syslog');
    setFormSyslogProto('udp');
    setFormAddress('');
    setFormFacility('16');
    setFormBrokerUrl('');
    setFormTopic('');
    setFormWebhookUrl('');
    setFormHeaders([]);
    setFormSigningSecret('');
    setFormLogTypes(new Set(['access', 'app', 'audit', 'gateway', 'mcp']));
  };

  const buildConfig = (): Record<string, string> => {
    switch (formType) {
      case 'syslog':
        return { address: formAddress, facility: formFacility };
      case 'kafka':
        return { broker_url: formBrokerUrl, topic: formTopic };
      case 'webhook': {
        const cfg: Record<string, string> = { url: formWebhookUrl };
        const hdrs: Record<string, string> = {};
        for (const [k, v] of formHeaders) {
          if (k.trim() && v.trim()) hdrs[k.trim()] = v.trim();
        }
        if (Object.keys(hdrs).length > 0) cfg.custom_headers = JSON.stringify(hdrs);
        if (formSigningSecret.trim()) cfg.signing_secret = formSigningSecret.trim();
        return cfg;
      }
      default:
        return {};
    }
  };

  const handleCreate = async () => {
    setCreating(true);
    try {
      await apiPost('/api/admin/log-forwarders', {
        name: formName,
        forwarder_type: formType === 'syslog' ? `${formSyslogProto}_syslog` : formType,
        config: buildConfig(),
        log_types: Array.from(formLogTypes),
      });
      setDialogOpen(false);
      resetForm();
      void invalidateForwarders();
      toast.success(t('logForwarders.toast.created'));
    } catch (err) {
      setError(err instanceof Error ? err.message : t('common.error'));
    } finally {
      setCreating(false);
    }
  };

  const handleToggle = async (id: string, currentlyEnabled: boolean) => {
    try {
      // Server now takes explicit `enabled` (was `NOT enabled` before).
      // Idempotent: a retry of the same request produces the same
      // final state. We compute the desired state client-side.
      await apiPost(`/api/admin/log-forwarders/${id}/toggle`, {
        enabled: !currentlyEnabled,
      });
      void invalidateForwarders();
      toast.success(t('logForwarders.toast.toggled'));
    } catch (err) {
      setError(err instanceof Error ? err.message : t('common.error'));
    }
  };

  const handleDelete = async (id: string) => {
    try {
      await apiDelete(`/api/admin/log-forwarders/${id}`);
      setDeleteDialogOpen(false);
      setDeleteTargetId(null);
      void invalidateForwarders();
    } catch (err) {
      setError(err instanceof Error ? err.message : t('common.error'));
    }
  };

  const handleTest = async (id: string) => {
    setTesting(id);
    setTestResult(null);
    try {
      const result = await apiPost<TestResult>(`/api/admin/log-forwarders/${id}/test`, {});
      setTestResult(result);
    } catch {
      setTestResult({ success: false, message: 'Request failed' });
    } finally {
      setTesting(null);
    }
  };

  const handleResetStats = async (id: string) => {
    try {
      await apiPost(`/api/admin/log-forwarders/${id}/reset-stats`, {});
      void invalidateForwarders();
      toast.success(t('logForwarders.toast.statsReset'));
    } catch (err) {
      setError(err instanceof Error ? err.message : t('common.error'));
    }
  };

  // `config` is typed as Record<string, unknown> because the wire is
  // serde_json::Value — cfgStr lifts a flat scalar back out for the
  // adapters that store strings, falling back to '' so the input
  // controls stay controlled. The webhook adapter's nested
  // custom_headers object is handled separately below.
  const cfgStr = (cfg: Record<string, unknown>, key: string): string =>
    typeof cfg[key] === 'string' ? (cfg[key] as string) : '';

  const openEditDialog = (f: LogForwarder) => {
    setScopeStep(false);
    setEditForwarder(f);
    setEditName(f.name);
    setEditAddress(cfgStr(f.config, 'address'));
    setEditFacility(cfgStr(f.config, 'facility') || '16');
    setEditBrokerUrl(cfgStr(f.config, 'broker_url'));
    setEditTopic(cfgStr(f.config, 'topic'));
    setEditWebhookUrl(cfgStr(f.config, 'url'));
    const rawHeaders = f.config.custom_headers;
    if (rawHeaders) {
      try {
        const parsed = typeof rawHeaders === 'string' ? JSON.parse(rawHeaders) : rawHeaders;
        const entries = Object.entries(parsed as Record<string, string>).map(
          ([k, v]) => [k, v] as [string, string],
        );
        setEditHeaders(entries);
      } catch {
        const auth = cfgStr(f.config, 'auth_header');
        setEditHeaders(auth ? [['Authorization', auth]] : []);
      }
    } else {
      const auth = cfgStr(f.config, 'auth_header');
      setEditHeaders(auth ? [['Authorization', auth]] : []);
    }
    // Signing secret is returned by the API as-is (same privilege
    // bar as config read elsewhere). Showing it masked in a password
    // field lets the operator replace without losing the existing one.
    setEditSigningSecret(cfgStr(f.config, 'signing_secret'));
    setEditLogTypes(new Set(f.log_types || ['audit']));
    setEditDialogOpen(true);
  };

  const buildEditConfig = (): Record<string, string> => {
    if (!editForwarder) return {};
    switch (editForwarder.forwarder_type) {
      case 'udp_syslog':
      case 'tcp_syslog':
        return { address: editAddress, facility: editFacility };
      case 'kafka':
        return { broker_url: editBrokerUrl, topic: editTopic };
      case 'webhook': {
        const cfg: Record<string, string> = { url: editWebhookUrl };
        const hdrs: Record<string, string> = {};
        for (const [k, v] of editHeaders) {
          if (k.trim() && v.trim()) hdrs[k.trim()] = v.trim();
        }
        if (Object.keys(hdrs).length > 0) cfg.custom_headers = JSON.stringify(hdrs);
        if (editSigningSecret.trim()) cfg.signing_secret = editSigningSecret.trim();
        return cfg;
      }
      default:
        return {};
    }
  };

  const handleEdit = async () => {
    if (!editForwarder) return;
    setSaving(true);
    try {
      await apiPatch(`/api/admin/log-forwarders/${editForwarder.id}`, {
        name: editName,
        config: buildEditConfig(),
        log_types: Array.from(editLogTypes),
      });
      setEditDialogOpen(false);
      setEditForwarder(null);
      void invalidateForwarders();
      toast.success(t('logForwarders.toast.updated'));
    } catch (err) {
      setError(err instanceof Error ? err.message : t('common.error'));
    } finally {
      setSaving(false);
    }
  };

  return (
    <div className="flex flex-col gap-4 sm:px-2 sm:pt-1">
      <PageHeader
        title={t('logForwarders.title')}
        description={t('logForwarders.subtitle')}
        actions={
          <Dialog open={dialogOpen} onOpenChange={setDialogOpen}>
            <DialogTrigger asChild>
              <Button
                onClick={() => {
                  resetForm();
                  setDialogOpen(true);
                }}
                disabled={!hasPermission('log_forwarders:write')}
              >
                <Plus className="h-4 w-4" />
                {t('logForwarders.addForwarder')}
              </Button>
            </DialogTrigger>
            <DialogContent className="max-w-md max-h-[90vh] overflow-y-auto">
              <DialogHeader>
                <DialogTitle>{t('logForwarders.addForwarder')}</DialogTitle>
                <DialogDescription>{t('logForwarders.dialogDescription')}</DialogDescription>
              </DialogHeader>
              <div className="flex items-center gap-3 text-xs">
                <span className={scopeStep ? 'text-muted-foreground' : 'font-semibold'}>
                  1 · {t('logForwarders.destination')}
                </span>
                <ChevronRight size={14} />
                <span className={scopeStep ? 'font-semibold' : 'text-muted-foreground'}>
                  2 · {t('logForwarders.logTypes')}
                </span>
              </div>
              <div className="space-y-4">
                {!scopeStep ? (
                  <>
                    <div>
                      <Label>{t('common.name')}</Label>
                      <Input
                        value={formName}
                        onChange={(e) => setFormName(e.target.value)}
                        placeholder="Production SIEM"
                      />
                    </div>
                    <div>
                      <Label>{t('logForwarders.type')}</Label>
                      <Select value={formType} onValueChange={(v) => setFormType(v ?? 'syslog')}>
                        <SelectTrigger className="mt-1">
                          <SelectValue />
                        </SelectTrigger>
                        <SelectContent>
                          {FORWARDER_TYPES.map((ft) => (
                            <SelectItem key={ft.value} value={ft.value}>
                              {ft.label}
                            </SelectItem>
                          ))}
                        </SelectContent>
                      </Select>
                    </div>

                    {formType === 'syslog' && (
                      <>
                        <div>
                          <Label>{t('logForwarders.transportProtocol')}</Label>
                          <RadioGroup
                            value={formSyslogProto}
                            onValueChange={(v) => setFormSyslogProto(v as 'udp' | 'tcp')}
                            className="flex gap-4 mt-1"
                          >
                            {(['udp', 'tcp'] as const).map((proto) => (
                              <label key={proto} className="flex items-center gap-1.5 text-sm cursor-pointer">
                                <RadioGroupItem value={proto} />
                                {proto.toUpperCase()}
                              </label>
                            ))}
                          </RadioGroup>
                        </div>
                        <div>
                          <Label>{t('logForwarders.address')}</Label>
                          <Input
                            value={formAddress}
                            onChange={(e) => setFormAddress(e.target.value)}
                            placeholder="127.0.0.1:514"
                          />
                        </div>
                        <div>
                          <Label>{t('logForwarders.facility')}</Label>
                          <Input
                            type="number"
                            value={formFacility}
                            onChange={(e) => setFormFacility(e.target.value)}
                            placeholder="16"
                          />
                        </div>
                      </>
                    )}

                    {formType === 'kafka' && (
                      <>
                        <div>
                          <Label>{t('logForwarders.brokerUrl')}</Label>
                          <Input
                            type="password"
                            autoComplete="new-password"
                            value={formBrokerUrl}
                            onChange={(e) => setFormBrokerUrl(e.target.value)}
                            placeholder="http://kafka-rest:8082"
                          />
                        </div>
                        <div>
                          <Label>{t('logForwarders.topic')}</Label>
                          <Input
                            value={formTopic}
                            onChange={(e) => setFormTopic(e.target.value)}
                            placeholder="audit-logs"
                          />
                        </div>
                      </>
                    )}

                    {formType === 'webhook' && (
                      <>
                        <div>
                          <Label>{t('logForwarders.webhookUrl')}</Label>
                          <Input
                            type="password"
                            autoComplete="new-password"
                            value={formWebhookUrl}
                            onChange={(e) => setFormWebhookUrl(e.target.value)}
                            placeholder="https://siem.example.com/ingest"
                          />
                        </div>
                        <div className="space-y-2">
                          <Label>{t('logForwarders.customHeaders')}</Label>
                          <HeaderEditor
                            maskValues
                            headers={formHeaders}
                            onChange={setFormHeaders}
                            keyPlaceholder={t('logForwarders.headerName')}
                            valuePlaceholder={t('logForwarders.headerValue')}
                          />
                        </div>
                        <div>
                          <Label>{t('logForwarders.signingSecret')}</Label>
                          <Input
                            type="password"
                            value={formSigningSecret}
                            onChange={(e) => setFormSigningSecret(e.target.value)}
                            placeholder={t('logForwarders.signingSecretPlaceholder')}
                            autoComplete="new-password"
                          />
                          <p className="text-xs text-muted-foreground mt-1">
                            {t('logForwarders.signingSecretHint')}
                          </p>
                        </div>
                      </>
                    )}
                  </>
                ) : (
                  <>
                    <div>
                      <Label>{t('logForwarders.logTypes')}</Label>
                      <div className="flex flex-wrap gap-3 mt-1">
                        {['access', 'app', 'audit', 'gateway', 'mcp'].map((lt) => (
                          <label key={lt} className="flex items-center gap-1.5 text-sm cursor-pointer">
                            <Checkbox
                              checked={formLogTypes.has(lt)}
                              onCheckedChange={() => {
                                const next = new Set(formLogTypes);
                                if (next.has(lt)) next.delete(lt);
                                else next.add(lt);
                                setFormLogTypes(next);
                              }}
                            />
                            {t(`unifiedLogs.${lt}`)}
                          </label>
                        ))}
                      </div>
                    </div>
                  </>
                )}
              </div>
              <DialogFooter>
                <Button
                  variant="outline"
                  onClick={() => (scopeStep ? setScopeStep(false) : setDialogOpen(false))}
                >
                  {scopeStep ? t('common.previous') : t('common.cancel')}
                </Button>
                {!scopeStep ? (
                  <Button
                    disabled={
                      !formName.trim() ||
                      !(formType === 'webhook'
                        ? formWebhookUrl.trim()
                        : formType === 'kafka'
                          ? formBrokerUrl.trim() && formTopic.trim()
                          : formAddress.trim())
                    }
                    onClick={() => setScopeStep(true)}
                  >
                    {t('common.next')}
                  </Button>
                ) : (
                  <Button disabled={creating || !formLogTypes.size} onClick={handleCreate}>
                    {creating ? t('common.loading') : t('common.create')}
                  </Button>
                )}
              </DialogFooter>
            </DialogContent>
          </Dialog>
        }
      />

      <div className="grid grid-cols-2 gap-3 lg:grid-cols-4">
        {(
          [
            [t('monitor.targets'), forwarders.length, 'text-violet-500'],
            [t('logForwarders.running'), forwarders.filter((f) => f.enabled).length, 'text-emerald-500'],
            [t('monitor.issues'), forwarders.reduce((n, f) => n + f.error_count, 0), 'text-rose-500'],
            [
              t('monitor.pending'),
              backlogCountsQuery.data ? forwarders.reduce((n, f) => n + (backlogCounts[f.id] ?? 0), 0) : null,
              'text-amber-500',
            ],
          ] as const
        ).map(([label, n, color]) => (
          <div key={label} className="rounded-xl border bg-card p-4">
            <p className="flex items-center gap-2 text-xs text-muted-foreground">
              <span className={`size-2 rounded-full bg-current ${color}`} />
              {label}
            </p>
            <div className="mt-2 text-2xl font-semibold tabular-nums">
              {loading || !forwardersQuery.data || n == null ? '—' : formatNumber(n)}
            </div>
          </div>
        ))}
      </div>

      {/* Error banner */}
      {error && (
        <Alert variant="destructive">
          <AlertCircle className="h-4 w-4" />
          <AlertDescription>{error}</AlertDescription>
          <AlertAction>
            <Button variant="ghost" size="sm" onClick={() => setError('')}>
              {t('common.done')}
            </Button>
          </AlertAction>
        </Alert>
      )}

      {/* Test result toast */}
      {testResult && (
        <Card
          className={
            testResult.success ? 'border-green-500/50 bg-green-500/5' : 'border-red-500/50 bg-red-500/5'
          }
        >
          <CardContent className="flex items-center gap-3 py-3">
            {testResult.success ? (
              <Send className="h-4 w-4 text-green-600" />
            ) : (
              <AlertCircle className="h-4 w-4 text-red-600" />
            )}
            <span className="text-sm">{testResult.message}</span>
            <Button variant="ghost" size="sm" className="ml-auto" onClick={() => setTestResult(null)}>
              {t('common.done')}
            </Button>
          </CardContent>
        </Card>
      )}

      <Card className="flex flex-col py-0 gap-0 overflow-hidden">
        <CardContent className="p-0 overflow-auto flex-1 [&>[data-slot=table-container]]:overflow-visible">
          {loading ? (
            <div className="space-y-3 p-4">
              {[...Array(3)].map((_, i) => (
                <div key={i} className="flex items-center gap-4">
                  <Skeleton className="h-4 w-28" />
                  <Skeleton className="h-5 w-16 rounded-full" />
                  <Skeleton className="h-4 w-36" />
                  <Skeleton className="h-4 w-12" />
                  <Skeleton className="h-4 w-12" />
                  <Skeleton className="h-5 w-14 rounded-full" />
                </div>
              ))}
            </div>
          ) : forwarders.length === 0 ? (
            <div className="flex min-h-48 flex-col items-center justify-center text-center">
              <Send className="h-10 w-10 text-muted-foreground mb-3" />
              <p className="text-sm text-muted-foreground">{t('logForwarders.noForwarders')}</p>
              <p className="mt-1 text-xs text-muted-foreground">{t('logForwarders.noForwardersHint')}</p>
            </div>
          ) : (
            <>
              <div className="divide-y md:hidden">
                {pager.paginated.map((f) => (
                  <button
                    key={f.id}
                    className="w-full p-4 space-y-2 text-left"
                    onClick={() => setSelectedId(f.id)}
                  >
                    <span className="flex items-center gap-2">
                      <strong className="truncate text-sm">{f.name}</strong>
                      <Badge variant="outline" className="ml-auto">
                        {typeLabel(f.forwarder_type)}
                      </Badge>
                    </span>
                    <span className="flex gap-3 text-xs text-muted-foreground">
                      <span className={f.enabled ? 'text-emerald-500' : ''}>
                        {f.enabled ? t('logForwarders.running') : t('logForwarders.paused')}
                      </span>
                      {t('monitor.success')} {deliveryRate(f)} <ChevronRight className="ml-auto size-4" />
                    </span>
                  </button>
                ))}
              </div>
              <div className="hidden md:block">
                <Table>
                  <TableHeader className="sticky top-0 z-10 bg-card [&_tr]:border-b shadow-[inset_0_-1px_0_var(--border)]">
                    <TableRow>
                      <TableHead>{t('common.name')}</TableHead>
                      <TableHead>{t('logForwarders.type')}</TableHead>
                      <TableHead>{t('logForwarders.destination')}</TableHead>
                      <TableHead>{t('common.status')}</TableHead>
                      <TableHead className="text-right">{t('monitor.success')}</TableHead>
                      <TableHead className="text-right">{t('logForwarders.backlog')}</TableHead>
                      <TableHead>{t('logForwarders.lastSent')}</TableHead>
                      <TableHead>{t('common.actions')}</TableHead>
                    </TableRow>
                  </TableHeader>
                  <TableBody>
                    {pager.paginated.map((f) => (
                      <TableRow key={f.id} className="cursor-pointer" onClick={() => setSelectedId(f.id)}>
                        <TableCell className="font-medium">{f.name}</TableCell>
                        <TableCell>
                          <Badge variant="outline">{typeLabel(f.forwarder_type)}</Badge>
                        </TableCell>
                        <TableCell className="font-mono text-xs text-muted-foreground max-w-48 truncate">
                          {targetName(f)}
                        </TableCell>
                        <TableCell>
                          <Badge
                            variant="secondary"
                            className={
                              f.enabled ? 'bg-emerald-500/10 text-emerald-600 dark:text-emerald-400' : ''
                            }
                          >
                            {f.enabled ? t('logForwarders.running') : t('logForwarders.paused')}
                          </Badge>
                        </TableCell>
                        <TableCell className="text-right tabular-nums">{deliveryRate(f)}</TableCell>
                        <TableCell className="text-right tabular-nums">
                          {f.forwarder_type !== 'webhook' || !backlogCountsQuery.data ? (
                            '—'
                          ) : (backlogCounts[f.id] ?? 0) > 0 ? (
                            <button
                              onClick={(e) => {
                                e.stopPropagation();
                                setBacklogForwarderId(f.id);
                              }}
                              className="rounded-md px-2 py-1 text-amber-600 bg-amber-500/10 dark:text-amber-400"
                            >
                              {formatNumber(backlogCounts[f.id])}
                            </button>
                          ) : (
                            '0'
                          )}
                        </TableCell>
                        <TableCell className="text-xs text-muted-foreground">
                          {formatTime(f.last_sent_at)}
                        </TableCell>
                        <TableCell>
                          <Button
                            size="icon-sm"
                            aria-label={t('monitor.details') + ' ' + f.name}
                            variant="ghost"
                          >
                            <ChevronRight />
                          </Button>
                        </TableCell>
                      </TableRow>
                    ))}
                  </TableBody>
                </Table>
              </div>
            </>
          )}
        </CardContent>
        <div
          data-slot="card-footer"
          className="border-t [&>div]:flex-wrap [&>div]:gap-2 [&>div>div]:flex-wrap [&>div>div]:gap-2 [&>div>div]:sm:gap-6"
        >
          <DataTablePagination
            total={pager.total}
            page={pager.page}
            pageSize={pager.pageSize}
            onPageChange={pager.setPage}
            onPageSizeChange={pager.setPageSize}
          />
        </div>
      </Card>

      {selected && (
        <Sheet
          open
          onOpenChange={(open) => {
            if (!open) setSelectedId(null);
          }}
        >
          <SheetContent className="w-full sm:max-w-md overflow-y-auto p-6 gap-5">
            <SheetHeader className="p-0 pr-5">
              <SheetTitle className="break-all">{selected.name}</SheetTitle>
              <SheetDescription>
                {typeLabel(selected.forwarder_type)} · {targetName(selected)}
              </SheetDescription>
            </SheetHeader>
            <div className="divide-y rounded-xl border px-4">
              {[
                [
                  t('common.status'),
                  selected.enabled ? t('logForwarders.running') : t('logForwarders.paused'),
                ],
                [t('monitor.success'), deliveryRate(selected)],
                [t('logForwarders.sent'), formatNumber(selected.sent_count)],
                [t('logForwarders.errors'), formatNumber(selected.error_count)],
                [t('logForwarders.lastSent'), formatTime(selected.last_sent_at)],
              ].map(([k, v]) => (
                <div key={k} className="flex justify-between gap-2 py-3 text-sm">
                  <span className="text-muted-foreground">{k}</span>
                  <strong className="font-medium tabular-nums">{v}</strong>
                </div>
              ))}
            </div>
            <div>
              <h3 className="mb-2 text-sm font-medium">{t('logForwarders.logTypes')}</h3>
              <div className="flex flex-wrap gap-1">
                {selected.log_types.map((lt) => (
                  <Badge variant="outline" key={lt}>
                    {t(`unifiedLogs.${lt}`)}
                  </Badge>
                ))}
              </div>
            </div>
            {selected.last_error && (
              <div className="rounded-xl bg-destructive/5 p-3 text-sm">
                <strong className="text-destructive">{t('monitor.latest')}</strong>
                <p className="mt-1 break-all text-xs">
                  {selected.last_error.replace(/https?:\/\/\S+/g, '••••')}
                </p>
              </div>
            )}
            {selected.forwarder_type === 'webhook' && (
              <Button
                variant="outline"
                onClick={() => {
                  setSelectedId(null);
                  setBacklogForwarderId(selected.id);
                }}
              >
                <Inbox />
                {t('logForwarders.viewBacklog')} ·{' '}
                {backlogCountsQuery.data ? (backlogCounts[selected.id] ?? 0) : '—'}
              </Button>
            )}
            {hasPermission('log_forwarders:write') && (
              <div className="grid grid-cols-2 gap-2">
                <Button
                  variant="outline"
                  onClick={() => {
                    setSelectedId(null);
                    openEditDialog(selected);
                  }}
                >
                  <Pencil />
                  {t('common.edit')}
                </Button>
                <Button
                  variant="outline"
                  onClick={() => {
                    setSelectedId(null);
                    void handleToggle(selected.id, selected.enabled);
                  }}
                >
                  {selected.enabled ? <Pause /> : <Play />}
                  {selected.enabled ? t('logForwarders.pause') : t('logForwarders.resume')}
                </Button>
                <Button
                  variant="outline"
                  disabled={!!testing}
                  onClick={() => {
                    setSelectedId(null);
                    void handleTest(selected.id);
                  }}
                >
                  <TestTube />
                  {t('logForwarders.test')}
                </Button>
                <Button
                  variant="outline"
                  onClick={() => {
                    setSelectedId(null);
                    void handleResetStats(selected.id);
                  }}
                >
                  <RotateCcw />
                  {t('logForwarders.resetStats')}
                </Button>
                <Button
                  className="col-span-2 text-destructive"
                  variant="ghost"
                  onClick={() => {
                    setSelectedId(null);
                    setDeleteTargetId(selected.id);
                    setDeleteDialogOpen(true);
                  }}
                >
                  <Trash2 />
                  {t('common.delete')}
                </Button>
              </div>
            )}
          </SheetContent>
        </Sheet>
      )}
      {/* Edit Dialog */}
      <Dialog open={editDialogOpen} onOpenChange={setEditDialogOpen}>
        <DialogContent className="max-w-md max-h-[90vh] overflow-y-auto">
          <DialogHeader>
            <DialogTitle>{t('logForwarders.editForwarder')}</DialogTitle>
            <DialogDescription>{t('logForwarders.editDescription')}</DialogDescription>
          </DialogHeader>
          <div className="flex items-center gap-3 text-xs">
            <span className={scopeStep ? 'text-muted-foreground' : 'font-semibold'}>
              1 · {t('logForwarders.destination')}
            </span>
            <ChevronRight size={14} />
            <span className={scopeStep ? 'font-semibold' : 'text-muted-foreground'}>
              2 · {t('logForwarders.logTypes')}
            </span>
          </div>
          <div className="space-y-4">
            {!scopeStep ? (
              <>
                <div>
                  <Label>{t('common.name')}</Label>
                  <Input value={editName} onChange={(e) => setEditName(e.target.value)} />
                </div>

                {editForwarder &&
                  (editForwarder.forwarder_type === 'udp_syslog' ||
                    editForwarder.forwarder_type === 'tcp_syslog') && (
                    <>
                      <div>
                        <Label>{t('logForwarders.transportProtocol')}</Label>
                        <p className="text-sm text-muted-foreground mt-1">
                          {editForwarder.forwarder_type === 'udp_syslog' ? 'UDP' : 'TCP'}
                        </p>
                      </div>
                      <div>
                        <Label>{t('logForwarders.address')}</Label>
                        <Input
                          value={editAddress}
                          onChange={(e) => setEditAddress(e.target.value)}
                          placeholder="127.0.0.1:514"
                        />
                      </div>
                      <div>
                        <Label>{t('logForwarders.facility')}</Label>
                        <Input
                          type="number"
                          value={editFacility}
                          onChange={(e) => setEditFacility(e.target.value)}
                        />
                      </div>
                    </>
                  )}

                {editForwarder?.forwarder_type === 'kafka' && (
                  <>
                    <div>
                      <Label>{t('logForwarders.brokerUrl')}</Label>
                      <Input
                        type="password"
                        autoComplete="new-password"
                        value={editBrokerUrl}
                        onChange={(e) => setEditBrokerUrl(e.target.value)}
                      />
                    </div>
                    <div>
                      <Label>{t('logForwarders.topic')}</Label>
                      <Input value={editTopic} onChange={(e) => setEditTopic(e.target.value)} />
                    </div>
                  </>
                )}

                {editForwarder?.forwarder_type === 'webhook' && (
                  <>
                    <div>
                      <Label>{t('logForwarders.webhookUrl')}</Label>
                      <Input
                        type="password"
                        autoComplete="new-password"
                        value={editWebhookUrl}
                        onChange={(e) => setEditWebhookUrl(e.target.value)}
                      />
                    </div>
                    <div className="space-y-2">
                      <Label>{t('logForwarders.customHeaders')}</Label>
                      <HeaderEditor
                        maskValues
                        headers={editHeaders}
                        onChange={setEditHeaders}
                        keyPlaceholder={t('logForwarders.headerName')}
                        valuePlaceholder={t('logForwarders.headerValue')}
                      />
                    </div>
                    <div>
                      <Label>{t('logForwarders.signingSecret')}</Label>
                      <Input
                        type="password"
                        value={editSigningSecret}
                        onChange={(e) => setEditSigningSecret(e.target.value)}
                        placeholder={t('logForwarders.signingSecretPlaceholder')}
                        autoComplete="new-password"
                      />
                      <p className="text-xs text-muted-foreground mt-1">
                        {t('logForwarders.signingSecretHint')}
                      </p>
                    </div>
                  </>
                )}
              </>
            ) : (
              <>
                <div>
                  <Label>{t('logForwarders.logTypes')}</Label>
                  <div className="flex flex-wrap gap-3 mt-1">
                    {['access', 'app', 'audit', 'gateway', 'mcp'].map((lt) => (
                      <label key={lt} className="flex items-center gap-1.5 text-sm cursor-pointer">
                        <Checkbox
                          checked={editLogTypes.has(lt)}
                          onCheckedChange={() => {
                            const next = new Set(editLogTypes);
                            if (next.has(lt)) next.delete(lt);
                            else next.add(lt);
                            setEditLogTypes(next);
                          }}
                        />
                        {t(`unifiedLogs.${lt}`)}
                      </label>
                    ))}
                  </div>
                </div>
              </>
            )}
          </div>
          <DialogFooter>
            <Button
              variant="outline"
              onClick={() => (scopeStep ? setScopeStep(false) : setEditDialogOpen(false))}
            >
              {scopeStep ? t('common.previous') : t('common.cancel')}
            </Button>
            {!scopeStep ? (
              <Button
                disabled={
                  !editName.trim() ||
                  !(editForwarder?.forwarder_type === 'webhook'
                    ? editWebhookUrl.trim()
                    : editForwarder?.forwarder_type === 'kafka'
                      ? editBrokerUrl.trim() && editTopic.trim()
                      : editAddress.trim())
                }
                onClick={() => setScopeStep(true)}
              >
                {t('common.next')}
              </Button>
            ) : (
              <Button disabled={saving || !editLogTypes.size} onClick={handleEdit}>
                {saving ? t('common.loading') : t('common.save')}
              </Button>
            )}
          </DialogFooter>
        </DialogContent>
      </Dialog>

      <ConfirmDialog
        open={deleteDialogOpen}
        onOpenChange={(open) => {
          setDeleteDialogOpen(open);
          if (!open) setDeleteTargetId(null);
        }}
        title={t('common.delete')}
        description={t('logForwarders.deleteConfirm')}
        variant="destructive"
        confirmLabel={t('common.delete')}
        onConfirm={() => {
          if (deleteTargetId) handleDelete(deleteTargetId);
        }}
      />

      <OutboxBacklogDialog
        forwarderId={backlogForwarderId}
        forwarderName={
          backlogForwarderId ? forwarders.find((x) => x.id === backlogForwarderId)?.name : undefined
        }
        onOpenChange={(open) => {
          if (!open) setBacklogForwarderId(null);
        }}
      />
    </div>
  );
}
