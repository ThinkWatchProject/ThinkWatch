import { useMemo } from 'react';
import { useTranslation } from 'react-i18next';
import { bcp47Locale } from '@/i18n';

/**
 * 按当前控制台语言返回复用且带缓存的数字 / 货币 / 百分比格式化器。
 */
export function useIntlFormat() {
  const { i18n } = useTranslation();
  const locale = useMemo(() => bcp47Locale(i18n.language), [i18n.language]);

  return useMemo(() => {
    const compact = new Intl.NumberFormat(locale, {
      notation: 'compact',
      maximumFractionDigits: 1,
    });
    const usd = new Intl.NumberFormat(locale, {
      style: 'currency',
      currency: 'USD',
      maximumFractionDigits: 2,
    });
    const int = new Intl.NumberFormat(locale);
    const percent = new Intl.NumberFormat(locale, {
      style: 'percent',
      maximumFractionDigits: 1,
    });
    return {
      locale,
      fmtCompact: (v: number) => compact.format(v),
      fmtUsd: (v: number) => usd.format(v),
      fmtInt: (v: number) => int.format(v),
      fmtPercent: (v: number) => percent.format(v),
    };
  }, [locale]);
}
