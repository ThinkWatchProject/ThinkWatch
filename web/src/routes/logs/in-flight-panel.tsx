import { useEffect, useState } from 'react';
import { useTranslation } from 'react-i18next';
import { useQuery, useQueryClient } from '@tanstack/react-query';
import { OctagonX, RefreshCw, Square } from 'lucide-react';
import { toast } from 'sonner';
import { api, apiPost, hasPermission } from '@/lib/api';
import { Badge } from '@/components/ui/badge';
import { Button } from '@/components/ui/button';
import { Card, CardContent, CardHeader, CardTitle } from '@/components/ui/card';
import { ConfirmDialog } from '@/components/confirm-dialog';
import { Table, TableBody, TableCell, TableHead, TableHeader, TableRow } from '@/components/ui/table';

export interface InFlightRecord {
  trace_id: string;
  session_id?: string | null;
  model: string;
  provider?: string | null;
  user_id?: string | null;
  user_email?: string | null;
  replica_id: string;
  started_at_ms: number;
  last_seen_ms: number;
}

interface InFlightListResponse {
  items: InFlightRecord[];
  total: number;
}

interface AbortSessionResponse {
  session_id: string;
  aborted_count: number;
  trace_ids: string[];
}

export function InFlightRequestsPanel({onTrace}: {onTrace?:(id:string)=>void}={}) {
  const { t } = useTranslation();
  const queryClient = useQueryClient();
  const [abortingTrace, setAbortingTrace] = useState<string | null>(null);
  const [confirmSession, setConfirmSession] = useState<string | null>(null);
  const [nowMs, setNowMs] = useState(() => Date.now());
  const canAbort = hasPermission('providers:update');

  const query = useQuery({
    queryKey: ['admin', 'gateway', 'in-flight'],
    queryFn: ({ signal }) => api<InFlightListResponse>('/api/admin/gateway/in-flight', { signal }),
    refetchInterval: 3000,
  });

  const items = query.data?.items ?? [];

  useEffect(() => {
    if (items.length === 0) return;
    const timer = window.setInterval(() => setNowMs(Date.now()), 1000);
    return () => window.clearInterval(timer);
  }, [items.length]);

  async function abortRequest(traceId: string) {
    setAbortingTrace(traceId);
    try {
      await apiPost(`/api/admin/gateway/in-flight/${encodeURIComponent(traceId)}/abort`, {});
      toast.success(t('logs.inFlight.requestAborted'));
      await queryClient.invalidateQueries({ queryKey: ['admin', 'gateway', 'in-flight'] });
    } catch (err) {
      toast.error(err instanceof Error ? err.message : t('common.error'));
    } finally {
      setAbortingTrace(null);
    }
  }

  async function abortSession(sessionId: string) {
    try {
      const res = await apiPost<AbortSessionResponse>(
        `/api/admin/gateway/sessions/${encodeURIComponent(sessionId)}/abort`,
        {},
      );
      toast.success(t('logs.inFlight.sessionAborted', { count: res.aborted_count }));
      await queryClient.invalidateQueries({ queryKey: ['admin', 'gateway', 'in-flight'] });
    } catch (err) {
      toast.error(err instanceof Error ? err.message : t('common.error'));
    } finally {
      setConfirmSession(null);
    }
  }

  return (
    <Card className="mb-4">
      <CardHeader className="flex flex-row items-center justify-between gap-2 py-2.5">
        <div className="flex items-center gap-2">
          <CardTitle className="text-sm font-medium">{t('logs.inFlight.title')}</CardTitle>
          <Badge variant={items.length > 0 ? 'default' : 'secondary'} className="font-mono text-xs">
            {items.length}
          </Badge>
        </div>
        <Button
          type="button"
          variant="ghost"
          size="sm"
          onClick={() => void query.refetch()}
          disabled={query.isFetching}
        >
          <RefreshCw className={`mr-1.5 h-3.5 w-3.5 ${query.isFetching ? 'animate-spin' : ''}`} />
          {t('common.refresh')}
        </Button>
      </CardHeader>
      {items.length > 0 && (
        <CardContent className="pt-0 pb-3">
          <div className="overflow-x-auto">
            <Table>
              <TableHeader>
                <TableRow>
                  <TableHead>{t('logs.inFlight.traceId')}</TableHead>
                  <TableHead>{t('logs.col.model')}</TableHead>
                  <TableHead>{t('logs.col.provider')}</TableHead>
                  <TableHead>{t('logs.inFlight.session')}</TableHead>
                  <TableHead>{t('logs.col.user')}</TableHead>
                  <TableHead className="text-right">{t('logs.inFlight.elapsed')}</TableHead>
                  {canAbort && <TableHead className="text-right">{t('common.actions')}</TableHead>}
                </TableRow>
              </TableHeader>
              <TableBody>
                {items.map((item) => {
                  const elapsedSecs = Math.max(0, Math.floor((nowMs - item.started_at_ms) / 1000));
                  return (
                    <TableRow key={item.trace_id}>
                      <TableCell className="font-mono text-xs">{onTrace?<button type="button" title={item.trace_id} className="text-violet-500 underline" onClick={()=>onTrace(item.trace_id)}>{item.trace_id.slice(0,12)}…</button>:item.trace_id.slice(0,12)}</TableCell>
                      <TableCell className="font-mono text-xs">{item.model}</TableCell>
                      <TableCell className="text-xs">{item.provider ?? '—'}</TableCell>
                      <TableCell className="font-mono text-xs">
                        {item.session_id ? item.session_id.slice(0, 12) : '—'}
                      </TableCell>
                      <TableCell className="text-xs">{item.user_email ?? item.user_id ?? '—'}</TableCell>
                      <TableCell className="text-right font-mono text-xs">{elapsedSecs}s</TableCell>
                      {canAbort && (
                        <TableCell className="text-right">
                          <div className="flex justify-end gap-1">
                            <Button
                              type="button"
                              variant="outline"
                              size="sm"
                              disabled={abortingTrace === item.trace_id}
                              onClick={() => void abortRequest(item.trace_id)}
                            >
                              <Square className="mr-1 h-3 w-3" />
                              {t('logs.inFlight.abortRequest')}
                            </Button>
                            {item.session_id && (
                              <Button
                                type="button"
                                variant="destructive"
                                size="sm"
                                onClick={() => setConfirmSession(item.session_id ?? null)}
                              >
                                <OctagonX className="mr-1 h-3 w-3" />
                                {t('logs.inFlight.abortSession')}
                              </Button>
                            )}
                          </div>
                        </TableCell>
                      )}
                    </TableRow>
                  );
                })}
              </TableBody>
            </Table>
          </div>
        </CardContent>
      )}

      <ConfirmDialog
        open={confirmSession !== null}
        onOpenChange={(open) => { if (!open) setConfirmSession(null); }}
        title={t('logs.inFlight.abortSessionTitle')}
        description={t('logs.inFlight.abortSessionConfirm', { session: confirmSession ?? '' })}
        variant="destructive"
        confirmLabel={t('logs.inFlight.abortSession')}
        onConfirm={() => { if (confirmSession) void abortSession(confirmSession); }}
      />
    </Card>
  );
}
