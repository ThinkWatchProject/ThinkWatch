import { useMemo, useState, type FormEvent } from 'react';
import { useTranslation } from 'react-i18next';
import { useQuery } from '@tanstack/react-query';
import { useResetOnChange } from '@/hooks/use-reset-on-change';
import { ComboboxInput } from '@/components/combobox-input';
import { Alert, AlertDescription } from '@/components/ui/alert';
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
import {
  Select,
  SelectContent,
  SelectItem,
  SelectTrigger,
  SelectValue,
} from '@/components/ui/select';
import { Switch } from '@/components/ui/switch';
import { AlertCircle } from 'lucide-react';
import { api, apiPatch, apiPost, ApiError, hasPermission } from '@/lib/api';
import { toast } from 'sonner';
import { dialogLayout } from '../dialog-layout';
import {
  fetchModelDiscovery,
  getRouteProfile,
  saveModelDiscovery,
  specsEqual,
  validateModelSpec,
  withUpdatedRouteProfile,
  type ModelDiscoveryConfig,
  type ModelSpec,
} from './discovery';
import { RouteCapabilityFields } from './RouteCapabilityFields';
import {
  emptyRouteForm,
  type ModelRow,
  type RouteFormState,
  type RouteHealthEntry,
  type RouteRow,
} from './types';
import type { Provider } from '../provider-types';

/// One entry of `GET /api/admin/providers/{id}/remote-models`.
interface RemoteModel {
  id: string;
  available?: boolean;
  reason?: string;
}

const remoteModelIds = (rows: RemoteModel[]) => rows.map((r) => r.id);

