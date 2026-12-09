import { useState } from 'react';
import { useTranslation } from 'react-i18next';
import { useQuery } from '@tanstack/react-query';
import { Activity, AlertCircle, CheckCircle2, Loader2, Play, XCircle, Zap } from 'lucide-react';
import { api, apiPost, hasPermission } from '@/lib/api';
import { Alert, AlertDescription } from '@/components/ui/alert';
import { Badge } from '@/components/ui/badge';
import { Button } from '@/components/ui/button';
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
import { Tabs, TabsContent, TabsList, TabsTrigger } from '@/components/ui/tabs';
import { formatCoreMsg, type CoreMsg } from './core-msg';
import type { Provider } from './provider-types';

interface L1Stage {
  step: 'config' | 'dns' | 'tcp' | 'tls' | 'handshake';
  peer: 'proxy' | 'upstream';
}

interface L1Result {
  ok: boolean;
  segments: { stage: L1Stage; ms: number }[];
  total_ms: number;
  skipped?: { stage: L1Stage; reason: string }[];
  failed?: L1Stage | null;
  error?: CoreMsg | null;
}

interface L3Estimate {
  provider_id: string;
  provider_name: string;
  model: string;
  input_tokens: number;
  max_output_tokens?: number | null;
  estimated_max_cost_usd?: string | null;
  is_subscription: boolean;
}

interface L3Result {
  provider_id: string;
  provider_name: string;
  model: string;
  ok: boolean;
  connect_ms: number;
  ttft_ms?: number | null;
  total_ms: number;
  tokens_per_sec?: number | null;
  input_tokens?: number | null;
  output_tokens?: number | null;
  error?: string | null;
}

interface RemoteModelEntry {
  id: string;
}

function stageLabel(stage: L1Stage, t: (key: string) => string): string {
  const stepMap: Record<L1Stage['step'], string> = {
    config: t('providers.probe.stepConfig'),
    dns: t('providers.probe.stepDns'),
    tcp: t('providers.probe.stepTcp'),
    tls: t('providers.probe.stepTls'),
    handshake: t('providers.probe.stepHandshake'),
  };
  const peerLabel = stage.peer === 'proxy' ? t('providers.probe.peerProxy') : t('providers.probe.peerUpstream');
  return `${stepMap[stage.step]} (${peerLabel})`;
}

