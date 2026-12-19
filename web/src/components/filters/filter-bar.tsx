import { useMemo, useState, type ReactNode } from 'react';
import { useTranslation } from 'react-i18next';
import { ArrowLeft, Check, ChevronRight, ListFilter, Plus, Search, X } from 'lucide-react';
import { Button } from '@/components/ui/button';
import { Badge } from '@/components/ui/badge';
import { Input } from '@/components/ui/input';
import { Popover, PopoverContent, PopoverTrigger } from '@/components/ui/popover';
import { cn } from '@/lib/utils';

export interface FilterOption {
  value: string;
  /** 下拉候选主文本，未提供 chipLabel 时亦用于 Chip 展示。 */
  label: string;
  /** Chip 内展示的精简文本（例如 API 密钥仅展示名称，前缀与邮箱移至 tooltip）。 */
  chipLabel?: string;
  /** 下拉候选次行补充信息。 */
  description?: string;
  /** 下拉候选右侧徽章文案（如停用状态）。 */
  badge?: string;
  /** 额外检索关键词（前缀、ID、成本中心等）。 */
  keywords?: string;
  /** 鼠标悬浮在 Chip 时的完整提示文本。 */
  tooltip?: string;
  /** 等价匹配值（例如 API 密钥轮换后的 lineage_id 与当前 id）。 */
  aliases?: string[];
}

export interface FilterField {
  key: string;
  label: string;
  icon?: ReactNode;
  options: FilterOption[];
  value: string;
  onChange: (value: string) => void;
  loading?: boolean;
  searchPlaceholder?: string;
  emptyText?: string;
  /** 已选值暂不在 options 列表中时（如 URL 深链）显示的兜底文案。 */
  fallbackChipLabel?: string;
  /** 当候选项为空且未选中时隐藏该字段，默认 true。 */
  hideWhenEmpty?: boolean;
}

export interface FilterBarSearch {
  value: string;
  onChange: (value: string) => void;
  placeholder: string;
  className?: string;
}

export interface FilterBarProps {
  /** 可选左侧内置搜索框（统一带放大镜图标与清除按钮）。 */
  search?: FilterBarSearch;
  /** 位于搜索框后、Filter Chips 前的视图控制插槽（如成本页分组方式）。 */
  leading?: ReactNode;
  /** 声明式动态筛选字段。 */
  fields?: FilterField[];
  onClearAll?: () => void;
  /** 贴右展示的辅助信息或快捷联动按钮。 */
  trailing?: ReactNode;
  className?: string;
}

/** 在 Popover 内渲染单个字段的可搜索候选值列表。 */
function FieldOptionList({
  field,
  onSelect,
  onBack,
}: {
  field: FilterField;
  onSelect: (value: string) => void;
  onBack?: () => void;
}) {
  const { t } = useTranslation();
  const [query, setQuery] = useState('');
  const showSearch = field.options.length > 5 || Boolean(field.searchPlaceholder);

  const filtered = useMemo(() => {
    const q = query.trim().toLowerCase();
    if (!q) return field.options;
    return field.options.filter((opt) => {
      const hay = [opt.label, opt.chipLabel ?? '', opt.description ?? '', opt.keywords ?? '', opt.value]
        .join(' ')
        .toLowerCase();
      return hay.includes(q);
    });
  }, [field.options, query]);

  return (
    <div className="flex flex-col">
      {onBack && (
        <div className="flex items-center gap-1 border-b px-2 py-1.5">
          <button
            type="button"
            onClick={onBack}
            className="inline-flex items-center gap-1 rounded px-1 py-0.5 text-xs text-muted-foreground hover:bg-accent hover:text-foreground"
            aria-label={t('filters.backToFields')}
          >
            <ArrowLeft className="h-3.5 w-3.5" />
          </button>
          <span className="flex items-center gap-1.5 text-xs font-medium">
            {field.icon && <span className="text-muted-foreground">{field.icon}</span>}
            {field.label}
          </span>
        </div>
      )}
      {showSearch && (
        <div className="flex items-center border-b px-2.5 py-2">
          <Search className="mr-2 h-3.5 w-3.5 shrink-0 text-muted-foreground" />
          <Input
            autoFocus
            value={query}
            onChange={(e) => setQuery(e.target.value)}
            onKeyDown={(e) => {
              if (e.key === 'Escape' && onBack && !query) {
                e.preventDefault();
                e.stopPropagation();
                onBack();
              }
            }}
            placeholder={field.searchPlaceholder ?? t('filters.searchOptions')}
            className="h-7 border-0 bg-transparent p-0 text-xs shadow-none focus-visible:ring-0"
          />
        </div>
      )}
      <div className="max-h-64 overflow-y-auto p-1">
        {field.loading ? (
          <div className="px-2 py-4 text-center text-xs text-muted-foreground">
            {t('common.loading')}
          </div>
        ) : filtered.length === 0 ? (
          <div className="px-2 py-4 text-center text-xs text-muted-foreground">
            {field.emptyText ?? t('filters.noOptions')}
          </div>
        ) : (
          filtered.map((opt) => {
            const isSelected =
              field.value === opt.value || (opt.aliases?.includes(field.value) ?? false);
            return (
              <button
                key={opt.value}
                type="button"
                onClick={() => onSelect(opt.value)}
                className={cn(
                  'flex w-full items-start justify-between gap-2 rounded-sm px-2 py-1.5 text-left text-xs hover:bg-accent',
                  isSelected && 'bg-accent/60',
                )}
              >
                <div className="min-w-0 flex-1 space-y-0.5">
                  <div className="flex items-center gap-1.5">
                    <span className="truncate font-medium">{opt.label}</span>
                    {opt.badge && (
                      <Badge variant="secondary" className="px-1 py-0 text-[10px]">
                        {opt.badge}
                      </Badge>
                    )}
                  </div>
                  {opt.description && (
                    <div className="truncate text-[11px] text-muted-foreground">
                      {opt.description}
                    </div>
                  )}
                </div>
                {isSelected && <Check className="mt-0.5 h-3.5 w-3.5 shrink-0 text-primary" />}
              </button>
            );
          })
        )}
      </div>
    </div>
  );
}

