import { useState, type FormEvent } from 'react';
import { useTranslation } from 'react-i18next';
import { useQuery, useQueryClient } from '@tanstack/react-query';
import { toast } from 'sonner';
import { api, apiPatch } from '@/lib/api';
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
import { Select, SelectContent, SelectItem, SelectTrigger, SelectValue } from '@/components/ui/select';
import type { ModelDiscoveryConfig } from '@/routes/admin/settings/ModelDiscoverySettings';
import { getSettingValue, type SettingEntry } from '@/routes/admin/settings/types';

export function AddToAliasDialog({
  open,
  modelId,
  onClose,
}: {
  open: boolean;
  modelId: string | null;
  onClose: () => void;
}) {
  const { t } = useTranslation();
  const queryClient = useQueryClient();
  const [mode, setMode] = useState<'new' | 'existing'>('new');
  const [existingName, setExistingName] = useState('');
  const [newName, setNewName] = useState('');
  const [saving, setSaving] = useState(false);
  const [error, setError] = useState('');

  const settingsQuery = useQuery({
    queryKey: ['admin', 'settings', 'model-discovery-shortcut'],
    queryFn: ({ signal }) => api<Record<string, SettingEntry[]>>('/api/admin/settings', { signal }),
    enabled: open,
  });

  const currentConfig: ModelDiscoveryConfig = (() => {
    // GET /api/admin/settings 按分类返回 Record<string, SettingEntry[]>
    const raw = settingsQuery.data
      ? getSettingValue(settingsQuery.data, 'gateway', 'model_discovery')
      : undefined;
    if (raw && typeof raw === 'object') {
      return raw as ModelDiscoveryConfig;
    }
    return {};
  })();
  const aliasNames = Object.keys(currentConfig.aliases ?? {});

  async function handleSubmit(e: FormEvent) {
    e.preventDefault();
    if (!modelId) return;
    setError('');
    const targetAlias = mode === 'existing' ? existingName : newName.trim();
    if (!targetAlias) {
      setError(t('models.addToAlias.nameRequired'));
      return;
    }

    const aliases = { ...(currentConfig.aliases ?? {}) };
    const existing = aliases[targetAlias];
    if (existing) {
      if (existing.targets.includes(modelId)) {
        toast.info(t('models.addToAlias.alreadyMember', { alias: targetAlias }));
        onClose();
        return;
      }
      aliases[targetAlias] = {
        ...existing,
        targets: [...existing.targets, modelId],
      };
    } else {
      aliases[targetAlias] = { targets: [modelId], hide_original: false };
    }

    const nextConfig: ModelDiscoveryConfig = {
      ...currentConfig,
      aliases,
    };

    setSaving(true);
    try {
      await apiPatch('/api/admin/settings', {
        settings: { 'gateway.model_discovery': nextConfig },
        expected: { 'gateway.model_discovery': currentConfig },
      });
      toast.success(t('models.addToAlias.saved', { model: modelId, alias: targetAlias }));
      setNewName('');
      await queryClient.invalidateQueries({ queryKey: ['admin', 'settings'] });
      onClose();
    } catch (err) {
      setError(err instanceof Error ? err.message : t('common.error'));
    } finally {
      setSaving(false);
    }
  }

  return (
    <Dialog open={open} onOpenChange={(o) => !o && onClose()}>
      <DialogContent className="sm:max-w-md">
        <form onSubmit={(e) => void handleSubmit(e)}>
          <DialogHeader>
            <DialogTitle>{t('models.addToAlias.title')}</DialogTitle>
            <DialogDescription className="font-mono">{modelId ?? ''}</DialogDescription>
          </DialogHeader>
          <div className="space-y-4 py-4">
            {aliasNames.length > 0 && (
              <div className="space-y-1.5">
                <Label>{t('models.addToAlias.modeLabel')}</Label>
                <Select value={mode} onValueChange={(v) => setMode(v as 'new' | 'existing')}>
                  <SelectTrigger><SelectValue /></SelectTrigger>
                  <SelectContent>
                    <SelectItem value="existing">{t('models.addToAlias.modeExisting')}</SelectItem>
                    <SelectItem value="new">{t('models.addToAlias.modeNew')}</SelectItem>
                  </SelectContent>
                </Select>
              </div>
            )}
            {mode === 'existing' && aliasNames.length > 0 ? (
              <div className="space-y-1.5">
                <Label htmlFor="alias-pick">{t('settings.modelDiscovery.aliasName')}</Label>
                <Select value={existingName} onValueChange={setExistingName}>
                  <SelectTrigger id="alias-pick">
                    <SelectValue placeholder={t('models.addToAlias.selectAlias')} />
                  </SelectTrigger>
                  <SelectContent>
                    {aliasNames.map((name) => (
                      <SelectItem key={name} value={name}>{name}</SelectItem>
                    ))}
                  </SelectContent>
                </Select>
              </div>
            ) : (
              <div className="space-y-1.5">
                <Label htmlFor="alias-new-name">{t('settings.modelDiscovery.aliasName')}</Label>
                <Input
                  id="alias-new-name"
                  value={newName}
                  placeholder="fast / coding"
                  onChange={(e) => setNewName(e.target.value)}
                />
              </div>
            )}
            {error && (
              <Alert variant="destructive">
                <AlertDescription>{error}</AlertDescription>
              </Alert>
            )}
          </div>
          <DialogFooter>
            <Button type="button" variant="outline" onClick={onClose}>
              {t('common.cancel')}
            </Button>
            <Button type="submit" disabled={saving || settingsQuery.isPending}>
              {saving ? t('common.saving') : t('common.save')}
            </Button>
          </DialogFooter>
        </form>
      </DialogContent>
    </Dialog>
  );
}