/// Create/edit dialog for a Route entry on a Model. Owns its own
/// form, remote-model picker cache, capability override editor, and
/// saving state.
export function RouteEditorDialog({
  open,
  route,
  targetModel,
  providers,
  routeHealth,
  discovery = {},
  allRoutes = [],
  onClose,
  onSaved,
  onDiscoverySaved,
}: {
  open: boolean;
  /// Edit mode: `route` is set; `targetModel` is ignored.
  route: RouteRow | null;
  /// Create mode: `route` is null and `targetModel` is the parent
  /// model the new route attaches to.
  targetModel: ModelRow | null;
  providers: Provider[];
  /// Live-polled per-route health, keyed by route_id.
  routeHealth: Record<string, RouteHealthEntry>;
  /// 当前模型发现配置，用于读取与协同保存该路由的 (provider_id, upstream_model) 能力覆盖。
  discovery?: ModelDiscoveryConfig;
  /// 全量路由列表（用于提示同上游模型覆盖被其他模型路由共享）。
  allRoutes?: ReadonlyArray<Pick<RouteRow, 'id' | 'model_id' | 'provider_id' | 'upstream_model'>>;
  onClose: () => void;
  onSaved: (modelId: string) => Promise<void> | void;
  onDiscoverySaved?: (next: ModelDiscoveryConfig) => Promise<void> | void;
}) {
  const { t } = useTranslation();
  const [form, setForm] = useState<RouteFormState>(emptyRouteForm);
  const [spec, setSpec] = useState<ModelSpec>({});
  const [specTouched, setSpecTouched] = useState(false);
  const [error, setError] = useState('');
  const [saving, setSaving] = useState(false);
  // The provider and upstream model the provider refused on the last
  // save. While the form still names them, the error offers to create
  // the route anyway.
  const [refusedFor, setRefusedFor] = useState<string | null>(null);
  const routeKey = `${form.provider_id}\u0000${form.upstream_model.trim()}`;
  const currentModelId = route?.model_id ?? targetModel?.model_id ?? '';
  const canEditModels = hasPermission('models:write');

  // Reset form on open transition.
  useResetOnChange(`${open}\u0000${route?.id ?? ''}\u0000${targetModel?.model_id ?? ''}`, () => {
    if (!open) return;
    if (route) {
      setForm({
        provider_id: route.provider_id,
        upstream_model: route.upstream_model,
        priority: String(route.priority ?? 100),
        enabled: route.enabled,
        label: route.label ?? '',
        notes: route.notes ?? '',
        rpm_cap: route.rpm_cap == null ? '' : String(route.rpm_cap),
        tpm_cap: route.tpm_cap == null ? '' : String(route.tpm_cap),
      });
      setSpec(getRouteProfile(discovery, route.provider_id, route.upstream_model) ?? {});
    } else if (targetModel) {
      setForm({ ...emptyRouteForm, upstream_model: targetModel.model_id });
      setSpec({});
    } else {
      setForm(emptyRouteForm);
      setSpec({});
    }
    setSpecTouched(false);
    setError('');
    setRefusedFor(null);
  });

  // 当尚未手动改动能力覆盖时，切换提供商或上游模型自动带出该上游已有的能力覆盖。
  const syncProfileForPair = (nextProviderId: string, nextUpstream: string) => {
    if (specTouched) return;
    const trimmed = nextUpstream.trim();
    if (!nextProviderId || !trimmed) {
      setSpec({});
      return;
    }
    setSpec(getRouteProfile(discovery, nextProviderId, trimmed) ?? {});
  };

  // 计算与当前 (provider_id, upstream_model) 共享同一能力覆盖的其他模型。
  const sharedModelIds = useMemo(() => {
    const pid = form.provider_id;
    const upstream = form.upstream_model.trim();
    if (!pid || !upstream) return [];
    const others = new Set<string>();
    for (const item of allRoutes) {
      if (
        item.provider_id === pid &&
        item.upstream_model === upstream &&
        item.model_id !== currentModelId
      ) {
        others.add(item.model_id);
      }
    }
    return [...others].sort();
  }, [allRoutes, currentModelId, form.provider_id, form.upstream_model]);

  const pid = form.provider_id;
  const remoteQuery = useQuery({
    queryKey: ['admin', 'providers', pid, 'remote-models'],
    queryFn: ({ signal }) =>
      api<RemoteModel[]>(`/api/admin/providers/${pid}/remote-models`, { signal }),
    enabled: open && !!pid,
    staleTime: Infinity,
    select: remoteModelIds,
  });

  const handleSubmit = (e: FormEvent) => {
    e.preventDefault();
    void save(false);
  };

  /// `force` creates the route even if the provider refuses the model.
  const save = async (force: boolean) => {
    setError('');
    setRefusedFor(null);
    const parseCap = (s: string): number | null | 'invalid' => {
      const v = s.trim();
      if (!v) return null;
      const n = Number(v);
      if (!Number.isFinite(n) || n <= 0) return 'invalid';
      return Math.floor(n);
    };
    const rpm = parseCap(form.rpm_cap);
    const tpm = parseCap(form.tpm_cap);
    if (rpm === 'invalid' || tpm === 'invalid') {
      setError(t('models.errors.capMustBePositive'));
      return;
    }
    const parsedPriority = Number(form.priority.trim() || '100');
    if (!Number.isInteger(parsedPriority) || parsedPriority < 1 || parsedPriority > 1000) {
      setError(t('models.routing.priorityInvalid'));
      return;
    }
    const upstream = form.upstream_model.trim();
    if (!upstream) {
      setError(t('models.col.upstreamModel') + ' is required');
      return;
    }
    if (!validateModelSpec(spec)) {
      setError(t('models.capability.invalid'));
      return;
    }

    const effectiveProviderId = route ? route.provider_id : form.provider_id;
    if (!route && !effectiveProviderId) {
      setError(t('models.field.provider') + ' is required');
      return;
    }

    setSaving(true);
    try {
      const label = form.label.trim() || null;
      const notes = form.notes.trim() || null;
      let savedModelId = currentModelId;
      if (route) {
        await apiPatch(`/api/admin/model-routes/${route.id}`, {
          upstream_model: upstream,
          priority: parsedPriority,
          enabled: form.enabled,
          label,
          notes,
          rpm_cap: rpm,
          tpm_cap: tpm,
        });
        savedModelId = route.model_id;
      } else if (targetModel) {
        await apiPost(
          `/api/admin/models/${encodeURIComponent(targetModel.model_id)}/routes`,
          {
            provider_id: effectiveProviderId,
            upstream_model: upstream,
            priority: parsedPriority,
            enabled: form.enabled,
            label,
            notes,
            rpm_cap: rpm,
            tpm_cap: tpm,
            ...(force ? { force: true } : {}),
          },
        );
        savedModelId = targetModel.model_id;
      }

      // 路由落库后，若能力覆盖相较当前基线有改动，再协同 CAS 更新模型发现配置。
      const baselineSpec = getRouteProfile(discovery, effectiveProviderId, upstream);
      if (canEditModels && !specsEqual(spec, baselineSpec)) {
        const nextDiscovery = withUpdatedRouteProfile(
          discovery,
          effectiveProviderId,
          upstream,
          spec,
        );
        try {
          const savedDiscovery = await saveModelDiscovery(nextDiscovery, discovery);
          await onDiscoverySaved?.(savedDiscovery);
        } catch (err) {
          if (err instanceof ApiError && err.status === 409) {
            // 若他处并发修改了别名或其他路由覆盖，重新拉取最新配置后仅合并本条路由覆盖并重试一次。
            const latest = await fetchModelDiscovery();
            const merged = withUpdatedRouteProfile(latest, effectiveProviderId, upstream, spec);
            const savedDiscovery = await saveModelDiscovery(merged, latest);
            await onDiscoverySaved?.(savedDiscovery);
          } else {
            await onSaved(savedModelId);
            throw err;
          }
        }
      }

      toast.success(route ? t('models.toast.updated') : t('models.routeAdded'));
      await onSaved(savedModelId);
      onClose();
    } catch (err) {
      setError(err instanceof Error ? err.message : t('common.error'));
      if (err instanceof ApiError && err.type === 'model_not_served') setRefusedFor(routeKey);
    } finally {
      setSaving(false);
    }
  };

  return (
    <Dialog open={open} onOpenChange={(o) => !o && onClose()}>
      <DialogContent className={dialogLayout.shell}>
        <form className="flex min-h-0 flex-col" onSubmit={handleSubmit}>
          <DialogHeader className={dialogLayout.header}>
            <DialogTitle>
              {route ? t('models.editRouteTitle') : t('models.addRouteTitle')}
            </DialogTitle>
            <DialogDescription className="font-mono">
              {route ? route.model_id : (targetModel?.model_id ?? '')}
            </DialogDescription>
          </DialogHeader>
          <div className={dialogLayout.body}>
            <div className={dialogLayout.columns}>
              <section className={dialogLayout.main}>
                {!route && (
                  <div className="space-y-2">
                    <Label htmlFor="route_provider">{t('models.field.provider')}</Label>
                    <Select
                      value={form.provider_id}
                      onValueChange={(v) => {
                        setForm({ ...form, provider_id: v });
                        syncProfileForPair(v, form.upstream_model);
                      }}
                    >
                      <SelectTrigger id="route_provider">
                        <SelectValue placeholder={t('models.selectProvider')} />
                      </SelectTrigger>
                      <SelectContent>
                        {providers.map((p) => (
                          <SelectItem key={p.id} value={p.id}>
                            {p.display_name || p.name}
                          </SelectItem>
                        ))}
                      </SelectContent>
                    </Select>
                  </div>
                )}
                <div className="space-y-2">
                  <Label htmlFor="route_upstream">{t('models.col.upstreamModel')}</Label>
                  <ComboboxInput
                    id="route_upstream"
                    value={form.upstream_model}
                    onChange={(v) => {
                      setForm({ ...form, upstream_model: v });
                      syncProfileForPair(form.provider_id, v);
                    }}
                    options={remoteQuery.data ?? []}
                    loading={remoteQuery.isLoading}
                    loadingText={t('models.loadingModels')}
                    placeholder={t('models.upstreamModelHint')}
                    optionClassName="font-mono text-xs"
                  />
                </div>
                <div className="grid grid-cols-2 gap-3">
                  <div className="space-y-2">
                    <Label htmlFor="route_priority">{t('models.routing.priorityLabel')}</Label>
                    <Input
                      id="route_priority"
                      value={form.priority}
                      onChange={(e) => setForm({ ...form, priority: e.target.value })}
                      placeholder="100"
                      inputMode="numeric"
                    />
                    <p className="text-[11px] text-muted-foreground">
                      {t('models.routing.priorityHint')}
                    </p>
                  </div>
                  <div className="space-y-2">
                    <Label htmlFor="route_label">{t('models.routing.labelLabel')}</Label>
                    <Input
                      id="route_label"
                      value={form.label}
                      onChange={(e) => setForm({ ...form, label: e.target.value })}
                      placeholder={t('models.routing.labelPlaceholder')}
                      maxLength={64}
                    />
                  </div>
                </div>
                <div className="space-y-2">
                  <Label htmlFor="route_notes">{t('models.routing.notesLabel')}</Label>
                  <Input
                    id="route_notes"
                    value={form.notes}
                    onChange={(e) => setForm({ ...form, notes: e.target.value })}
                    placeholder={t('models.routing.notesPlaceholder')}
                  />
                </div>
                <div className="flex items-center gap-2">
                  <Switch
                    id="route_enabled"
                    checked={form.enabled}
                    onCheckedChange={(v) => setForm({ ...form, enabled: v })}
                  />
                  <Label htmlFor="route_enabled">{t('models.field.active')}</Label>
                </div>
                <div className="grid grid-cols-2 gap-3">
                  <div className="space-y-2">
                    <Label htmlFor="rpm_cap">{t('models.field.rpmCap')}</Label>
                    <Input
                      id="rpm_cap"
                      value={form.rpm_cap}
                      onChange={(e) => setForm({ ...form, rpm_cap: e.target.value })}
                      placeholder={t('models.unlimited')}
                      inputMode="numeric"
                    />
                  </div>
                  <div className="space-y-2">
                    <Label htmlFor="tpm_cap">{t('models.field.tpmCap')}</Label>
                    <Input
                      id="tpm_cap"
                      value={form.tpm_cap}
                      onChange={(e) => setForm({ ...form, tpm_cap: e.target.value })}
                      placeholder={t('models.unlimited')}
                      inputMode="numeric"
                    />
                  </div>
                </div>
                {route && (
                  <div className="rounded-md border bg-muted/20 p-3 space-y-1.5 text-xs">
                    <div className="text-[11px] font-semibold uppercase tracking-wider text-muted-foreground">
                      {t('models.routing.liveStatus')}
                    </div>
                    <dl className="grid grid-cols-[max-content_1fr] gap-x-4 gap-y-0.5">
                      <dt className="text-muted-foreground">{t('models.col.health')}</dt>
                      <dd>
                        {(() => {
                          const state = routeHealth[route.id]?.health?.state ?? 'closed';
                          return t(`models.health.${state}`);
                        })()}
                      </dd>
                      <dt className="text-muted-foreground">{t('models.col.p50')}</dt>
                      <dd className="font-mono">
                        {(() => {
                          const ewma = routeHealth[route.id]?.health?.ewma_latency_ms;
                          return ewma == null ? '—' : `${ewma.toFixed(0)} ms`;
                        })()}
                      </dd>
                      <dt className="text-muted-foreground">
                        {t('models.routing.errorPctLabel')}
                      </dt>
                      <dd className="font-mono">
                        {(() => {
                          const h = routeHealth[route.id]?.health;
                          if (!h || h.total === 0) return '—';
                          return `${h.error_pct.toFixed(1)}% (${h.errors}/${h.total})`;
                        })()}
                      </dd>
                    </dl>
                    <p className="text-[10px] text-muted-foreground">
                      {t('models.routing.lifetimeLabel', {
                        count: routeHealth[route.id]?.health?.lifetime_requests ?? 0,
                        formatted: (
                          routeHealth[route.id]?.health?.lifetime_requests ?? 0
                        ).toLocaleString(),
                      })}
                    </p>
                  </div>
                )}
              </section>

              <aside className={dialogLayout.rail}>
                <RouteCapabilityFields
                  spec={spec}
                  disabled={saving || !canEditModels}
                  sharedModelIds={sharedModelIds}
                  onChange={(next) => {
                    setSpecTouched(true);
                    setSpec(next);
                  }}
                />
              </aside>
            </div>
          </div>

          {error && (
            <Alert variant="destructive" className="shrink-0 rounded-none">
              <AlertCircle className="h-4 w-4" />
              <AlertDescription>
                <p>{error}</p>
                {refusedFor === routeKey && (
                  <div className="mt-2 space-y-2">
                    <p className="text-xs">{t('models.createAnywayHint')}</p>
                    <Button
                      type="button"
                      variant="outline"
                      size="sm"
                      disabled={saving}
                      onClick={() => void save(true)}
                    >
                      {t('models.createAnyway')}
                    </Button>
                  </div>
                )}
              </AlertDescription>
            </Alert>
          )}
          <DialogFooter className={dialogLayout.footer}>
            <Button type="button" variant="outline" onClick={onClose}>
              {t('common.cancel')}
            </Button>
            <Button type="submit" disabled={saving}>
              {saving ? t('common.saving') : t('common.save')}
            </Button>
          </DialogFooter>
        </form>
      </DialogContent>
    </Dialog>
  );
}