/** 已激活的单个筛选条件 Chip：支持点击原地重选、悬浮查看详情、点 × 即时移除。 */
function ActiveFilterChip({ field }: { field: FilterField }) {
  const { t } = useTranslation();
  const [open, setOpen] = useState(false);

  const selected = useMemo(
    () =>
      field.options.find(
        (opt) => opt.value === field.value || (opt.aliases?.includes(field.value) ?? false),
      ) ?? null,
    [field.options, field.value],
  );

  const chipValue = selected
    ? (selected.chipLabel ?? selected.label)
    : (field.fallbackChipLabel ?? field.value);
  const tooltip = selected?.tooltip ?? (selected?.description ? `${selected.label} · ${selected.description}` : chipValue);

  return (
    <div
      className="inline-flex h-8 max-w-full items-center rounded-md border bg-muted/40 text-xs shadow-xs"
      title={tooltip}
    >
      <Popover open={open} onOpenChange={setOpen}>
        <PopoverTrigger asChild>
          <button
            type="button"
            className="inline-flex h-full min-w-0 items-center gap-1.5 rounded-l-md px-2.5 text-left transition-colors hover:bg-accent/60"
            aria-label={`${field.label}: ${chipValue}`}
          >
            {field.icon && <span className="shrink-0 text-muted-foreground">{field.icon}</span>}
            <span className="shrink-0 text-muted-foreground">{field.label}</span>
            <span className="shrink-0 text-muted-foreground/60">=</span>
            <span className="max-w-[160px] truncate font-medium text-foreground">{chipValue}</span>
          </button>
        </PopoverTrigger>
        <PopoverContent align="start" className="w-72 p-0">
          <FieldOptionList
            field={field}
            onSelect={(val) => {
              field.onChange(val);
              setOpen(false);
            }}
          />
        </PopoverContent>
      </Popover>
      <button
        type="button"
        onClick={() => field.onChange('')}
        aria-label={t('filters.removeField', { field: field.label })}
        className="inline-flex h-full items-center rounded-r-md border-l border-border/60 px-1.5 text-muted-foreground transition-colors hover:bg-accent hover:text-foreground"
      >
        <X className="h-3 w-3" />
      </button>
    </div>
  );
}

/**
 * 全站统一动态筛选条（Linear / Stripe 风格）：
 * 平时极简收起，通过两级 Popover 按需添加筛选条件，已选条件展示为可点击切换的精简 Chip。
 */
