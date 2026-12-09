import { useId, useMemo, useState, type FormEvent } from 'react';
import { useTranslation } from 'react-i18next';
import { useQuery } from '@tanstack/react-query';
import { AlertCircle, ArrowDown, ArrowUp, Plus, Trash2, X } from 'lucide-react';
import { toast } from 'sonner';
import { useResetOnChange } from '@/hooks/use-reset-on-change';
import { ComboboxInput } from '@/components/combobox-input';
import { Alert, AlertDescription } from '@/components/ui/alert';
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
import {
  Select,
  SelectContent,
  SelectItem,
  SelectTrigger,
  SelectValue,
} from '@/components/ui/select';
import { api, ApiError } from '@/lib/api';
import {
  fetchModelDiscovery,
  saveModelDiscovery,
  validateAliasDraft,
  withDeletedAlias,
  withUpsertedAlias,
  type AliasValidationError,
  type ModelDiscoveryConfig,
} from './discovery';

export type AliasDialogMode =
  | { kind: 'create' }
  | { kind: 'edit'; name: string }
  | { kind: 'attach'; modelId: string };

/**
 * 统一的模型别名编辑弹窗，覆盖「页头新建别名」「目录/抽屉编辑别名」「模型行加入别名」三个入口。
 * 所有写操作均走 `/api/admin/models/discovery` 的 CAS 乐观锁即改即存。
 */
