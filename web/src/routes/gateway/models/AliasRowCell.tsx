import { useTranslation } from 'react-i18next';
import { ArrowRight, EyeOff, Pencil, Tag, Trash2 } from 'lucide-react';
import { Badge } from '@/components/ui/badge';
import { Button } from '@/components/ui/button';
import { TableCell, TableRow } from '@/components/ui/table';
import { hasPermission } from '@/lib/api';
import type { ModelAlias } from './discovery';

/**
 * 模型目录中渲染一条「模型别名」的行组件，与 `ModelRowCell` 共用同一列结构，
 * 让客户端实际可见的虚拟别名与真实模型在同一视图中清晰闭环。
 */
export function AliasRowCell({
  name,
  alias,
  activeTargetCount,
  providers,
  onEdit,
  onDelete,
}: {
  name: string;
  alias: ModelAlias;
  /** 别名候选目标中当前存在活跃路由的目标模型数。 */
  activeTargetCount: number;
  /** 目标模型关联的去重提供商名称列表。 */
  providers: string[];
  onEdit: () => void;
  onDelete: () => void;
}) {
  const { t } = useTranslation();
  const isAvailable = activeTargetCount > 0;
  const visibleTargets = alias.targets.slice(0, 2);
  const overflowCount = alias.targets.length - visibleTargets.length;

  return (
    <TableRow
      className="cursor-pointer bg-muted/15 hover:bg-muted/35"
      onClick={(e) => {
        const target = e.target as HTMLElement;
        if (target.closest('button')) return;
        if (hasPermission('models:write')) onEdit();
      }}
    >
      <TableCell className="w-10" />
      <TableCell className="max-w-[260px]">
        <div className="flex flex-wrap items-center gap-1.5">
          <Badge
            variant="outline"
            className="gap-1 border-primary/40 bg-primary/5 px-1.5 py-0 text-[10px] font-medium text-primary"
          >
            <Tag className="h-2.5 w-2.5" />
            {t('models.aliases.badge')}
          </Badge>
          <span className="font-mono text-xs font-medium truncate" title={name}>
            {name}
          </span>
        </div>
        {alias.hide_original && (
          <div className="mt-1 inline-flex items-center gap-1 text-[10px] text-muted-foreground">
            <EyeOff className="h-2.5 w-2.5" />
            <span>{t('models.aliases.hiddenOriginalBadge')}</span>
          </div>
        )}
      </TableCell>
      <TableCell className="max-w-[280px]" title={alias.targets.join(' → ')}>
        <div className="flex flex-wrap items-center gap-1 text-xs">
          {visibleTargets.map((target, idx) => (
            <span key={target} className="inline-flex items-center gap-1">
              {idx > 0 && <ArrowRight className="h-3 w-3 text-muted-foreground" />}
              <span className="rounded bg-muted px-1.5 py-0.5 font-mono text-[11px]">
                {target}
              </span>
            </span>
          ))}
          {overflowCount > 0 && (
            <span className="text-[11px] text-muted-foreground">+{overflowCount}</span>
          )}
        </div>
      </TableCell>
      <TableCell className="text-center">
        {isAvailable ? (
          <Badge variant="default">{t('models.status.active')}</Badge>
        ) : (
          <Badge
            variant="outline"
            className="border-amber-500/60 text-amber-600 dark:text-amber-400"
          >
            {t('models.aliases.unavailable')}
          </Badge>
        )}
      </TableCell>
      <TableCell className="text-right font-mono text-xs tabular-nums">
        {t('models.aliases.targetCount', { count: alias.targets.length })}
      </TableCell>
      <TableCell className="max-w-[260px]">
        {providers.length > 0 ? (
          <div className="flex flex-wrap gap-1">
            {providers.slice(0, 3).map((providerName) => (
              <Badge key={providerName} variant="secondary" className="text-[10px] font-normal">
                {providerName}
              </Badge>
            ))}
            {providers.length > 3 && (
              <span className="text-[10px] text-muted-foreground">+{providers.length - 3}</span>
            )}
          </div>
        ) : (
          <span className="text-xs italic text-muted-foreground">—</span>
        )}
      </TableCell>
      <TableCell className="text-right whitespace-nowrap">
        <Button
          variant="ghost"
          size="icon"
          onClick={onEdit}
          aria-label={t('common.edit')}
          title={t('common.edit')}
          disabled={!hasPermission('models:write')}
        >
          <Pencil className="h-4 w-4" />
        </Button>
        <Button
          variant="ghost"
          size="icon"
          onClick={onDelete}
          aria-label={t('common.delete')}
          title={t('common.delete')}
          disabled={!hasPermission('models:write')}
        >
          <Trash2 className="h-4 w-4 text-destructive" />
        </Button>
      </TableCell>
    </TableRow>
  );
}
