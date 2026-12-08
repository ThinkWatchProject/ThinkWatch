import { useMemo, useState } from 'react';
import { useTranslation } from 'react-i18next';
import { Check, ChevronsUpDown, KeyRound, Search, X } from 'lucide-react';
import { Button } from '@/components/ui/button';
import { Badge } from '@/components/ui/badge';
import { Input } from '@/components/ui/input';
import { Popover, PopoverContent, PopoverTrigger } from '@/components/ui/popover';
import type { AnalyticsKeyOption } from '@/hooks/use-analytics-keys';
import { cn } from '@/lib/utils';

interface ApiKeyFilterProps {
  keys: AnalyticsKeyOption[];
  value: string;
  onChange: (apiKeyId: string) => void;
  className?: string;
}

export function ApiKeyFilter({ keys, value, onChange, className }: ApiKeyFilterProps) {
  const { t } = useTranslation();
  const [open, setOpen] = useState(false);
  const [search, setSearch] = useState('');

  const selected = useMemo(
    () => keys.find((k) => k.id === value || k.lineage_id === value) ?? null,
    [keys, value],
  );

  const filtered = useMemo(() => {
    const q = search.trim().toLowerCase();
    if (!q) return keys;
    return keys.filter((k) => {
      const hay = [k.name, k.key_prefix, k.user_email ?? '', k.cost_center ?? '', k.id]
        .join(' ')
        .toLowerCase();
      return hay.includes(q);
    });
  }, [keys, search]);

  if (keys.length === 0 && !value) return null;

  const triggerText = selected
    ? `${selected.name} (${selected.key_prefix}…)`
    : value
      ? `${value.slice(0, 8)}…`
      : t('analytics.allApiKeys');

  return (
    <div className={cn('flex items-center gap-2', className)}>
      <span className="text-sm text-muted-foreground whitespace-nowrap">
        {t('analytics.apiKeyFilter')}
      </span>
      <Popover open={open} onOpenChange={setOpen}>
        <PopoverTrigger asChild>
          <Button
            variant="outline"
            size="sm"
            role="combobox"
            aria-expanded={open}
            aria-label={t('analytics.apiKeyFilter')}
            className="w-56 justify-between gap-1.5 font-normal"
          >
            <span className="flex min-w-0 items-center gap-1.5 truncate">
              <KeyRound className="h-3.5 w-3.5 shrink-0 text-muted-foreground" />
              <span className="truncate">{triggerText}</span>
            </span>
            <span className="flex shrink-0 items-center gap-0.5">
              {value && (
                <span
                  role="button"
                  tabIndex={0}
                  aria-label={t('analytics.clearApiKey')}
                  className="rounded p-0.5 text-muted-foreground hover:bg-accent hover:text-foreground"
                  onClick={(e) => {
                    e.stopPropagation();
                    onChange('');
                  }}
                  onKeyDown={(e) => {
                    if (e.key === 'Enter' || e.key === ' ') {
                      e.preventDefault();
                      e.stopPropagation();
                      onChange('');
                    }
                  }}
                >
                  <X className="h-3 w-3" />
                </span>
              )}
              <ChevronsUpDown className="h-3.5 w-3.5 text-muted-foreground" />
            </span>
          </Button>
        </PopoverTrigger>
        <PopoverContent align="end" className="w-72 p-0">
          <div className="flex items-center border-b px-2.5 py-2">
            <Search className="mr-2 h-3.5 w-3.5 shrink-0 text-muted-foreground" />
            <Input
              value={search}
              onChange={(e) => setSearch(e.target.value)}
              placeholder={t('analytics.searchApiKeys')}
              className="h-7 border-0 bg-transparent p-0 text-xs shadow-none focus-visible:ring-0"
            />
          </div>
          <div className="max-h-64 overflow-y-auto p-1">
            <button
              type="button"
              onClick={() => {
                onChange('');
                setOpen(false);
              }}
              className={cn(
                'flex w-full items-center justify-between rounded-sm px-2 py-1.5 text-left text-xs hover:bg-accent',
                !value && 'bg-accent/60 font-medium',
              )}
            >
              <span>{t('analytics.allApiKeys')}</span>
              {!value && <Check className="h-3.5 w-3.5 text-primary" />}
            </button>
            {filtered.length === 0 ? (
              <div className="px-2 py-4 text-center text-xs text-muted-foreground">
                {t('analytics.noMatchingApiKeys')}
              </div>
            ) : (
              filtered.map((k) => {
                const isSelected = value === k.id || value === k.lineage_id;
                const inactive = !k.is_active || k.archived || !!k.disabled_reason;
                return (
                  <button
                    key={k.id}
                    type="button"
                    onClick={() => {
                      onChange(k.id);
                      setOpen(false);
                    }}
                    className={cn(
                      'flex w-full items-start justify-between gap-2 rounded-sm px-2 py-1.5 text-left text-xs hover:bg-accent',
                      isSelected && 'bg-accent/60',
                    )}
                  >
                    <div className="min-w-0 flex-1 space-y-0.5">
                      <div className="flex items-center gap-1.5">
                        <span className="truncate font-medium">{k.name}</span>
                        {inactive && (
                          <Badge variant="secondary" className="px-1 py-0 text-[10px]">
                            {t('analytics.inactiveKeyTag')}
                          </Badge>
                        )}
                      </div>
                      <div className="flex items-center gap-1.5 text-[11px] text-muted-foreground">
                        <code className="font-mono">{k.key_prefix}…</code>
                        {k.user_email && <span className="truncate">· {k.user_email}</span>}
                      </div>
                    </div>
                    {isSelected && <Check className="mt-0.5 h-3.5 w-3.5 shrink-0 text-primary" />}
                  </button>
                );
              })
            )}
          </div>
        </PopoverContent>
      </Popover>
    </div>
  );
}