export function AliasEditorDialog({
  mode,
  discovery,
  onClose,
  onSaved,
}: {
  mode: AliasDialogMode | null;
  discovery: ModelDiscoveryConfig;
  onClose: () => void;
  onSaved: (next: ModelDiscoveryConfig) => Promise<void> | void;
}) {
  const { t } = useTranslation();
  const baseId = useId();
  const open = mode !== null;

  const aliases = useMemo(() => discovery.aliases ?? {}, [discovery.aliases]);
  const existingAliasNames = useMemo(() => Object.keys(aliases).sort(), [aliases]);

  const initialForMode = (m: AliasDialogMode | null) => {
    if (!m) {
      return { attachMode: 'new' as const, selectedExisting: '', name: '', targets: [''], hideOriginal: false };
    }
    if (m.kind === 'edit') {
      const current = aliases[m.name];
      return {
        attachMode: 'new' as const,
        selectedExisting: '',
        name: m.name,
        targets: current?.targets?.length ? [...current.targets] : [''],
        hideOriginal: Boolean(current?.hide_original),
      };
    }
    if (m.kind === 'attach') {
      return {
        attachMode: (existingAliasNames.length > 0 ? 'existing' : 'new') as 'new' | 'existing',
        selectedExisting: existingAliasNames[0] ?? '',
        name: '',
        targets: [m.modelId],
        hideOriginal: false,
      };
    }
    return { attachMode: 'new' as const, selectedExisting: '', name: '', targets: [''], hideOriginal: false };
  };

  const init = initialForMode(mode);
  const [attachMode, setAttachMode] = useState<'new' | 'existing'>(init.attachMode);
  const [selectedExisting, setSelectedExisting] = useState(init.selectedExisting);
  const [name, setName] = useState(init.name);
  const [targets, setTargets] = useState<string[]>(init.targets);
  const [hideOriginal, setHideOriginal] = useState(init.hideOriginal);
  const [saving, setSaving] = useState(false);
  const [error, setError] = useState('');
  const [conflict, setConflict] = useState(false);

  const modelIdsQuery = useQuery({
    queryKey: ['admin', 'models', 'ids'],
    queryFn: ({ signal }) => api<{ model_id: string }[]>('/api/admin/models/ids', { signal }),
    enabled: open,
  });
  const modelOptions = useMemo(
    () => (modelIdsQuery.data ?? []).map((row) => row.model_id),
    [modelIdsQuery.data],
  );
  const existingModelSet = useMemo(() => new Set(modelOptions), [modelOptions]);

  const resetKey = mode
    ? mode.kind === 'edit'
      ? `edit:${mode.name}`
      : mode.kind === 'attach'
        ? `attach:${mode.modelId}`
        : 'create'
    : 'closed';

  useResetOnChange(resetKey, () => {
    if (!mode) return;
    const next = initialForMode(mode);
    setError('');
    setConflict(false);
    setAttachMode(next.attachMode);
    setSelectedExisting(next.selectedExisting);
    setName(next.name);
    setTargets(next.targets);
    setHideOriginal(next.hideOriginal);
  });

  const isAttachExisting =
    mode?.kind === 'attach' && attachMode === 'existing' && existingAliasNames.length > 0;
  const effectivePreviousName =
    mode?.kind === 'edit'
      ? mode.name
      : isAttachExisting
        ? selectedExisting
        : undefined;

  const effectiveDraft = useMemo(() => {
    if (isAttachExisting && mode?.kind === 'attach') {
      const existing = aliases[selectedExisting];
      const baseTargets = existing?.targets ?? [];
      const mergedTargets = baseTargets.includes(mode.modelId)
        ? baseTargets
        : [...baseTargets, mode.modelId];
      return {
        name: selectedExisting,
        targets: mergedTargets,
        hide_original: Boolean(existing?.hide_original),
        alreadyIncluded: baseTargets.includes(mode.modelId),
      };
    }
    return {
      name,
      targets,
      hide_original: hideOriginal,
      alreadyIncluded: false,
    };
  }, [aliases, hideOriginal, isAttachExisting, mode, name, selectedExisting, targets]);

  const validationError: AliasValidationError | null = useMemo(() => {
    if (!open) return null;
    if (isAttachExisting && !selectedExisting) return 'empty_name';
    return validateAliasDraft(
      {
        previousName: effectivePreviousName,
        name: effectiveDraft.name,
        targets: effectiveDraft.targets,
      },
      existingModelSet,
      aliases,
    );
  }, [aliases, effectiveDraft, effectivePreviousName, existingModelSet, isAttachExisting, open, selectedExisting]);

  const validationMessage = (code: AliasValidationError | null): string => {
    switch (code) {
      case 'empty_name':
        return t('models.aliases.errors.nameRequired');
      case 'invalid_name':
        return t('models.aliases.errors.invalidName');
      case 'name_collision':
        return t('models.aliases.errors.nameCollision');
      case 'alias_collision':
        return t('models.aliases.errors.aliasCollision');
      case 'empty_targets':
      case 'invalid_target':
        return t('models.aliases.errors.invalidTarget');
      case 'too_many_targets':
        return t('models.aliases.errors.tooManyTargets');
      case 'duplicate_target':
        return t('models.aliases.errors.duplicateTarget');
      case 'alias_target':
        return t('models.aliases.errors.aliasTarget');
      default:
        return '';
    }
  };

  const updateTarget = (index: number, value: string) => {
    const next = [...targets];
    next[index] = value;
    setTargets(next);
  };

  const moveTarget = (index: number, delta: number) => {
    const next = [...targets];
    const [item] = next.splice(index, 1);
    next.splice(index + delta, 0, item);
    setTargets(next);
  };

  const removeTarget = (index: number) => {
    if (targets.length <= 1) return;
    setTargets(targets.filter((_, idx) => idx !== index));
  };

  const handleSubmit = async (e: FormEvent) => {
    e.preventDefault();
    if (!mode) return;
    setError('');
    setConflict(false);

    if (effectiveDraft.alreadyIncluded && mode.kind === 'attach') {
      toast.info(t('models.aliases.alreadyMember', { alias: selectedExisting }));
      onClose();
      return;
    }
    if (validationError) {
      setError(validationMessage(validationError));
      return;
    }

    const nextConfig = withUpsertedAlias(discovery, {
      previousName: effectivePreviousName,
      name: effectiveDraft.name,
      targets: effectiveDraft.targets,
      hide_original: effectiveDraft.hide_original,
    });

    setSaving(true);
    try {
      const saved = await saveModelDiscovery(nextConfig, discovery);
      toast.success(
        mode.kind === 'attach'
          ? t('models.aliases.attachedToast', {
              model: mode.modelId,
              alias: effectiveDraft.name.trim(),
            })
          : mode.kind === 'edit'
            ? t('models.aliases.updatedToast', { alias: effectiveDraft.name.trim() })
            : t('models.aliases.createdToast', { alias: effectiveDraft.name.trim() }),
      );
      await onSaved(saved);
      onClose();
    } catch (err) {
      if (err instanceof ApiError && err.status === 409) {
        setConflict(true);
        setError(t('models.aliases.conflict'));
      } else {
        setError(err instanceof Error ? err.message : t('common.error'));
      }
    } finally {
      setSaving(false);
    }
  };

  const handleDelete = async () => {
    if (mode?.kind !== 'edit') return;
    setError('');
    setConflict(false);
    setSaving(true);
    try {
      const nextConfig = withDeletedAlias(discovery, mode.name);
      const saved = await saveModelDiscovery(nextConfig, discovery);
      toast.success(t('models.aliases.deletedToast', { alias: mode.name }));
      await onSaved(saved);
      onClose();
    } catch (err) {
      if (err instanceof ApiError && err.status === 409) {
        setConflict(true);
        setError(t('models.aliases.conflict'));
      } else {
        setError(err instanceof Error ? err.message : t('common.error'));
      }
    } finally {
      setSaving(false);
    }
  };

  const handleReload = async () => {
    setSaving(true);
    try {
      const latest = await fetchModelDiscovery();
      await onSaved(latest);
      setConflict(false);
      setError('');
      if (mode?.kind === 'edit') {
        const refreshed = latest.aliases?.[mode.name];
        if (!refreshed) {
          onClose();
          return;
        }
        setTargets(refreshed.targets.length ? [...refreshed.targets] : ['']);
        setHideOriginal(Boolean(refreshed.hide_original));
      }
    } catch (err) {
      setError(err instanceof Error ? err.message : t('common.error'));
    } finally {
      setSaving(false);
    }
  };

  const title =
    mode?.kind === 'edit'
      ? t('models.aliases.editTitle')
      : mode?.kind === 'attach'
        ? t('models.aliases.attachTitle')
        : t('models.aliases.createTitle');

  return (
    <Dialog open={open} onOpenChange={(o) => !o && !saving && onClose()}>
      <DialogContent className="sm:max-w-lg">
        <form onSubmit={(e) => void handleSubmit(e)}>
          <DialogHeader>
            <DialogTitle>{title}</DialogTitle>
            <DialogDescription>
              {mode?.kind === 'attach' ? (
                <span className="font-mono">{mode.modelId}</span>
              ) : (
                t('models.aliases.dialogHint')
              )}
            </DialogDescription>
          </DialogHeader>

          <div className="space-y-4 py-4">
            {mode?.kind === 'attach' && existingAliasNames.length > 0 && (
              <div className="space-y-1.5">
                <Label htmlFor={`${baseId}-attach-mode`}>{t('models.aliases.attachMode')}</Label>
                <Select
                  value={attachMode}
                  onValueChange={(v) => setAttachMode(v as 'new' | 'existing')}
                >
                  <SelectTrigger id={`${baseId}-attach-mode`}>
                    <SelectValue />
                  </SelectTrigger>
                  <SelectContent>
                    <SelectItem value="existing">{t('models.aliases.modeExisting')}</SelectItem>
                    <SelectItem value="new">{t('models.aliases.modeNew')}</SelectItem>
                  </SelectContent>
                </Select>
              </div>
            )}

            {isAttachExisting ? (
              <div className="space-y-3">
                <div className="space-y-1.5">
                  <Label htmlFor={`${baseId}-pick-alias`}>{t('models.aliases.nameLabel')}</Label>
                  <Select value={selectedExisting} onValueChange={setSelectedExisting}>
                    <SelectTrigger id={`${baseId}-pick-alias`}>
                      <SelectValue placeholder={t('models.aliases.selectExisting')} />
                    </SelectTrigger>
                    <SelectContent>
                      {existingAliasNames.map((aliasName) => (
                        <SelectItem key={aliasName} value={aliasName}>
                          {aliasName}
                        </SelectItem>
                      ))}
                    </SelectContent>
                  </Select>
                </div>
                {selectedExisting && (
                  <div className="rounded-md border bg-muted/20 p-3 space-y-1.5 text-xs">
                    <div className="font-medium text-muted-foreground">
                      {t('models.aliases.previewOrder')}
                    </div>
                    <ol className="space-y-1 font-mono">
                      {effectiveDraft.targets.map((target, idx) => (
                        <li key={target} className="flex items-center gap-2">
                          <span className="text-muted-foreground">{idx + 1}.</span>
                          <span
                            className={
                              mode?.kind === 'attach' && target === mode.modelId
                                ? 'font-semibold text-primary'
                                : undefined
                            }
                          >
                            {target}
                          </span>
                        </li>
                      ))}
                    </ol>
                  </div>
                )}
              </div>
            ) : (
              <>
                <div className="space-y-1.5">
                  <Label htmlFor={`${baseId}-alias-name`}>{t('models.aliases.nameLabel')}</Label>
                  <Input
                    id={`${baseId}-alias-name`}
                    maxLength={256}
                    value={name}
                    placeholder="fast / coding"
                    onChange={(e) => setName(e.target.value)}
                    disabled={saving}
                    required
                  />
                </div>

                <div className="space-y-2">
                  <div className="flex items-center justify-between gap-2">
                    <Label htmlFor={`${baseId}-target-0`}>{t('models.aliases.targetsLabel')}</Label>
                    <Button
                      type="button"
                      variant="outline"
                      size="sm"
                      className="h-7 text-xs"
                      disabled={saving || targets.length >= 16}
                      onClick={() => setTargets([...targets, ''])}
                    >
                      <Plus className="h-3.5 w-3.5" />
                      {t('models.aliases.addTarget')}
                    </Button>
                  </div>
                  <p className="text-xs text-muted-foreground">
                    {t('models.aliases.targetsHint')}
                  </p>
                  <div className="space-y-2">
                    {targets.map((target, idx) => (
                      <div key={idx} className="flex items-center gap-1.5">
                        <span className="w-5 text-xs font-mono text-muted-foreground">
                          {idx + 1}.
                        </span>
                        <div className="min-w-0 flex-1">
                          <ComboboxInput
                            id={`${baseId}-target-${idx}`}
                            value={target}
                            options={modelOptions}
                            loading={modelIdsQuery.isLoading}
                            loadingText={t('common.loading')}
                            placeholder={t('models.aliases.targetPlaceholder')}
                            optionClassName="font-mono text-xs"
                            onChange={(val) => updateTarget(idx, val)}
                          />
                        </div>
                        {targets.length > 1 && (
                          <>
                            <Button
                              type="button"
                              variant="ghost"
                              size="icon"
                              className="h-8 w-8"
                              disabled={saving || idx === 0}
                              aria-label={t('models.aliases.moveUp')}
                              onClick={() => moveTarget(idx, -1)}
                            >
                              <ArrowUp className="h-3.5 w-3.5" />
                            </Button>
                            <Button
                              type="button"
                              variant="ghost"
                              size="icon"
                              className="h-8 w-8"
                              disabled={saving || idx === targets.length - 1}
                              aria-label={t('models.aliases.moveDown')}
                              onClick={() => moveTarget(idx, 1)}
                            >
                              <ArrowDown className="h-3.5 w-3.5" />
                            </Button>
                            <Button
                              type="button"
                              variant="ghost"
                              size="icon"
                              className="h-8 w-8"
                              disabled={saving}
                              aria-label={t('common.remove')}
                              onClick={() => removeTarget(idx)}
                            >
                              <X className="h-3.5 w-3.5" />
                            </Button>
                          </>
                        )}
                      </div>
                    ))}
                  </div>
                </div>

                <div className="flex items-start gap-2 pt-1">
                  <Checkbox
                    id={`${baseId}-hide-original`}
                    checked={hideOriginal}
                    disabled={saving}
                    onCheckedChange={(checked) => setHideOriginal(checked === true)}
                  />
                  <div className="space-y-0.5 leading-none">
                    <Label htmlFor={`${baseId}-hide-original`}>
                      {t('models.aliases.hideOriginal')}
                    </Label>
                    <p className="text-xs text-muted-foreground">
                      {t('models.aliases.hideOriginalHint')}
                    </p>
                  </div>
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
                      disabled={saving}
                      onClick={() => void handleReload()}
                    >
                      {t('models.aliases.reloadLatest')}
                    </Button>
                  )}
                </AlertDescription>
              </Alert>
            )}
          </div>

          <DialogFooter className="gap-2 sm:justify-between">
            <div>
              {mode?.kind === 'edit' && (
                <Button
                  type="button"
                  variant="ghost"
                  className="text-destructive hover:text-destructive"
                  disabled={saving}
                  onClick={() => void handleDelete()}
                >
                  <Trash2 className="h-4 w-4" />
                  {t('common.delete')}
                </Button>
              )}
            </div>
            <div className="flex items-center gap-2">
              <Button type="button" variant="outline" disabled={saving} onClick={onClose}>
                {t('common.cancel')}
              </Button>
              <Button type="submit" disabled={saving || conflict}>
                {saving ? t('common.saving') : t('common.save')}
              </Button>
            </div>
          </DialogFooter>
        </form>
      </DialogContent>
    </Dialog>
  );
}
