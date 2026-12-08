import { useState, type FormEvent } from 'react';
import { useTranslation } from 'react-i18next';
import { useQuery, useQueryClient } from '@tanstack/react-query';
import { ArrowDown, ArrowUp, Pencil, Plus, Route, Trash2 } from 'lucide-react';
import { toast } from 'sonner';
import { api, apiDelete, apiPatch, apiPost, hasPermission } from '@/lib/api';
import { Alert, AlertDescription } from '@/components/ui/alert';
import { Badge } from '@/components/ui/badge';
import { Button } from '@/components/ui/button';
import { Card, CardContent } from '@/components/ui/card';
import { Checkbox } from '@/components/ui/checkbox';
import { ConfirmDialog } from '@/components/confirm-dialog';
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
import { Switch } from '@/components/ui/switch';
import { Table, TableBody, TableCell, TableHead, TableHeader, TableRow } from '@/components/ui/table';
import { REASONING_EFFORTS } from './types';

interface TimeWindowUtc {
  start_hour: number;
  end_hour: number;
}

interface RuleConditions {
  model_patterns: string[];
  user_agent_contains: string[];
  client_types: string[];
  user_emails: string[];
  time_window_utc?: TimeWindowUtc | null;
  auxiliary?: boolean | null;
}

interface RuleActions {
  rewrite_model?: string | null;
  prefer_providers: string[];
  exclude_providers: string[];
  reasoning_effort?: string | null;
  reject_message?: string | null;
}

export interface RoutingRuleView {
  id: string;
  name: string;
  enabled: boolean;
  sort_order: number;
  conditions: RuleConditions;
  actions: RuleActions;
  created_at: string;
  updated_at: string;
}

const CLIENT_TYPES = ['chat', 'responses', 'anthropic', 'gemini'] as const;

interface RuleFormDraft {
  name: string;
  enabled: boolean;
  modelPatterns: string;
  userAgents: string;
  clientTypes: string[];
  userEmails: string;
  useTimeWindow: boolean;
  startHour: string;
  endHour: string;
  auxiliary: 'any' | 'true' | 'false';
  rewriteModel: string;
  preferProviders: string;
  excludeProviders: string;
  reasoningEffort: string;
  rejectMessage: string;
}

function emptyDraft(): RuleFormDraft {
  return {
    name: '',
    enabled: true,
    modelPatterns: '',
    userAgents: '',
    clientTypes: [],
    userEmails: '',
    useTimeWindow: false,
    startHour: '0',
    endHour: '24',
    auxiliary: 'any',
    rewriteModel: '',
    preferProviders: '',
    excludeProviders: '',
    reasoningEffort: '',
    rejectMessage: '',
  };
}

function draftFromRule(rule: RoutingRuleView): RuleFormDraft {
  return {
    name: rule.name,
    enabled: rule.enabled,
    modelPatterns: (rule.conditions.model_patterns ?? []).join(', '),
    userAgents: (rule.conditions.user_agent_contains ?? []).join(', '),
    clientTypes: [...(rule.conditions.client_types ?? [])],
    userEmails: (rule.conditions.user_emails ?? []).join(', '),
    useTimeWindow: Boolean(rule.conditions.time_window_utc),
    startHour: String(rule.conditions.time_window_utc?.start_hour ?? 0),
    endHour: String(rule.conditions.time_window_utc?.end_hour ?? 24),
    auxiliary: rule.conditions.auxiliary === true ? 'true' : rule.conditions.auxiliary === false ? 'false' : 'any',
    rewriteModel: rule.actions.rewrite_model ?? '',
    preferProviders: (rule.actions.prefer_providers ?? []).join(', '),
    excludeProviders: (rule.actions.exclude_providers ?? []).join(', '),
    reasoningEffort: rule.actions.reasoning_effort ?? '',
    rejectMessage: rule.actions.reject_message ?? '',
  };
}

function splitList(raw: string): string[] {
  return raw
    .split(/[,\n]/)
    .map((s) => s.trim())
    .filter(Boolean);
}

