import { useId, useState, type Ref } from 'react';
import { useTranslation } from 'react-i18next';
import { Search, Server } from 'lucide-react';
import { ThinkWatchMark } from '@/components/brand/think-watch-mark';
import { Button } from '@/components/ui/button';
import { DialogDescription, DialogFooter, DialogHeader, DialogTitle } from '@/components/ui/dialog';
import { Input } from '@/components/ui/input';
import { dialogLayout } from './dialog-layout';
import { PROVIDER_MARKS } from './provider-marks';
import { PROVIDER_PRESETS, type ProviderPreset } from './provider-presets';

const descriptionKeys: Record<ProviderPreset['id'], string> = {
  anthropic: 'providers.presetDescriptions.anthropic',
  openai: 'providers.presetDescriptions.openai',
  gemini: 'providers.presetDescriptions.gemini',
  deepseek: 'providers.presetDescriptions.deepseek',
  zai: 'providers.presetDescriptions.zai',
  bedrock: 'providers.presetDescriptions.bedrock',
  azure: 'providers.presetDescriptions.azure',
  openrouter: 'providers.presetDescriptions.openrouter',
  trustedrouter: 'providers.presetDescriptions.trustedrouter',
  thinkwatch: 'providers.presetDescriptions.thinkwatch',
  sub2api: 'providers.presetDescriptions.relay',
  newapi: 'providers.presetDescriptions.relay',
  custom: 'providers.presetDescriptions.custom',
};

export function ProviderPresetMark({ id }: { id: ProviderPreset['id'] }) {
  let mark;
  if (id === 'thinkwatch') {
    mark = <ThinkWatchMark className="size-5" />;
  } else if (id === 'custom') {
    mark = <Server className="size-4" />;
  } else if (id === 'sub2api' || id === 'newapi') {
    mark = id === 'sub2api' ? 'S' : 'N';
  } else {
    mark = (
      <svg viewBox="0 0 24 24" fill="currentColor" fillRule="evenodd" className="size-4">
        {PROVIDER_MARKS[id].map((path) => typeof path === 'string'
          ? <path key={path} d={path} />
          : <path key={path.d} d={path.d} fillOpacity={path.o} />)}
      </svg>
    );
  }

  return (
    <span aria-hidden="true" className="inline-flex size-8 shrink-0 items-center justify-center rounded-md border border-border/65 bg-muted/60 text-xs font-semibold text-foreground/85">
      {mark}
    </span>
  );
}

export function ProviderPicker({ searchRef, onPick, onCancel }: {
  searchRef: Ref<HTMLInputElement>;
  onPick: (preset: ProviderPreset) => void;
  onCancel: () => void;
}) {
  const { t } = useTranslation();
  const [query, setQuery] = useState('');
  const pickerId = useId();
  const groups = [
    { id: 'vendor', label: t('providers.presetGroups.vendor') },
    { id: 'platform', label: t('providers.presetGroups.platform') },
    { id: 'local', label: t('providers.presetGroups.local') },
  ];
  const terms = query.trim().toLowerCase().split(/\s+/).filter(Boolean);
  const matches = PROVIDER_PRESETS.map((preset) => ({
    preset,
    label: preset.id === 'custom' ? t('providers.customPreset') : preset.label,
    description: t(descriptionKeys[preset.id]),
  })).filter(({ preset, label, description }) => {
    const searchable = [label, description, preset.label, ...preset.keywords].join(' ').toLowerCase();
    return terms.every((term) => searchable.includes(term));
  });

  return (
    <>
      <DialogHeader className={dialogLayout.header + ' items-stretch gap-3 sm:flex-row sm:items-center sm:justify-between'}>
        <div className="min-w-0 space-y-1">
          <DialogTitle>{t('providers.addProvider')}</DialogTitle>
          <DialogDescription>{t('providers.dialogDescription')}</DialogDescription>
        </div>
        <div className="relative min-w-0 sm:w-52 sm:shrink-0">
          <Search aria-hidden="true" className="pointer-events-none absolute top-1/2 left-2.5 size-3.5 -translate-y-1/2 text-muted-foreground" />
          <Input
            ref={searchRef}
            type="search"
            className="h-8 pl-8"
            aria-label={t('providers.searchProviders')}
            placeholder={t('providers.searchProviders')}
            value={query}
            onChange={(event) => setQuery(event.target.value)}
            onKeyDown={(event) => {
              if (event.key !== 'Enter' || event.nativeEvent.isComposing) return;
              event.preventDefault();
              if (matches.length === 1) onPick(matches[0].preset);
            }}
          />
        </div>
      </DialogHeader>
      <div data-slot="provider-dialog-body" className={dialogLayout.body + ' space-y-4'}>
        {matches.length === 0 && <p role="status" className="py-4 text-center text-sm text-muted-foreground">{t('common.noResults')}</p>}
        {groups.map(({ id, label }) => {
          const items = matches.filter(({ preset }) => preset.group === id);
          if (!items.length) return null;
          const groupId = pickerId + '-' + id;
          return (
            <div key={id} role="group" aria-labelledby={groupId} className="space-y-2">
              <h3 id={groupId} className="text-xs font-medium text-muted-foreground">{label}</h3>
              <div className="grid gap-2 min-[380px]:grid-cols-2 sm:grid-cols-3">
                {items.map(({ preset, label, description }) => {
                  const labelId = pickerId + '-' + preset.id + '-name';
                  const descriptionId = pickerId + '-' + preset.id + '-description';
                  return (
                    <Button
                      key={preset.id}
                      type="button"
                      variant="outline"
                      aria-labelledby={labelId}
                      aria-describedby={descriptionId}
                      className="h-auto min-h-13 min-w-0 cursor-pointer justify-start gap-2.5 border-border/65 bg-card/50 px-2.5 py-2 text-left whitespace-normal hover:border-foreground/25 hover:bg-muted/70 dark:border-border/65 dark:bg-card/50 dark:hover:bg-muted/70"
                      onClick={() => onPick(preset)}
                    >
                      <ProviderPresetMark id={preset.id} />
                      <span className="flex min-w-0 flex-col gap-0.5">
                        <span id={labelId} className="font-medium leading-tight">{label}</span>
                        <span id={descriptionId} className="text-xs leading-tight font-normal text-muted-foreground">{description}</span>
                      </span>
                    </Button>
                  );
                })}
              </div>
            </div>
          );
        })}
      </div>
      <DialogFooter className={dialogLayout.footer}>
        <Button type="button" variant="outline" onClick={onCancel}>{t('common.cancel')}</Button>
      </DialogFooter>
    </>
  );
}
