import { useEffect, useRef, useState } from 'react';
import { useTranslation } from 'react-i18next';
import { Slider as SliderPrimitive } from 'radix-ui';
import { Scale } from 'lucide-react';
import { Button } from '@/components/ui/button';

interface Segment {
  id: string;
  /// 上游供应商名称，作为路由的主要标识。
  providerLabel: string;
  /// 管理员设置的自定义标签，可为空。
  routeLabel?: string | null;
  /// 上游模型名称，作为路由的次要标识。
  upstreamModel: string;
  /// 已保存的权重（整数）。调用方只传入已启用的路由。
  weight: number;
}

interface Props {
  segments: Segment[];
  /// 管理员没有写权限时禁用拖拽手柄。
  disabled?: boolean;
  /// 指针释放时回传新的权重集合，由调用方持久化到
  /// `PATCH /api/admin/model-routes/batch-weights`。
  onCommit: (updates: { id: string; weight: number }[]) => void;
}

function getSegmentDetails(segment: Segment) {
  return [segment.routeLabel, segment.upstreamModel].filter(Boolean).join(' · ');
}

function getSegmentIdentifier(segment: Segment) {
  return [segment.providerLabel, getSegmentDetails(segment)].filter(Boolean).join(' · ');
}

/// 每条路由对应一个 Radix 滑块。拖动某条滑块时，增减的权重会按照
/// 拖动开始时其他路由的权重比例，在所有其他路由之间重新分配。
/// 在拖动开始时保存快照，可以让滑块移动保持线性，即使相邻路由的权重接近零。
///
/// 使用本地草稿状态保证拖动过程流畅，只在指针释放时提交，避免拖动期间
/// 频繁发送 PATCH 请求。
export function TrafficBar({ segments, disabled, onCommit }: Props) {
  const { t } = useTranslation();

  const [draft, setDraft] = useState<number[]>(segments.map((s) => s.weight));
  const dragSnapshot = useRef<{ index: number; weights: number[] } | null>(null);

  useEffect(() => {
    if (!dragSnapshot.current) {
      setDraft(segments.map((s) => s.weight));
    }
  }, [segments]);

  const total = draft.reduce((a, b) => a + b, 0) || 1;

  const handleValueChange = (segmentIndex: number, [newPct]: number[]) => {
    if (
      !dragSnapshot.current ||
      dragSnapshot.current.index !== segmentIndex
    ) {
      dragSnapshot.current = { index: segmentIndex, weights: [...draft] };
    }
    const initial = dragSnapshot.current.weights;
    const initialTotal = initial.reduce((a, b) => a + b, 0) || 1;
    const newK = Math.max(0, Math.min(initialTotal, (newPct / 100) * initialTotal));
    const oldK = initial[segmentIndex];
    const delta = newK - oldK;

    const next = [...initial];
    next[segmentIndex] = newK;

    const sumOthers = initial
      .map((w, i) => (i === segmentIndex ? 0 : w))
      .reduce((a, b) => a + b, 0);
    for (let i = 0; i < initial.length; i++) {
      if (i === segmentIndex) continue;
      if (sumOthers > 0) {
        next[i] = initial[i] - delta * (initial[i] / sumOthers);
      } else {
        const denom = initial.length - 1 || 1;
        next[i] = -delta / denom;
      }
      if (next[i] < 0) next[i] = 0;
    }
    setDraft(next.map((w) => Math.round(w)));
  };

  const handleValueCommit = () => {
    dragSnapshot.current = null;
    setDraft((latest) => {
      const updates = segments
        .map((s, i) => ({ id: s.id, weight: latest[i] }))
        .filter((u, i) => u.weight !== segments[i].weight);
      if (updates.length > 0) onCommit(updates);
      return latest;
    });
  };

  const resetToEvenSplit = () => {
    if (disabled || segments.length < 2) return;
    const updates = segments
      .map((s) => ({ id: s.id, weight: 100 }))
      .filter((u, i) => u.weight !== segments[i].weight);
    if (updates.length > 0) onCommit(updates);
  };

  if (segments.length === 0) return null;

  return (
    <div className="space-y-2">
      {segments.map((s, i) => {
        const w = draft[i] ?? s.weight;
        const pct = (w / total) * 100;
        const single = segments.length === 1;
        const details = getSegmentDetails(s);
        const identifier = getSegmentIdentifier(s);
        return (
          <div key={s.id} className="flex items-center gap-3">
            <div
              className="w-40 min-w-0 shrink-0 leading-tight"
              title={identifier}
            >
              <div className="truncate text-[11px] font-medium">{s.providerLabel}</div>
              <div className="truncate font-mono text-[10px] text-muted-foreground">
                {details}
              </div>
            </div>
            <SliderPrimitive.Root
              value={[Math.round(pct)]}
              min={0}
              max={100}
              step={1}
              disabled={disabled || single}
              onValueChange={(v) => handleValueChange(i, v)}
              onValueCommit={handleValueCommit}
              className="relative flex flex-1 items-center select-none touch-none data-[disabled]:opacity-50"
              aria-label={identifier}
              title={identifier}
            >
              <SliderPrimitive.Track className="bg-muted relative grow overflow-hidden rounded-full h-1.5">
                <SliderPrimitive.Range className="bg-foreground absolute h-full" />
              </SliderPrimitive.Track>
              <SliderPrimitive.Thumb
                className="border-foreground/30 bg-background block size-4 shrink-0 rounded-full border shadow-sm hover:ring-2 hover:ring-foreground/20 focus-visible:ring-2 focus-visible:ring-foreground/40 focus-visible:outline-hidden disabled:pointer-events-none"
                aria-label={identifier}
                title={identifier}
              />
            </SliderPrimitive.Root>
            <div className="text-xs font-mono tabular-nums w-10 text-right shrink-0">
              {pct.toFixed(0)}%
            </div>
          </div>
        );
      })}
      {!disabled && segments.length > 1 && (
        <div className="flex justify-end">
          <Button
            type="button"
            variant="ghost"
            size="xs"
            onClick={resetToEvenSplit}
            className="text-[11px] text-muted-foreground hover:text-foreground"
            title={t('models.routing.evenSplitTooltip')}
          >
            <Scale className="size-3" />
            {t('models.routing.evenSplitTooltip')}
          </Button>
        </div>
      )}
    </div>
  );
}