export function RoutingRulesPanel() {
  const { t } = useTranslation();
  const queryClient = useQueryClient();
  const canWrite = hasPermission('models:write');

  const rulesQuery = useQuery({
    queryKey: ['admin', 'routing', 'rules'],
    queryFn: ({ signal }) => api<RoutingRuleView[]>('/api/admin/routing/rules', { signal }),
  });

  const rules = rulesQuery.data ?? [];
  const [editorOpen, setEditorOpen] = useState(false);
  const [editing, setEditing] = useState<RoutingRuleView | null>(null);
  const [draft, setDraft] = useState<RuleFormDraft>(emptyDraft);
  const [saving, setSaving] = useState(false);
  const [formError, setFormError] = useState('');
  const [deleteTarget, setDeleteTarget] = useState<RoutingRuleView | null>(null);

  const invalidate = () => queryClient.invalidateQueries({ queryKey: ['admin', 'routing', 'rules'] });

  function openCreate() {
    setEditing(null);
    setDraft(emptyDraft());
    setFormError('');
    setEditorOpen(true);
  }

  function openEdit(rule: RoutingRuleView) {
    setEditing(rule);
    setDraft(draftFromRule(rule));
    setFormError('');
    setEditorOpen(true);
  }

  async function toggleEnabled(rule: RoutingRuleView, enabled: boolean) {
    try {
      await apiPatch(`/api/admin/routing/rules/${rule.id}`, { enabled });
      await invalidate();
    } catch (err) {
      toast.error(err instanceof Error ? err.message : t('common.error'));
    }
  }

  async function moveRule(index: number, delta: number) {
    const next = [...rules];
    const [moved] = next.splice(index, 1);
    next.splice(index + delta, 0, moved);
    try {
      await apiPost('/api/admin/routing/rules/reorder', { ids: next.map((r) => r.id) });
      await invalidate();
    } catch (err) {
      toast.error(err instanceof Error ? err.message : t('common.error'));
    }
  }

  async function confirmDelete() {
    if (!deleteTarget) return;
    try {
      await apiDelete(`/api/admin/routing/rules/${deleteTarget.id}`);
      toast.success(t('models.rules.deleted'));
      setDeleteTarget(null);
      await invalidate();
    } catch (err) {
      toast.error(err instanceof Error ? err.message : t('common.error'));
    }
  }

  async function handleSubmit(e: FormEvent) {
    e.preventDefault();
    setFormError('');
    const conditions: RuleConditions = {
      model_patterns: splitList(draft.modelPatterns),
      user_agent_contains: splitList(draft.userAgents),
      client_types: draft.clientTypes,
      user_emails: splitList(draft.userEmails),
      ...(draft.useTimeWindow
        ? {
          time_window_utc: {
            start_hour: Number(draft.startHour),
            end_hour: Number(draft.endHour),
          },
        }
        : {}),
      ...(draft.auxiliary !== 'any' ? { auxiliary: draft.auxiliary === 'true' } : {}),
    };
    const actions: RuleActions = {
      ...(draft.rewriteModel.trim() ? { rewrite_model: draft.rewriteModel.trim() } : {}),
      prefer_providers: splitList(draft.preferProviders),
      exclude_providers: splitList(draft.excludeProviders),
      ...(draft.reasoningEffort ? { reasoning_effort: draft.reasoningEffort } : {}),
      ...(draft.rejectMessage.trim() ? { reject_message: draft.rejectMessage.trim() } : {}),
    };

    setSaving(true);
    try {
      if (editing) {
        await apiPatch(`/api/admin/routing/rules/${editing.id}`, {
          name: draft.name.trim(),
          enabled: draft.enabled,
          conditions,
          actions,
        });
        toast.success(t('models.rules.updated'));
      } else {
        await apiPost('/api/admin/routing/rules', {
          name: draft.name.trim(),
          enabled: draft.enabled,
          sort_order: (rules.length + 1) * 10,
          conditions,
          actions,
        });
        toast.success(t('models.rules.created'));
      }
      setEditorOpen(false);
      await invalidate();
    } catch (err) {
      setFormError(err instanceof Error ? err.message : t('common.error'));
    } finally {
      setSaving(false);
    }
  }

  return (
    <div className="flex flex-1 min-h-0 flex-col space-y-4">
      <div className="flex items-center justify-between gap-2">
        <p className="text-sm text-muted-foreground">{t('models.rules.hint')}</p>
        <Button onClick={openCreate} disabled={!canWrite}>
          <Plus className="mr-1 h-4 w-4" />
          {t('models.rules.add')}
        </Button>
      </div>

      <Card className="flex flex-1 min-h-0 flex-col py-0">
        <CardContent className="flex-1 overflow-auto p-0">
          {rules.length === 0 ? (
            <div className="flex flex-col items-center justify-center py-14 text-center">
              <Route className="mb-3 h-9 w-9 text-muted-foreground" />
              <p className="text-sm text-muted-foreground">{t('models.rules.empty')}</p>
            </div>
          ) : (
            <Table>
              <TableHeader>
                <TableRow>
                  <TableHead className="w-14">#</TableHead>
                  <TableHead>{t('common.name')}</TableHead>
                  <TableHead>{t('models.rules.conditions')}</TableHead>
                  <TableHead>{t('models.rules.actionsCol')}</TableHead>
                  <TableHead className="w-24">{t('common.status')}</TableHead>
                  <TableHead className="text-right">{t('common.actions')}</TableHead>
                </TableRow>
              </TableHeader>
              <TableBody>
                {rules.map((rule, idx) => (
                  <TableRow key={rule.id}>
                    <TableCell className="font-mono text-xs text-muted-foreground">{idx + 1}</TableCell>
                    <TableCell className="font-medium">{rule.name}</TableCell>
                    <TableCell className="text-xs">
                      <div className="flex flex-wrap gap-1">
                        {rule.conditions.model_patterns.map((p) => (
                          <Badge key={`m-${p}`} variant="outline" className="font-mono">model:{p}</Badge>
                        ))}
                        {rule.conditions.client_types.map((ct) => (
                          <Badge key={`c-${ct}`} variant="outline">{ct}</Badge>
                        ))}
                        {rule.conditions.user_agent_contains.map((ua) => (
                          <Badge key={`u-${ua}`} variant="outline">UA:{ua}</Badge>
                        ))}
                        {rule.conditions.user_emails.map((em) => (
                          <Badge key={`e-${em}`} variant="outline">{em}</Badge>
                        ))}
                        {rule.conditions.time_window_utc && (
                          <Badge variant="outline">
                            UTC {rule.conditions.time_window_utc.start_hour}:00–{rule.conditions.time_window_utc.end_hour}:00
                          </Badge>
                        )}
                        {rule.conditions.auxiliary != null && (
                          <Badge variant="outline">
                            {rule.conditions.auxiliary ? t('models.rules.auxOnly') : t('models.rules.nonAuxOnly')}
                          </Badge>
                        )}
                      </div>
                    </TableCell>
                    <TableCell className="text-xs">
                      <div className="flex flex-wrap gap-1">
                        {rule.actions.reject_message && (
                          <Badge variant="destructive">{t('models.rules.actionReject')}</Badge>
                        )}
                        {rule.actions.rewrite_model && (
                          <Badge variant="secondary" className="font-mono">→ {rule.actions.rewrite_model}</Badge>
                        )}
                        {rule.actions.prefer_providers.length > 0 && (
                          <Badge variant="secondary">+{rule.actions.prefer_providers.join(', ')}</Badge>
                        )}
                        {rule.actions.exclude_providers.length > 0 && (
                          <Badge variant="outline">-{rule.actions.exclude_providers.join(', ')}</Badge>
                        )}
                        {rule.actions.reasoning_effort && (
                          <Badge variant="outline">effort:{rule.actions.reasoning_effort}</Badge>
                        )}
                      </div>
                    </TableCell>
                    <TableCell>
                      <Switch
                        checked={rule.enabled}
                        disabled={!canWrite}
                        onCheckedChange={(checked) => void toggleEnabled(rule, checked)}
                      />
                    </TableCell>
                    <TableCell className="text-right whitespace-nowrap">
                      <Button
                        variant="ghost"
                        size="icon-sm"
                        disabled={!canWrite || idx === 0}
                        aria-label={t('models.rules.moveUp')}
                        onClick={() => void moveRule(idx, -1)}
                      >
                        <ArrowUp className="h-3.5 w-3.5" />
                      </Button>
                      <Button
                        variant="ghost"
                        size="icon-sm"
                        disabled={!canWrite || idx === rules.length - 1}
                        aria-label={t('models.rules.moveDown')}
                        onClick={() => void moveRule(idx, 1)}
                      >
                        <ArrowDown className="h-3.5 w-3.5" />
                      </Button>
                      <Button
                        variant="ghost"
                        size="icon-sm"
                        disabled={!canWrite}
                        aria-label={t('common.edit')}
                        onClick={() => openEdit(rule)}
                      >
                        <Pencil className="h-3.5 w-3.5" />
                      </Button>
                      <Button
                        variant="ghost"
                        size="icon-sm"
                        disabled={!canWrite}
                        aria-label={t('common.delete')}
                        onClick={() => setDeleteTarget(rule)}
                      >
                        <Trash2 className="h-3.5 w-3.5 text-destructive" />
                      </Button>
                    </TableCell>
                  </TableRow>
                ))}
              </TableBody>
            </Table>
          )}
        </CardContent>
      </Card>

      <Dialog open={editorOpen} onOpenChange={setEditorOpen}>
        <DialogContent className="max-h-[85vh] overflow-y-auto sm:max-w-2xl">
          <form onSubmit={(e) => void handleSubmit(e)}>
            <DialogHeader>
              <DialogTitle>{editing ? t('models.rules.editTitle') : t('models.rules.add')}</DialogTitle>
              <DialogDescription>{t('models.rules.dialogDesc')}</DialogDescription>
            </DialogHeader>

            <div className="space-y-4 py-4">
              <div className="flex items-center justify-between gap-4">
                <div className="flex-1 space-y-1.5">
                  <Label htmlFor="rule-name">{t('common.name')}</Label>
                  <Input
                    id="rule-name"
                    required
                    value={draft.name}
                    onChange={(e) => setDraft({ ...draft, name: e.target.value })}
                    placeholder={t('models.rules.namePlaceholder')}
                  />
                </div>
                <div className="flex items-center gap-2 pt-5">
                  <Switch
                    id="rule-enabled"
                    checked={draft.enabled}
                    onCheckedChange={(enabled) => setDraft({ ...draft, enabled })}
                  />
                  <Label htmlFor="rule-enabled">{t('common.active')}</Label>
                </div>
              </div>

              <div className="space-y-3 rounded-md border p-3">
                <div className="text-xs font-semibold uppercase tracking-wider text-muted-foreground">
                  {t('models.rules.conditions')}
                </div>
                <div className="grid gap-3 sm:grid-cols-2">
                  <div className="space-y-1.5">
                    <Label htmlFor="rule-models">{t('models.rules.modelPatterns')}</Label>
                    <Input
                      id="rule-models"
                      value={draft.modelPatterns}
                      placeholder="claude-*, gpt-5*"
                      onChange={(e) => setDraft({ ...draft, modelPatterns: e.target.value })}
                    />
                  </div>
                  <div className="space-y-1.5">
                    <Label htmlFor="rule-ua">{t('models.rules.userAgents')}</Label>
                    <Input
                      id="rule-ua"
                      value={draft.userAgents}
                      placeholder="claude-code, codex"
                      onChange={(e) => setDraft({ ...draft, userAgents: e.target.value })}
                    />
                  </div>
                  <div className="space-y-1.5">
                    <Label htmlFor="rule-emails">{t('models.rules.userEmails')}</Label>
                    <Input
                      id="rule-emails"
                      value={draft.userEmails}
                      placeholder="@acme.com, alice@corp.io"
                      onChange={(e) => setDraft({ ...draft, userEmails: e.target.value })}
                    />
                  </div>
                  <div className="space-y-1.5">
                    <Label htmlFor="rule-aux">{t('models.rules.auxiliaryLabel')}</Label>
                    <Select
                      value={draft.auxiliary}
                      onValueChange={(v) => setDraft({ ...draft, auxiliary: v as RuleFormDraft['auxiliary'] })}
                    >
                      <SelectTrigger id="rule-aux"><SelectValue /></SelectTrigger>
                      <SelectContent>
                        <SelectItem value="any">{t('models.rules.auxAny')}</SelectItem>
                        <SelectItem value="true">{t('models.rules.auxOnly')}</SelectItem>
                        <SelectItem value="false">{t('models.rules.nonAuxOnly')}</SelectItem>
                      </SelectContent>
                    </Select>
                  </div>
                </div>
                <div className="space-y-1.5">
                  <Label>{t('models.rules.clientTypes')}</Label>
                  <div className="flex flex-wrap gap-3">
                    {CLIENT_TYPES.map((ct) => {
                      const checked = draft.clientTypes.includes(ct);
                      return (
                        <label key={ct} className="flex items-center gap-1.5 text-xs">
                          <Checkbox
                            checked={checked}
                            onCheckedChange={(on) => setDraft({
                              ...draft,
                              clientTypes: on ? [...draft.clientTypes, ct] : draft.clientTypes.filter((x) => x !== ct),
                            })}
                          />
                          <span>{ct}</span>
                        </label>
                      );
                    })}
                  </div>
                </div>
                <div className="flex flex-wrap items-center gap-3">
                  <label className="flex items-center gap-2 text-xs">
                    <Checkbox
                      checked={draft.useTimeWindow}
                      onCheckedChange={(on) => setDraft({ ...draft, useTimeWindow: on === true })}
                    />
                    {t('models.rules.timeWindow')}
                  </label>
                  {draft.useTimeWindow && (
                    <div className="flex items-center gap-2 text-xs">
                      <Input
                        type="number"
                        min={0}
                        max={23}
                        className="h-8 w-20"
                        value={draft.startHour}
                        onChange={(e) => setDraft({ ...draft, startHour: e.target.value })}
                      />
                      <span>–</span>
                      <Input
                        type="number"
                        min={1}
                        max={24}
                        className="h-8 w-20"
                        value={draft.endHour}
                        onChange={(e) => setDraft({ ...draft, endHour: e.target.value })}
                      />
                      <span className="text-muted-foreground">UTC</span>
                    </div>
                  )}
                </div>
              </div>

              <div className="space-y-3 rounded-md border p-3">
                <div className="text-xs font-semibold uppercase tracking-wider text-muted-foreground">
                  {t('models.rules.actionsCol')}
                </div>
                <div className="grid gap-3 sm:grid-cols-2">
                  <div className="space-y-1.5">
                    <Label htmlFor="rule-rewrite">{t('models.rules.rewriteModel')}</Label>
                    <Input
                      id="rule-rewrite"
                      value={draft.rewriteModel}
                      placeholder="claude-haiku-4-5"
                      onChange={(e) => setDraft({ ...draft, rewriteModel: e.target.value })}
                    />
                  </div>
                  <div className="space-y-1.5">
                    <Label htmlFor="rule-effort">{t('models.rules.reasoningEffort')}</Label>
                    <Select
                      value={draft.reasoningEffort || '__none__'}
                      onValueChange={(v) => setDraft({ ...draft, reasoningEffort: v === '__none__' ? '' : v })}
                    >
                      <SelectTrigger id="rule-effort"><SelectValue /></SelectTrigger>
                      <SelectContent>
                        <SelectItem value="__none__">{t('models.rules.noOverride')}</SelectItem>
                        {REASONING_EFFORTS.map((level) => (
                          <SelectItem key={level} value={level}>{level}</SelectItem>
                        ))}
                      </SelectContent>
                    </Select>
                  </div>
                  <div className="space-y-1.5">
                    <Label htmlFor="rule-prefer">{t('models.rules.preferProviders')}</Label>
                    <Input
                      id="rule-prefer"
                      value={draft.preferProviders}
                      placeholder="anthropic-primary, openai"
                      onChange={(e) => setDraft({ ...draft, preferProviders: e.target.value })}
                    />
                  </div>
                  <div className="space-y-1.5">
                    <Label htmlFor="rule-exclude">{t('models.rules.excludeProviders')}</Label>
                    <Input
                      id="rule-exclude"
                      value={draft.excludeProviders}
                      placeholder="slow-relay"
                      onChange={(e) => setDraft({ ...draft, excludeProviders: e.target.value })}
                    />
                  </div>
                  <div className="space-y-1.5 sm:col-span-2">
                    <Label htmlFor="rule-reject">{t('models.rules.rejectMessage')}</Label>
                    <Input
                      id="rule-reject"
                      value={draft.rejectMessage}
                      placeholder={t('models.rules.rejectPlaceholder')}
                      onChange={(e) => setDraft({ ...draft, rejectMessage: e.target.value })}
                    />
                  </div>
                </div>
              </div>

              {formError && (
                <Alert variant="destructive">
                  <AlertDescription>{formError}</AlertDescription>
                </Alert>
              )}
            </div>

            <DialogFooter>
              <Button type="button" variant="outline" onClick={() => setEditorOpen(false)}>
                {t('common.cancel')}
              </Button>
              <Button type="submit" disabled={saving || !draft.name.trim()}>
                {saving ? t('common.saving') : t('common.save')}
              </Button>
            </DialogFooter>
          </form>
        </DialogContent>
      </Dialog>

      <ConfirmDialog
        open={deleteTarget !== null}
        onOpenChange={(open) => { if (!open) setDeleteTarget(null); }}
        title={t('common.delete')}
        description={t('models.rules.deleteConfirm', { name: deleteTarget?.name ?? '' })}
        variant="destructive"
        confirmLabel={t('common.delete')}
        onConfirm={() => void confirmDelete()}
      />
    </div>
  );
}