export function ProviderProbeDialog({
  open,
  onOpenChange,
  provider,
}: {
  open: boolean;
  onOpenChange: (open: boolean) => void;
  provider: Provider | null;
}) {
  const { t } = useTranslation();
  const [tab, setTab] = useState<'l1' | 'l3'>('l1');
  const [l1Loading, setL1Loading] = useState(false);
  const [l1Result, setL1Result] = useState<L1Result | null>(null);
  const [l1Error, setL1Error] = useState('');

  const [modelInput, setModelInput] = useState('');
  const [estimating, setEstimating] = useState(false);
  const [estimate, setEstimate] = useState<L3Estimate | null>(null);
  const [l3Running, setL3Running] = useState(false);
  const [l3Result, setL3Result] = useState<L3Result | null>(null);
  const [l3Error, setL3Error] = useState('');

  // 切换提供商时重置测速结果
  const [prevId, setPrevId] = useState<string | null>(null);
  const currentId = provider?.id ?? null;
  if (currentId !== prevId) {
    setPrevId(currentId);
    setL1Result(null);
    setL1Error('');
    setModelInput('');
    setEstimate(null);
    setL3Result(null);
    setL3Error('');
  }

  const remoteModels = useQuery({
    queryKey: ['admin', 'providers', provider?.id, 'remote-models-probe'],
    queryFn: ({ signal }) => api<RemoteModelEntry[]>(`/api/admin/providers/${provider!.id}/remote-models`, { signal }),
    enabled: open && Boolean(provider?.id) && tab === 'l3',
    retry: false,
  });

  const canRunL3 = hasPermission('providers:update');

  async function runL1() {
    if (!provider) return;
    setL1Loading(true);
    setL1Error('');
    setL1Result(null);
    try {
      const res = await apiPost<L1Result>(`/api/admin/providers/${provider.id}/probe/l1`, {});
      setL1Result(res);
    } catch (err) {
      setL1Error(err instanceof Error ? err.message : t('common.error'));
    } finally {
      setL1Loading(false);
    }
  }

  async function runEstimate() {
    if (!provider || !modelInput.trim()) return;
    setEstimating(true);
    setL3Error('');
    setEstimate(null);
    setL3Result(null);
    try {
      const res = await apiPost<L3Estimate>(`/api/admin/providers/${provider.id}/probe/l3/estimate`, {
        model: modelInput.trim(),
      });
      setEstimate(res);
    } catch (err) {
      setL3Error(err instanceof Error ? err.message : t('common.error'));
    } finally {
      setEstimating(false);
    }
  }

  async function runL3() {
    if (!provider || !estimate) return;
    setL3Running(true);
    setL3Error('');
    setL3Result(null);
    try {
      const res = await apiPost<L3Result>(`/api/admin/providers/${provider.id}/probe/l3`, {
        model: estimate.model,
      });
      setL3Result(res);
    } catch (err) {
      setL3Error(err instanceof Error ? err.message : t('common.error'));
    } finally {
      setL3Running(false);
    }
  }

  const suggestions = (remoteModels.data ?? []).slice(0, 12);

  return (
    <Dialog open={open} onOpenChange={onOpenChange}>
      <DialogContent className="sm:max-w-xl">
        <DialogHeader>
          <DialogTitle className="flex items-center gap-2">
            <Activity className="h-4 w-4" />
            {t('providers.probe.title')}
          </DialogTitle>
          <DialogDescription>
            {provider ? `${provider.display_name || provider.name} (${provider.name})` : ''}
          </DialogDescription>
        </DialogHeader>

        <Tabs value={tab} onValueChange={(v) => setTab(v as 'l1' | 'l3')}>
          <TabsList className="grid w-full grid-cols-2">
            <TabsTrigger value="l1">{t('providers.probe.l1Tab')}</TabsTrigger>
            <TabsTrigger value="l3">{t('providers.probe.l3Tab')}</TabsTrigger>
          </TabsList>

          <TabsContent value="l1" className="space-y-4 pt-2">
            <p className="text-xs text-muted-foreground">{t('providers.probe.l1Desc')}</p>
            <Button type="button" onClick={() => void runL1()} disabled={l1Loading || !provider}>
              {l1Loading ? <Loader2 className="mr-1.5 h-4 w-4 animate-spin" /> : <Zap className="mr-1.5 h-4 w-4" />}
              {l1Loading ? t('providers.probe.running') : t('providers.probe.runL1')}
            </Button>

            {l1Error && (
              <Alert variant="destructive">
                <AlertCircle className="h-4 w-4" />
                <AlertDescription>{l1Error}</AlertDescription>
              </Alert>
            )}

            {l1Result && (
              <div className="space-y-3 rounded-md border p-3 text-sm">
                <div className="flex items-center justify-between gap-2">
                  <div className="flex items-center gap-2 font-medium">
                    {l1Result.ok ? (
                      <CheckCircle2 className="h-4 w-4 text-emerald-600" />
                    ) : (
                      <XCircle className="h-4 w-4 text-destructive" />
                    )}
                    <span>{l1Result.ok ? t('providers.probe.l1Ok') : t('providers.probe.l1Failed')}</span>
                  </div>
                  <Badge variant="outline" className="font-mono">
                    {t('providers.probe.totalMs', { ms: l1Result.total_ms })}
                  </Badge>
                </div>

                {l1Result.segments.length > 0 && (
                  <ul className="divide-y rounded border">
                    {l1Result.segments.map((seg, idx) => (
                      <li key={idx} className="flex items-center justify-between px-3 py-1.5 text-xs">
                        <span>{stageLabel(seg.stage, t)}</span>
                        <span className="font-mono font-medium">{seg.ms} ms</span>
                      </li>
                    ))}
                  </ul>
                )}

                {l1Result.failed && (
                  <p className="text-xs text-destructive">
                    {t('providers.probe.failedAt', { stage: stageLabel(l1Result.failed, t) })}
                  </p>
                )}
                {l1Result.error && (
                  <p className="text-xs text-destructive">{formatCoreMsg(l1Result.error, t)}</p>
                )}
              </div>
            )}
          </TabsContent>

          <TabsContent value="l3" className="space-y-4 pt-2">
            <p className="text-xs text-muted-foreground">{t('providers.probe.l3Desc')}</p>

            <div className="space-y-2">
              <Label htmlFor="probe-l3-model">{t('providers.probe.modelLabel')}</Label>
              <div className="flex gap-2">
                <Input
                  id="probe-l3-model"
                  value={modelInput}
                  placeholder={t('providers.probe.modelPlaceholder')}
                  onChange={(e) => {
                    setModelInput(e.target.value);
                    setEstimate(null);
                    setL3Result(null);
                  }}
                />
                <Button
                  type="button"
                  variant="outline"
                  disabled={estimating || !modelInput.trim() || !provider}
                  onClick={() => void runEstimate()}
                >
                  {estimating && <Loader2 className="mr-1.5 h-4 w-4 animate-spin" />}
                  {t('providers.probe.estimateCost')}
                </Button>
              </div>
              {suggestions.length > 0 && (
                <div className="flex flex-wrap gap-1.5">
                  {suggestions.map((m) => (
                    <Button
                      key={m.id}
                      type="button"
                      variant="outline"
                      size="xs"
                      onClick={() => {
                        setModelInput(m.id);
                        setEstimate(null);
                        setL3Result(null);
                      }}
                      className="font-mono text-muted-foreground hover:text-foreground"
                    >
                      {m.id}
                    </Button>
                  ))}
                </div>
              )}
            </div>

            {l3Error && (
              <Alert variant="destructive">
                <AlertCircle className="h-4 w-4" />
                <AlertDescription>{l3Error}</AlertDescription>
              </Alert>
            )}

            {estimate && (
              <div className="space-y-3 rounded-md border bg-muted/30 p-3 text-sm">
                <div className="font-medium">{t('providers.probe.estimateTitle')}</div>
                <div className="grid grid-cols-2 gap-2 text-xs">
                  <div>
                    <span className="text-muted-foreground">{t('providers.probe.inputTokens')}: </span>
                    <span className="font-mono font-medium">{estimate.input_tokens}</span>
                  </div>
                  <div>
                    <span className="text-muted-foreground">{t('providers.probe.maxOutputTokens')}: </span>
                    <span className="font-mono font-medium">
                      {estimate.max_output_tokens ?? t('providers.probe.unbounded')}
                    </span>
                  </div>
                  <div className="col-span-2">
                    <span className="text-muted-foreground">{t('providers.probe.estimatedCost')}: </span>
                    <span className="font-mono font-medium">
                      {estimate.is_subscription
                        ? t('providers.probe.subscriptionQuota')
                        : estimate.estimated_max_cost_usd != null
                          ? `≤ $${estimate.estimated_max_cost_usd}`
                          : '—'}
                    </span>
                  </div>
                </div>
                <Button
                  type="button"
                  disabled={!canRunL3 || l3Running}
                  onClick={() => void runL3()}
                >
                  {l3Running ? (
                    <Loader2 className="mr-1.5 h-4 w-4 animate-spin" />
                  ) : (
                    <Play className="mr-1.5 h-4 w-4" />
                  )}
                  {l3Running ? t('providers.probe.running') : t('providers.probe.confirmRunL3')}
                </Button>
              </div>
            )}

            {l3Result && (
              <div className="space-y-3 rounded-md border p-3 text-sm">
                <div className="flex items-center justify-between gap-2">
                  <div className="flex items-center gap-2 font-medium">
                    {l3Result.ok ? (
                      <CheckCircle2 className="h-4 w-4 text-emerald-600" />
                    ) : (
                      <XCircle className="h-4 w-4 text-destructive" />
                    )}
                    <span>{l3Result.ok ? t('providers.probe.l3Ok') : t('providers.probe.l3Failed')}</span>
                  </div>
                  <Badge variant="outline" className="font-mono">{l3Result.model}</Badge>
                </div>

                <div className="grid grid-cols-2 gap-2 text-xs sm:grid-cols-4">
                  <div className="rounded border p-2">
                    <div className="text-muted-foreground">{t('providers.probe.connectMs')}</div>
                    <div className="font-mono text-sm font-semibold">{l3Result.connect_ms} ms</div>
                  </div>
                  <div className="rounded border p-2">
                    <div className="text-muted-foreground">{t('providers.probe.ttftMs')}</div>
                    <div className="font-mono text-sm font-semibold">
                      {l3Result.ttft_ms != null ? `${l3Result.ttft_ms} ms` : '—'}
                    </div>
                  </div>
                  <div className="rounded border p-2">
                    <div className="text-muted-foreground">{t('providers.probe.totalLatency')}</div>
                    <div className="font-mono text-sm font-semibold">{l3Result.total_ms} ms</div>
                  </div>
                  <div className="rounded border p-2">
                    <div className="text-muted-foreground">{t('providers.probe.speed')}</div>
                    <div className="font-mono text-sm font-semibold">
                      {l3Result.tokens_per_sec != null ? `${l3Result.tokens_per_sec} tok/s` : '—'}
                    </div>
                  </div>
                </div>

                {(l3Result.input_tokens != null || l3Result.output_tokens != null) && (
                  <p className="text-xs text-muted-foreground font-mono">
                    {t('providers.probe.actualTokens', {
                      input: l3Result.input_tokens ?? 0,
                      output: l3Result.output_tokens ?? 0,
                    })}
                  </p>
                )}

                {l3Result.error && <p className="text-xs text-destructive">{l3Result.error}</p>}
              </div>
            )}
          </TabsContent>
        </Tabs>

        <DialogFooter>
          <Button type="button" variant="outline" onClick={() => onOpenChange(false)}>
            {t('common.close')}
          </Button>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  );
}
