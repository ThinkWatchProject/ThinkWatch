import { useTranslation } from 'react-i18next';
import { Button } from '@/components/ui/button';
import { Input } from '@/components/ui/input';
import { Label } from '@/components/ui/label';
import { Select, SelectContent, SelectItem, SelectTrigger, SelectValue } from '@/components/ui/select';

const periods = ['minute', 'hour', 'day', 'week', 'month'] as const;
const measures = ['requests', 'tokens', 'cost'] as const;
type Period = typeof periods[number];
type Measure = typeof measures[number];

export interface UsageLimit {
  per: Period;
  every?: number;
  requests?: number;
  tokens?: number;
  cost?: number;
  cache_reads?: boolean;
}

export interface LimitDraft {
  id: string;
  period: Period;
  every: string;
  measure: Measure;
  maximum: string;
  cacheReads: boolean;
}

export function usageDraft(limits: UsageLimit[] = []): LimitDraft[] {
  return limits.map((limit, index) => {
    const measure = measures.find((key) => limit[key] != null) ?? 'requests';
    return {
      id: String(index),
      period: limit.per,
      every: String(limit.every ?? 1),
      measure,
      maximum: String(limit[measure] ?? ''),
      cacheReads: limit.cache_reads ?? false,
    };
  });
}

function rollingMax(period: Period) {
  return period === 'minute' ? 60 : period === 'hour' ? 24 : null;
}

export function usageLimits(drafts: LimitDraft[]): UsageLimit[] | null {
  const limits: UsageLimit[] = [];
  for (const draft of drafts) {
    const limit = Number(draft.maximum);
    const valid = draft.measure === 'cost' ? Number.isFinite(limit) && limit >= 0.01
      : Number.isSafeInteger(limit) && limit > 0;
    const maxEvery = rollingMax(draft.period);
    const every = Number(draft.every);
    if (!valid || (maxEvery && (!Number.isInteger(every) || every < 1 || every > maxEvery))) return null;
    const cacheReads = draft.measure === 'tokens' && draft.cacheReads;
    if (limits.some((existing) => existing.per === draft.period && (existing.every ?? 1) === (maxEvery ? every : 1)
      && existing[draft.measure] != null && Boolean(existing.cache_reads) === cacheReads)) return null;
    limits.push({
      per: draft.period,
      ...(maxEvery && every !== 1 ? { every } : {}),
      [draft.measure]: limit,
      ...(cacheReads ? { cache_reads: true } : {}),
    });
  }
  return limits;
}

export function UsageLimitsFields({ id, drafts, onChange }: {
  id: string;
  drafts: LimitDraft[];
  onChange: (drafts: LimitDraft[]) => void;
}) {
  const { t } = useTranslation();
  const update = (row: LimitDraft, patch: Partial<LimitDraft>) =>
    onChange(drafts.map((draft) => draft.id === row.id ? { ...row, ...patch } : draft));
  return (
    <fieldset className="space-y-3">
      <legend className="text-sm font-medium">{t('providers.usageLimits')}</legend>
      {drafts.length > 0 && <p className="text-xs text-muted-foreground">{t('providers.usageCalendarUtc')}</p>}
      {drafts.map((row) => {
        const prefix = `${id}-limit-${row.id}`;
        return (
          <div key={row.id} className="grid grid-cols-2 gap-2 rounded-md border p-3">
            <div className="space-y-2">
              <Label htmlFor={`${prefix}-measure`}>{t('providers.usageMeasure')}</Label>
              <Select value={row.measure} onValueChange={(value) => update(row, { measure: value as Measure })}>
                <SelectTrigger id={`${prefix}-measure`}><SelectValue /></SelectTrigger>
                <SelectContent>
                  {measures.map((measure) => <SelectItem key={measure} value={measure}>{t(`providers.usageMeasures.${measure}`)}</SelectItem>)}
                </SelectContent>
              </Select>
            </div>
            <div className="space-y-2">
              <Label htmlFor={`${prefix}-max`}>{t('providers.usageMaximum')}</Label>
              <Input id={`${prefix}-max`} inputMode={row.measure === 'cost' ? 'decimal' : 'numeric'}
                value={row.maximum} onChange={(event) => update(row, { maximum: event.target.value })} />
            </div>
            <div className="space-y-2">
              <Label htmlFor={`${prefix}-period`}>{t('providers.usagePeriod')}</Label>
              <Select value={row.period} onValueChange={(value) => update(row, { period: value as Period, every: '1' })}>
                <SelectTrigger id={`${prefix}-period`}><SelectValue /></SelectTrigger>
                <SelectContent>
                  {periods.map((period) => <SelectItem key={period} value={period}>{t(`providers.usagePeriods.${period}`)}</SelectItem>)}
                </SelectContent>
              </Select>
            </div>
            {rollingMax(row.period) && (
              <div className="space-y-2">
                <Label htmlFor={`${prefix}-every`}>{t('providers.usageEvery')}</Label>
                <Input id={`${prefix}-every`} inputMode="numeric" value={row.every}
                  onChange={(event) => update(row, { every: event.target.value })} />
              </div>
            )}
            {row.measure === 'tokens' && (
              <label className="col-span-2 flex items-center gap-2 text-sm">
                <input type="checkbox" checked={row.cacheReads} onChange={(event) => update(row, { cacheReads: event.target.checked })} />
                {t('providers.usageCacheReads')}
              </label>
            )}
            <div className="col-span-2">
              <Button type="button" size="sm" variant="ghost" onClick={() => onChange(drafts.filter((draft) => draft.id !== row.id))}>
                {t('providers.removeUsageLimit')}
              </Button>
            </div>
          </div>
        );
      })}
      {usageLimits(drafts) === null && <p className="text-sm text-destructive">{t('providers.invalidUsageLimit')}</p>}
      <Button type="button" size="sm" variant="outline" onClick={() => onChange([...drafts, {
        id: crypto.randomUUID(), period: 'hour', every: '1', measure: 'requests', maximum: '', cacheReads: false,
      }])}>{t('providers.addUsageLimit')}</Button>
    </fieldset>
  );
}
