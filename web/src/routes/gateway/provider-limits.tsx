import { useTranslation } from 'react-i18next';
import { Button } from '@/components/ui/button';
import { Checkbox } from '@/components/ui/checkbox';
import { Input } from '@/components/ui/input';
import { Label } from '@/components/ui/label';
import { Select, SelectContent, SelectItem, SelectTrigger, SelectValue } from '@/components/ui/select';

import { measures, periods, rollingMax, usageLimits, validEvery, validMaximum, type LimitDraft } from './provider-options-draft';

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
              <Select value={row.measure} onValueChange={(value) => update(row, { measure: value as LimitDraft['measure'] })}>
                <SelectTrigger id={`${prefix}-measure`}><SelectValue /></SelectTrigger>
                <SelectContent>
                  {measures.map((measure) => <SelectItem key={measure} value={measure}>{t(`providers.usageMeasures.${measure}`)}</SelectItem>)}
                </SelectContent>
              </Select>
            </div>
            <div className="space-y-2">
              <Label htmlFor={`${prefix}-max`}>{t('providers.usageMaximum')}</Label>
              <Input id={`${prefix}-max`} inputMode={row.measure === 'cost' ? 'decimal' : 'numeric'}
                aria-invalid={!validMaximum(row.measure, Number(row.maximum))}
                value={row.maximum} onChange={(event) => update(row, { maximum: event.target.value })} />
            </div>
            <div className="space-y-2">
              <Label htmlFor={`${prefix}-period`}>{t('providers.usagePeriod')}</Label>
              <Select value={row.period} onValueChange={(value) => update(row, { period: value as LimitDraft['period'], every: '1' })}>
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
                  aria-invalid={!validEvery(rollingMax(row.period), Number(row.every))}
                  onChange={(event) => update(row, { every: event.target.value })} />
              </div>
            )}
            {row.measure === 'tokens' && (
              <div className="col-span-2 flex items-center gap-2">
                <Checkbox
                  id={`${prefix}-cache-reads`}
                  checked={row.cacheReads}
                  onCheckedChange={(checked) => update(row, { cacheReads: checked === true })}
                />
                <Label htmlFor={`${prefix}-cache-reads`} className="font-normal">
                  {t('providers.usageCacheReads')}
                </Label>
              </div>
            )}
            <div className="col-span-2">
              <Button type="button" size="sm" variant="ghost" onClick={() => onChange(drafts.filter((draft) => draft.id !== row.id))}>
                {t('providers.removeUsageLimit')}
              </Button>
            </div>
          </div>
        );
      })}
      {usageLimits(drafts) === null && (
        <p tabIndex={-1} aria-invalid="true" className="text-sm text-destructive">{t('providers.invalidUsageLimit')}</p>
      )}
      <Button type="button" size="sm" variant="outline" onClick={() => onChange([...drafts, {
        id: crypto.randomUUID(), period: 'hour', every: '1', measure: 'requests', maximum: '', cacheReads: false,
      }])}>{t('providers.addUsageLimit')}</Button>
    </fieldset>
  );
}
