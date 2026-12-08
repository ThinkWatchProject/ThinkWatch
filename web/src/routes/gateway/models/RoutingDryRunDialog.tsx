import { useState, type FormEvent } from 'react';
import { useTranslation } from 'react-i18next';
import { AlertCircle, ArrowRight, Compass, Loader2, ShieldAlert } from 'lucide-react';
import { apiPost } from '@/lib/api';
import { Alert, AlertDescription } from '@/components/ui/alert';
import { Badge } from '@/components/ui/badge';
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
import { Select, SelectContent, SelectItem, SelectTrigger, SelectValue } from '@/components/ui/select';
import { Table, TableBody, TableCell, TableHead, TableHeader, TableRow } from '@/components/ui/table';

interface DryRunCandidate {
  route_id: string;
  provider_id: string;
  provider_name: string;
  upstream_model?: string | null;
  label?: string | null;
  priority: number;
  weight: number;
  health_state: 'closed' | 'half_open' | 'open';
  ewma_latency_ms?: number | null;
  error_pct: number;
  eligible: boolean;
  probability: number;
  excluded_reason?: string | null;
}

interface DryRunResponse {
  requested_model: string;
  effective_model_after_rule: string;
  alias_targets?: string[] | null;
  resolved_model: string;
  strategy: string;
  rejected: boolean;
  reject_message?: string | null;
  matched_rule?: { id: string; name: string } | null;
  effective_reasoning_effort?: string | null;
  active_priority_tier?: number | null;
  candidates: DryRunCandidate[];
}

