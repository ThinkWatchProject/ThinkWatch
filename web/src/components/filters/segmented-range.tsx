import { Segmented, type SegmentedOption } from '@/components/segmented';
import { cn } from '@/lib/utils';

export interface SegmentedRangeProps<T extends string> {
  value: T;
  options: readonly SegmentedOption<T>[];
  onChange: (value: T) => void;
  label: string;
  disabled?: boolean;
  className?: string;
}

/** 全站统一时间范围分段选择器，基于无障碍 Segmented 原语并保持 h-8 视觉高度。 */
export function SegmentedRange<T extends string>({
  value,
  options,
  onChange,
  label,
  disabled,
  className,
}: SegmentedRangeProps<T>) {
  return (
    <Segmented
      value={value}
      options={options}
      onChange={onChange}
      label={label}
      disabled={disabled}
      size="sm"
      className={cn('h-8 items-center', className)}
    />
  );
}