export function FilterBar({
  search,
  leading,
  fields = [],
  onClearAll,
  trailing,
  className,
}: FilterBarProps) {
  const { t } = useTranslation();
  const [pickerOpen, setPickerOpen] = useState(false);
  const [pickedFieldKey, setPickedFieldKey] = useState<string | null>(null);

  const visibleFields = useMemo(
    () =>
      fields.filter(
        (f) => f.hideWhenEmpty === false || f.value !== '' || f.options.length > 0 || f.loading,
      ),
    [fields],
  );

  const activeFields = useMemo(
    () => visibleFields.filter((f) => f.value !== ''),
    [visibleFields],
  );

  const inactiveFields = useMemo(
    () => visibleFields.filter((f) => f.value === ''),
    [visibleFields],
  );

  const activePickerField = useMemo(() => {
    if (inactiveFields.length === 1) return inactiveFields[0];
    if (!pickedFieldKey) return null;
    return inactiveFields.find((f) => f.key === pickedFieldKey) ?? null;
  }, [inactiveFields, pickedFieldKey]);

  const handleOpenChange = (next: boolean) => {
    setPickerOpen(next);
    if (!next) setPickedFieldKey(null);
  };

  const clearAll = () => {
    for (const f of activeFields) {
      f.onChange('');
    }
  };

  if (!search && !leading && visibleFields.length === 0 && !trailing) {
    return null;
  }

  return (
    <div className={cn('flex flex-wrap items-center gap-2', className)}>
      {search && (
        <div className={cn('relative w-full max-w-xs sm:w-64', search.className)}>
          <Search className="pointer-events-none absolute left-2.5 top-1/2 h-3.5 w-3.5 -translate-y-1/2 text-muted-foreground" />
          <Input
            value={search.value}
            onChange={(e) => search.onChange(e.target.value)}
            placeholder={search.placeholder}
            className="h-8 pl-8 pr-7 text-xs"
          />
          {search.value && (
            <button
              type="button"
              onClick={() => search.onChange('')}
              aria-label={t('filters.clearSearch')}
              className="absolute right-1.5 top-1/2 -translate-y-1/2 rounded p-0.5 text-muted-foreground hover:bg-accent hover:text-foreground"
            >
              <X className="h-3 w-3" />
            </button>
          )}
        </div>
      )}

      {leading}

      {activeFields.map((field) => (
        <ActiveFilterChip key={field.key} field={field} />
      ))}

      {inactiveFields.length > 0 && (
        <Popover open={pickerOpen} onOpenChange={handleOpenChange}>
          <PopoverTrigger asChild>
            <Button
              variant="outline"
              size="sm"
              className="h-8 gap-1.5 border-dashed px-2.5 text-xs font-normal text-muted-foreground hover:text-foreground"
            >
              {activeFields.length === 0 ? (
                <>
                  <ListFilter className="h-3.5 w-3.5" />
                  {t('filters.filter')}
                </>
              ) : (
                <>
                  <Plus className="h-3.5 w-3.5" />
                  {t('filters.addFilter')}
                </>
              )}
            </Button>
          </PopoverTrigger>
          <PopoverContent align="start" className="w-72 p-0">
            {activePickerField ? (
              <FieldOptionList
                field={activePickerField}
                onBack={inactiveFields.length > 1 ? () => setPickedFieldKey(null) : undefined}
                onSelect={(val) => {
                  activePickerField.onChange(val);
                  handleOpenChange(false);
                }}
              />
            ) : (
              <div className="p-1">
                <div className="px-2 py-1.5 text-[11px] font-medium text-muted-foreground">
                  {t('filters.chooseField')}
                </div>
                {inactiveFields.map((field) => (
                  <button
                    key={field.key}
                    type="button"
                    onClick={() => setPickedFieldKey(field.key)}
                    className="flex w-full items-center justify-between gap-2 rounded-sm px-2 py-1.5 text-left text-xs hover:bg-accent"
                  >
                    <span className="flex items-center gap-2">
                      {field.icon && <span className="text-muted-foreground">{field.icon}</span>}
                      <span>{field.label}</span>
                    </span>
                    <ChevronRight className="h-3.5 w-3.5 text-muted-foreground" />
                  </button>
                ))}
              </div>
            )}
          </PopoverContent>
        </Popover>
      )}

      {activeFields.length > 0 && (
        <Button
          variant="ghost"
          size="sm"
          onClick={onClearAll ?? clearAll}
          className="h-8 px-2 text-xs text-muted-foreground hover:text-foreground"
        >
          {t('filters.clearAll')}
        </Button>
      )}

      {trailing && <div className="ml-auto flex flex-wrap items-center gap-2">{trailing}</div>}
    </div>
  );
}