export function RoutingDryRunDialog({
  open,
  onOpenChange,
  initialModel = '',
}: {
  open: boolean;
  onOpenChange: (open: boolean) => void;
  initialModel?: string;
}) {
  const { t } = useTranslation();
  const [model, setModel] = useState(initialModel);
  const [clientType, setClientType] = useState('chat');
  const [userAgent, setUserAgent] = useState('');
  const [userEmail, setUserEmail] = useState('');
  const [auxiliary, setAuxiliary] = useState(false);
  const [utcHour, setUtcHour] = useState('');
  const [loading, setLoading] = useState(false);
  const [error, setError] = useState('');
  const [result, setResult] = useState<DryRunResponse | null>(null);

  const reasonLabel = (reason: string): string => {
    switch (reason) {
      case 'circuit_open':
        return t('models.dryRun.reasonCircuitOpen');
      case 'excluded_by_rule':
        return t('models.dryRun.reasonExcludedByRule');
      case 'lower_priority':
        return t('models.dryRun.reasonLowerPriority');
      case 'not_preferred':
        return t('models.dryRun.reasonNotPreferred');
      case 'zero_weight':
        return t('models.dryRun.reasonZeroWeight');
      default:
        return reason;
    }
  };

  async function runDryRun(e: FormEvent) {
    e.preventDefault();
    if (!model.trim()) return;
    setLoading(true);
    setError('');
    setResult(null);
    try {
      const hourNum = utcHour.trim() === '' ? undefined : Number(utcHour);
      const res = await apiPost<DryRunResponse>('/api/admin/routing/dry-run', {
        model: model.trim(),
        client_type: clientType,
        ...(userAgent.trim() ? { user_agent: userAgent.trim() } : {}),
        ...(userEmail.trim() ? { user_email: userEmail.trim() } : {}),
        auxiliary,
        ...(hourNum !== undefined && Number.isInteger(hourNum) && hourNum >= 0 && hourNum < 24
          ? { utc_hour: hourNum }
          : {}),
      });
      setResult(res);
    } catch (err) {
      setError(err instanceof Error ? err.message : t('common.error'));
    } finally {
      setLoading(false);
    }
  }

  return (
    <Dialog open={open} onOpenChange={onOpenChange}>
      <DialogContent className="max-h-[88vh] overflow-y-auto sm:max-w-3xl">
        <DialogHeader>
          <DialogTitle className="flex items-center gap-2">
            <Compass className="h-4 w-4" />
            {t('models.dryRun.title')}
          </DialogTitle>
          <DialogDescription>{t('models.dryRun.description')}</DialogDescription>
        </DialogHeader>

        <form onSubmit={(e) => void runDryRun(e)} className="space-y-4">
          <div className="grid gap-3 sm:grid-cols-3">
            <div className="space-y-1.5 sm:col-span-2">
              <Label htmlFor="dry-run-model">{t('models.dryRun.modelLabel')}</Label>
              <Input
                id="dry-run-model"
                required
                value={model}
                placeholder="gpt-5 / fast / claude-sonnet-4-5"
                onChange={(e) => setModel(e.target.value)}
              />
            </div>
            <div className="space-y-1.5">
              <Label htmlFor="dry-run-client">{t('models.rules.clientTypes')}</Label>
              <Select value={clientType} onValueChange={setClientType}>
                <SelectTrigger id="dry-run-client"><SelectValue /></SelectTrigger>
                <SelectContent>
                  <SelectItem value="chat">chat</SelectItem>
                  <SelectItem value="responses">responses</SelectItem>
                  <SelectItem value="anthropic">anthropic</SelectItem>
                  <SelectItem value="gemini">gemini</SelectItem>
                </SelectContent>
              </Select>
            </div>
            <div className="space-y-1.5">
              <Label htmlFor="dry-run-ua">{t('models.dryRun.userAgent')}</Label>
              <Input
                id="dry-run-ua"
                value={userAgent}
                placeholder="Claude-Code/2.1"
                onChange={(e) => setUserAgent(e.target.value)}
              />
            </div>
            <div className="space-y-1.5">
              <Label htmlFor="dry-run-email">{t('models.dryRun.userEmail')}</Label>
              <Input
                id="dry-run-email"
                value={userEmail}
                placeholder="dev@acme.com"
                onChange={(e) => setUserEmail(e.target.value)}
              />
            </div>
            <div className="space-y-1.5">
              <Label htmlFor="dry-run-hour">{t('models.dryRun.utcHour')}</Label>
              <Input
                id="dry-run-hour"
                type="number"
                min={0}
                max={23}
                value={utcHour}
                placeholder={t('models.dryRun.currentHour')}
                onChange={(e) => setUtcHour(e.target.value)}
              />
            </div>
          </div>

          <div className="flex flex-wrap items-center justify-between gap-2">
            <label className="flex items-center gap-2 text-xs">
              <Checkbox checked={auxiliary} onCheckedChange={(on) => setAuxiliary(on === true)} />
              {t('models.dryRun.auxiliaryTask')}
            </label>
            <Button type="submit" disabled={loading || !model.trim()}>
              {loading && <Loader2 className="mr-1.5 h-4 w-4 animate-spin" />}
              {t('models.dryRun.run')}
            </Button>
          </div>
        </form>

        {error && (
          <Alert variant="destructive">
            <AlertCircle className="h-4 w-4" />
            <AlertDescription>{error}</AlertDescription>
          </Alert>
        )}

        {result && (
          <div className="space-y-4 border-t pt-4 text-sm">
            <div className="flex flex-wrap items-center gap-2 text-xs">
              <Badge variant="outline" className="font-mono">{result.requested_model}</Badge>
              {result.effective_model_after_rule !== result.requested_model && (
                <>
                  <ArrowRight className="h-3.5 w-3.5 text-muted-foreground" />
                  <Badge variant="secondary" className="font-mono">{result.effective_model_after_rule}</Badge>
                </>
              )}
              {result.resolved_model !== result.effective_model_after_rule && (
                <>
                  <ArrowRight className="h-3.5 w-3.5 text-muted-foreground" />
                  <Badge className="font-mono">{result.resolved_model}</Badge>
                </>
              )}
              {result.matched_rule && (
                <Badge variant="secondary">
                  {t('models.dryRun.matchedRule', { name: result.matched_rule.name })}
                </Badge>
              )}
              {result.strategy && (
                <Badge variant="outline">
                  {t('models.dryRun.strategyLabel', { strategy: result.strategy })}
                </Badge>
              )}
              {result.active_priority_tier != null && (
                <Badge variant="outline">P{result.active_priority_tier}</Badge>
              )}
              {result.effective_reasoning_effort && (
                <Badge variant="outline">effort: {result.effective_reasoning_effort}</Badge>
              )}
            </div>

            {result.alias_targets && result.alias_targets.length > 0 && (
              <p className="text-xs text-muted-foreground">
                {t('models.dryRun.aliasChain', { targets: result.alias_targets.join(' → ') })}
              </p>
            )}

            {result.rejected ? (
              <Alert variant="destructive">
                <ShieldAlert className="h-4 w-4" />
                <AlertDescription>{result.reject_message}</AlertDescription>
              </Alert>
            ) : result.candidates.length === 0 ? (
              <p className="text-xs text-muted-foreground">{t('models.dryRun.noRoutes')}</p>
            ) : (
              <div className="overflow-x-auto rounded-md border">
                <Table>
                  <TableHeader>
                    <TableRow>
                      <TableHead>{t('models.col.provider')}</TableHead>
                      <TableHead>{t('models.col.upstreamModel')}</TableHead>
                      <TableHead className="text-right">{t('models.routing.priorityLabel')}</TableHead>
                      <TableHead className="text-right">{t('models.dryRun.weight')}</TableHead>
                      <TableHead>{t('models.col.health')}</TableHead>
                      <TableHead className="text-right">{t('models.dryRun.probability')}</TableHead>
                    </TableRow>
                  </TableHeader>
                  <TableBody>
                    {result.candidates.map((c) => (
                      <TableRow key={c.route_id} className={c.eligible ? '' : 'opacity-60'}>
                        <TableCell className="text-xs font-medium">
                          {c.provider_name}
                          {c.label && <span className="ml-1 text-muted-foreground">({c.label})</span>}
                        </TableCell>
                        <TableCell className="font-mono text-xs">{c.upstream_model ?? '—'}</TableCell>
                        <TableCell className="text-right font-mono text-xs">P{c.priority}</TableCell>
                        <TableCell className="text-right font-mono text-xs">{c.weight}</TableCell>
                        <TableCell className="text-xs">
                          <Badge variant={c.health_state === 'open' ? 'destructive' : 'outline'}>
                            {t(`models.health.${c.health_state}`)}
                          </Badge>
                        </TableCell>
                        <TableCell className="text-right text-xs">
                          {c.eligible ? (
                            <span className="font-mono font-semibold text-emerald-600 dark:text-emerald-400">
                              {(c.probability * 100).toFixed(1)}%
                            </span>
                          ) : (
                            <span className="text-muted-foreground">
                              {c.excluded_reason ? reasonLabel(c.excluded_reason) : '0%'}
                            </span>
                          )}
                        </TableCell>
                      </TableRow>
                    ))}
                  </TableBody>
                </Table>
              </div>
            )}
          </div>
        )}

        <DialogFooter>
          <Button type="button" variant="outline" onClick={() => onOpenChange(false)}>
            {t('common.close')}
          </Button>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  );
}
