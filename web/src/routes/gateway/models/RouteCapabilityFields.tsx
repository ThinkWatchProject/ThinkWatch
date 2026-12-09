import { useId } from 'react';
import { useTranslation } from 'react-i18next';
import { RotateCcw } from 'lucide-react';
import { Button } from '@/components/ui/button';
import { Checkbox } from '@/components/ui/checkbox';
import { Input } from '@/components/ui/input';
import { Label } from '@/components/ui/label';
import {
  Select,
  SelectContent,
  SelectItem,
  SelectTrigger,
  SelectValue,
} from '@/components/ui/select';
import {
  isEmptyModelSpec,
  REASONING_EFFORT_LEVELS,
  type ModelSpec,
  type ReasoningEffortLevel,
  type ReasoningHistoryMode,
} from './discovery';

/**
 * 嵌入路由编辑弹窗右栏的上游模型能力覆盖表单。
 * 留空或选择「自动」即沿用上游上报与内置价目表，不向配置写入冗余字段。
 */
export function RouteCapabilityFields({
  spec,
  disabled,
  sharedModelIds,
  onChange,
}: {
  spec: ModelSpec;
  disabled: boolean;
  /** 指向同一 (provider_id, upstream_model) 的其他模型 ID，用于提醒管理员覆盖将同步生效。 */
  sharedModelIds: string[];
  onChange: (next: ModelSpec) => void;
}) {
  const { t } = useTranslation();
  const baseId = useId();

  const hasOverride = !isEmptyModelSpec(spec);
  const effortMode = !spec.reasoning_effort
    ? 'auto'
    : spec.reasoning_effort.supported_levels.length === 0
      ? 'fixed'
      : 'manual';
  const supported = spec.reasoning_effort?.supported_levels ?? [];

  const boolValue = (value?: boolean) => (value === undefined ? 'auto' : value ? 'yes' : 'no');
  const parseBool = (value: string) => (value === 'auto' ? undefined : value === 'yes');

  const patch = (partial: Partial<ModelSpec>) => {
    onChange({ ...spec, ...partial });
  };

  const toggleLevel = (level: ReasoningEffortLevel, checked: boolean) => {
    const next = new Set(supported);
    if (checked) next.add(level);
    else next.delete(level);
    const currentDefault = spec.reasoning_effort?.default_level;
    patch({
      reasoning_effort: {
        supported_levels: REASONING_EFFORT_LEVELS.filter((item) => next.has(item)),
        default_level: currentDefault && next.has(currentDefault) ? currentDefault : undefined,
      },
    });
  };

  return (
    <div className="space-y-4">
      <div className="flex items-start justify-between gap-2">
        <div className="space-y-1">
          <h3 className="text-sm font-semibold">{t('models.capability.title')}</h3>
          <p className="text-xs text-muted-foreground">{t('models.capability.hint')}</p>
        </div>
        {hasOverride && !disabled && (
          <Button
            type="button"
            variant="ghost"
            size="sm"
            className="h-7 shrink-0 px-2 text-xs text-muted-foreground"
            onClick={() => onChange({})}
          >
            <RotateCcw className="h-3.5 w-3.5" />
            {t('models.capability.resetAuto')}
          </Button>
        )}
      </div>

      {sharedModelIds.length > 0 && (
        <p className="rounded-md border bg-muted/30 px-2.5 py-2 text-xs text-muted-foreground">
          {t('models.capability.sharedHint', { models: sharedModelIds.join(', ') })}
        </p>
      )}

      <div className="grid gap-3 sm:grid-cols-2">
        <div className="space-y-1.5">
          <Label htmlFor={`${baseId}-ctx`}>{t('models.capability.contextWindow')}</Label>
          <Input
            id={`${baseId}-ctx`}
            type="number"
            min={1}
            disabled={disabled}
            placeholder={t('models.capability.auto')}
            value={spec.context_window ?? ''}
            onChange={(e) =>
              patch({
                context_window: e.target.value === '' ? undefined : e.target.valueAsNumber,
              })
            }
          />
        </div>
        <div className="space-y-1.5">
          <Label htmlFor={`${baseId}-max-out`}>{t('models.capability.maxOutput')}</Label>
          <Input
            id={`${baseId}-max-out`}
            type="number"
            min={1}
            disabled={disabled}
            placeholder={t('models.capability.auto')}
            value={spec.max_output_tokens ?? ''}
            onChange={(e) =>
              patch({
                max_output_tokens: e.target.value === '' ? undefined : e.target.valueAsNumber,
              })
            }
          />
        </div>

        <div className="space-y-1.5">
          <Label htmlFor={`${baseId}-images`}>{t('models.capability.images')}</Label>
          <Select
            value={boolValue(spec.image_input)}
            disabled={disabled}
            onValueChange={(value) => patch({ image_input: parseBool(value) })}
          >
            <SelectTrigger id={`${baseId}-images`}>
              <SelectValue />
            </SelectTrigger>
            <SelectContent>
              <SelectItem value="auto">{t('models.capability.auto')}</SelectItem>
              <SelectItem value="yes">{t('common.yes')}</SelectItem>
              <SelectItem value="no">{t('common.no')}</SelectItem>
            </SelectContent>
          </Select>
        </div>

        <div className="space-y-1.5">
          <Label htmlFor={`${baseId}-reasoning`}>{t('models.capability.reasoning')}</Label>
          <Select
            value={boolValue(spec.reasoning)}
            disabled={disabled}
            onValueChange={(value) =>
              patch({
                reasoning: parseBool(value),
                reasoning_effort:
                  value === 'no' && effortMode === 'manual' ? undefined : spec.reasoning_effort,
              })
            }
          >
            <SelectTrigger id={`${baseId}-reasoning`}>
              <SelectValue />
            </SelectTrigger>
            <SelectContent>
              <SelectItem value="auto">{t('models.capability.auto')}</SelectItem>
              <SelectItem value="yes">{t('common.yes')}</SelectItem>
              <SelectItem value="no">{t('common.no')}</SelectItem>
            </SelectContent>
          </Select>
        </div>

        <div className="space-y-1.5">
          <Label htmlFor={`${baseId}-history`}>{t('models.capability.history')}</Label>
          <Select
            value={spec.reasoning_history ?? 'auto'}
            disabled={disabled}
            onValueChange={(value) =>
              patch({
                reasoning_history: value === 'auto' ? undefined : (value as ReasoningHistoryMode),
              })
            }
          >
            <SelectTrigger id={`${baseId}-history`}>
              <SelectValue />
            </SelectTrigger>
            <SelectContent>
              <SelectItem value="auto">{t('models.capability.auto')}</SelectItem>
              <SelectItem value="reasoning-content">reasoning_content</SelectItem>
              <SelectItem value="reasoning">reasoning</SelectItem>
              <SelectItem value="content-blocks">{t('models.capability.historyBlocks')}</SelectItem>
              <SelectItem value="disabled">{t('models.capability.historyDisabled')}</SelectItem>
            </SelectContent>
          </Select>
        </div>

        <div className="space-y-1.5">
          <Label htmlFor={`${baseId}-effort`}>{t('models.capability.effort')}</Label>
          <Select
            value={effortMode}
            disabled={disabled}
            onValueChange={(value) =>
              patch({
                reasoning_effort:
                  value === 'auto'
                    ? undefined
                    : { supported_levels: value === 'fixed' ? [] : ['medium'] },
              })
            }
          >
            <SelectTrigger id={`${baseId}-effort`}>
              <SelectValue />
            </SelectTrigger>
            <SelectContent>
              <SelectItem value="auto">{t('models.capability.auto')}</SelectItem>
              <SelectItem value="fixed">{t('models.capability.effortFixed')}</SelectItem>
              {spec.reasoning !== false && (
                <SelectItem value="manual">{t('models.capability.effortManual')}</SelectItem>
              )}
            </SelectContent>
          </Select>
        </div>
      </div>

      {effortMode === 'manual' && (
        <div className="space-y-3 rounded-md border bg-muted/20 p-3">
          <div className="flex flex-wrap gap-x-3 gap-y-2">
            {REASONING_EFFORT_LEVELS.map((level) => (
              <div className="flex items-center gap-1.5" key={level}>
                <Checkbox
                  id={`${baseId}-lvl-${level}`}
                  checked={supported.includes(level)}
                  disabled={disabled || (supported.length === 1 && supported.includes(level))}
                  onCheckedChange={(checked) => toggleLevel(level, checked === true)}
                />
                <Label htmlFor={`${baseId}-lvl-${level}`} className="font-mono text-xs">
                  {level}
                </Label>
              </div>
            ))}
          </div>
          <div className="space-y-1.5">
            <Label htmlFor={`${baseId}-effort-default`}>{t('models.capability.effortDefault')}</Label>
            <Select
              value={spec.reasoning_effort?.default_level ?? 'auto'}
              disabled={disabled}
              onValueChange={(value) =>
                patch({
                  reasoning_effort: {
                    supported_levels: supported,
                    default_level: value === 'auto' ? undefined : (value as ReasoningEffortLevel),
                  },
                })
              }
            >
              <SelectTrigger id={`${baseId}-effort-default`}>
                <SelectValue />
              </SelectTrigger>
              <SelectContent>
                <SelectItem value="auto">{t('models.capability.auto')}</SelectItem>
                {supported.map((level) => (
                  <SelectItem key={level} value={level}>
                    {level}
                  </SelectItem>
                ))}
              </SelectContent>
            </Select>
          </div>
        </div>
      )}
    </div>
  );
}
