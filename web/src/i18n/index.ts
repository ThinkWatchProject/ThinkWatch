import i18n from 'i18next';
import { initReactI18next } from 'react-i18next';
import { loadGuardCatalog } from '@/routes/gateway/security/names';

// 控制台 6 种界面语言；每个语言包通过动态 import() 拆分为独立 chunk，
// 仅在选中对应语言时按需拉取，避免首屏加载全量多语言资源。
export const SUPPORTED_LANGUAGES = [
  { code: 'en', label: 'English' },
  { code: 'zh', label: '简体中文' },
  { code: 'zh-TW', label: '繁體中文' },
  { code: 'ja', label: '日本語' },
  { code: 'ko', label: '한국어' },
  { code: 'es', label: 'Español' },
] as const;

export type SupportedLang = (typeof SUPPORTED_LANGUAGES)[number]['code'];

const SUPPORTED_CODES = new Set<string>(SUPPORTED_LANGUAGES.map((item) => item.code));

export function isSupportedLang(value: unknown): value is SupportedLang {
  return typeof value === 'string' && SUPPORTED_CODES.has(value);
}

/**
 * 根据一组 BCP 47 语言标签（如 `navigator.languages`）匹配最合适的控制台语言。
 * 繁体中文地区（TW/HK/MO/Hant）映射到 `zh-TW`，其余中文映射到 `zh`。
 */
export function preferredLanguage(tags: readonly (string | undefined | null)[]): SupportedLang {
  for (const raw of tags) {
    if (!raw) continue;
    const parts = raw.trim().toLowerCase().split(/[-_.@]/).filter(Boolean);
    const language = parts[0];
    if (!language) continue;
    if (language === 'zh') {
      const hasTraditional = parts.slice(1).some((part) => ['hant', 'tw', 'hk', 'mo'].includes(part));
      return hasTraditional ? 'zh-TW' : 'zh';
    }
    if (language === 'ja' || language === 'ko' || language === 'es' || language === 'en') {
      return language;
    }
  }
  return 'en';
}

/** 将内部语言代码映射为标准 BCP 47 Locale（用于 Intl 格式化与 `<html lang>`）。 */
export function bcp47Locale(lang: string): string {
  switch (lang) {
    case 'zh':
      return 'zh-CN';
    case 'zh-TW':
      return 'zh-TW';
    case 'ja':
      return 'ja-JP';
    case 'ko':
      return 'ko-KR';
    case 'es':
      return 'es-ES';
    case 'en':
    default:
      return 'en-US';
  }
}

function syncDocumentLang(lng: string): void {
  if (typeof document !== 'undefined') {
    document.documentElement.lang = bcp47Locale(lng);
  }
}

function detectLanguage(): SupportedLang {
  try {
    const saved = globalThis.localStorage?.getItem('lang');
    if (saved) {
      if (isSupportedLang(saved)) return saved;
      // 兼容历史上或外部工具可能写入的标签写法（如 zh-Hant、zh-CN）
      return preferredLanguage([saved]);
    }
  } catch {
    // 测试或无 storage 环境下忽略
  }
  try {
    const nav = globalThis.navigator;
    if (nav) {
      const candidates = [...(nav.languages ?? []), nav.language];
      return preferredLanguage(candidates);
    }
  } catch {
    // 无 navigator 环境下忽略
  }
  return 'en';
}

async function loadLocale(lng: SupportedLang): Promise<Record<string, unknown>> {
  // Vite 会把每条动态 import 拆分为独立的语言 chunk（按需下载）
  switch (lng) {
    case 'zh':
      return (await import('./zh.json')).default;
    case 'zh-TW':
      return (await import('./zh-TW.json')).default;
    case 'ja':
      return (await import('./ja.json')).default;
    case 'ko':
      return (await import('./ko.json')).default;
    case 'es':
      return (await import('./es.json')).default;
    case 'en':
    default:
      return (await import('./en.json')).default;
  }
}

const initial = detectLanguage();
syncDocumentLang(initial);

// 先同步初始化空资源表，保证首屏渲染不阻塞；随后异步拉取语言包与安全规则目录并触发重渲染。
i18n.use(initReactI18next).init({
  resources: { [initial]: { translation: {} } },
  lng: initial,
  fallbackLng: 'en',
  interpolation: { escapeValue: false },
});

void Promise.all([loadLocale(initial), loadGuardCatalog(initial)]).then(([translation]) => {
  i18n.addResourceBundle(initial, 'translation', translation, true, true);
});

// 切换语言前先等待目标语言包和安全规则目录加载就绪，避免切换瞬间闪烁缺词。
const originalChangeLanguage = i18n.changeLanguage.bind(i18n);
i18n.changeLanguage = (async (lng?: string) => {
  const target = lng ? (isSupportedLang(lng) ? lng : preferredLanguage([lng])) : undefined;
  if (target) {
    const tasks: Promise<unknown>[] = [loadGuardCatalog(target)];
    if (!i18n.hasResourceBundle(target, 'translation')) {
      tasks.push(
        loadLocale(target).then((translation) => {
          i18n.addResourceBundle(target, 'translation', translation, true, true);
        }),
      );
    }
    await Promise.all(tasks);
  }
  return originalChangeLanguage(target);
}) as typeof i18n.changeLanguage;

i18n.on('languageChanged', (lng) => {
  syncDocumentLang(lng);
  try {
    globalThis.localStorage?.setItem('lang', lng);
  } catch {
    // ignore
  }
});

export default i18n;
