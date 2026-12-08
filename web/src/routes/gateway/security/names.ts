import type { TFunction } from 'i18next';
import type {
  Guard,
  GuardDetail,
  GuardMode,
  Matcher,
  RuleAction,
  RuleScope,
  SecurityKindView,
  SecurityRuleView,
} from '@/lib/security-types';
import ZH_CATALOG from './guard.zh.json';

// 内置规则的显示文本按防护模块和规则 ID 翻译；英文直接使用后端返回的原文，
// 自定义规则始终保留作者填写的名称。中文目录常驻（供跨语言搜索使用），
// 其余非英文目录通过动态 import() 按需拆包加载。
type RuleCopy = { name: string; why?: string; about?: string };
type GuardCatalog = Record<Guard, { rules: Record<string, RuleCopy>; kinds: Record<string, string> }>;
type LocalizedGuardLang = 'zh' | 'zh-TW' | 'ja' | 'ko' | 'es';

const catalogCache = new Map<LocalizedGuardLang, GuardCatalog>([['zh', ZH_CATALOG]]);
const catalogInFlight = new Map<LocalizedGuardLang, Promise<void>>();

/** 将语言代码归一化为内置安全规则目录支持的非英文语言；英文返回 null（走后端原文）。 */
function normalizeGuardLang(lang: string): LocalizedGuardLang | null {
  const normalized = lang.trim().toLowerCase().replaceAll('_', '-');
  if (normalized === 'zh-tw' || normalized === 'zh-hk' || normalized === 'zh-mo' || normalized.startsWith('zh-hant')) {
    return 'zh-TW';
  }
  if (normalized.startsWith('zh')) return 'zh';
  if (normalized.startsWith('ja')) return 'ja';
  if (normalized.startsWith('ko')) return 'ko';
  if (normalized.startsWith('es')) return 'es';
  return null;
}

/** 按需动态加载对应语言的安全规则目录并写入内存缓存（每种语言单独拆包）。 */
export async function loadGuardCatalog(lang: string): Promise<void> {
  const key = normalizeGuardLang(lang);
  if (!key || catalogCache.has(key)) return;
  const pending = catalogInFlight.get(key);
  if (pending) return pending;

  const task = (async () => {
    let mod: { default: GuardCatalog };
    switch (key) {
      case 'zh-TW':
        mod = await import('./guard.zh-TW.json');
        break;
      case 'ja':
        mod = await import('./guard.ja.json');
        break;
      case 'ko':
        mod = await import('./guard.ko.json');
        break;
      case 'es':
        mod = await import('./guard.es.json');
        break;
      case 'zh':
        return;
    }
    catalogCache.set(key, mod.default);
  })().finally(() => {
    catalogInFlight.delete(key);
  });

  catalogInFlight.set(key, task);
  return task;
}

/** 将前缀类匹配器的实际判据渲染为对应语言的说明文本。 */
export function guardAboutLocalized(lang: string, m: Matcher): string | undefined {
  const key = normalizeGuardLang(lang);
  if (!key) return undefined;
  if (m.kind !== 'prefix' && m.kind !== 'prefixes') return undefined;
  const prefixes = m.kind === 'prefix' ? [{ ...m, tail: 'any' }] : m.prefixes;
  const groups = new Map<string, { prefixes: string[]; length: number; tail: string }>();
  for (const p of prefixes) {
    const groupKey = `${p.min_tail}:${p.tail}`;
    const group = groups.get(groupKey) ?? { prefixes: [], length: p.min_tail, tail: p.tail };
    group.prefixes.push(`\`${p.prefix}\``);
    groups.set(groupKey, group);
  }
  const items = [...groups.values()];
  if (items.length === 0) return undefined;

  switch (key) {
    case 'zh':
      return items
        .map(({ prefixes: ps, length, tail }) => {
          const unit = tail === 'hex' ? '十六进制字符' : tail === 'alnum' ? '字母或数字' : '字符';
          return `${ps.join('、')} 开头，其后至少 ${length} 个${unit}`;
        })
        .join('；');
    case 'zh-TW':
      return items
        .map(({ prefixes: ps, length, tail }) => {
          const unit = tail === 'hex' ? '十六進位字元' : tail === 'alnum' ? '英數字元' : '字元';
          return `以 ${ps.join('、')} 開頭，後面至少有 ${length} 個${unit}`;
        })
        .join('；');
    case 'ja':
      return items
        .map(({ prefixes: ps, length, tail }) => {
          const unit = tail === 'hex' ? '文字以上の 16 進文字' : tail === 'alnum' ? '文字以上の英数字' : '文字以上';
          return `${ps.join('、')} で始まり、その後に ${length} ${unit}`;
        })
        .join('；');
    case 'ko':
      return items
        .map(({ prefixes: ps, length, tail }) => {
          const unit = tail === 'hex' ? '16진수 문자' : tail === 'alnum' ? '영숫자' : '문자';
          return `${ps.join(', ')}로 시작하고 뒤에 ${unit} ${length}자 이상`;
        })
        .join('; ');
    case 'es':
      return items
        .map(({ prefixes: ps, length, tail }) => {
          const unit =
            tail === 'hex'
              ? 'caracteres hexadecimales'
              : tail === 'alnum'
                ? 'caracteres alfanuméricos'
                : 'caracteres';
          return `Comienza con ${ps.join(', ')} seguido de al menos ${length} ${unit}`;
        })
        .join('; ');
  }
}

export function guardName(t: TFunction, guard: Guard): string {
  return t(`contentSecurity.guard.${guard}.name`);
}

/** 防护模块的三种模式名称：开启、监控、关闭。 */
export function modeName(t: TFunction, mode: GuardMode): string {
  return t(`contentSecurity.mode.${mode}`);
}

/** 内容过滤规则的检查对象标签：请求、回答。 */
export function scopeName(t: TFunction, scope: RuleScope): string {
  return t(`contentSecurity.scope.${scope}`);
}

function ruleCopy(lang: string, guard: Guard, id: string): RuleCopy | undefined {
  const key = normalizeGuardLang(lang);
  if (!key) return undefined;
  const rules = catalogCache.get(key)?.[guard]?.rules;
  return rules && Object.hasOwn(rules, id) ? rules[id] : undefined;
}

/** 返回规则显示名；自定义规则直接保留作者设置的 ID。 */
export function viewName(lang: string, guard: Guard, r: SecurityRuleView): string {
  if (r.custom) return r.id;
  return ruleCopy(lang, guard, r.id)?.name ?? (r.name || r.id);
}

/**
 * 按规则 ID 获取日志行或测试命中结果中的规则显示名。
 * 若视图中已移除该规则，则依次使用 fallback 或原始 ID。
 */
export function ruleName(
  lang: string,
  guard: Guard,
  detail: GuardDetail | undefined,
  id: string,
  custom: boolean,
  fallback?: string,
): string {
  if (custom) return id;
  const r = detail?.rules.find((item) => !item.custom && item.id === id);
  return r ? viewName(lang, guard, r) : (ruleCopy(lang, guard, id)?.name ?? fallback ?? id);
}

/** 返回内置规则的风险说明；无说明或自定义规则返回空串。 */
export function ruleWhy(lang: string, guard: Guard, r: SecurityRuleView): string {
  if (r.custom) return '';
  return ruleCopy(lang, guard, r.id)?.why ?? r.why ?? '';
}

/** 返回内置脱敏规则的匹配说明（反引号包裹代码片段）。 */
export function ruleAbout(lang: string, guard: Guard, r: SecurityRuleView): string {
  if (r.custom) return '';
  return guardAboutLocalized(lang, r.matcher) ?? ruleCopy(lang, guard, r.id)?.about ?? r.about ?? '';
}

/** 返回规则分组标题。 */
export function kindName(lang: string, guard: Guard, kinds: SecurityKindView[] | undefined, slug: string): string {
  const key = normalizeGuardLang(lang);
  if (key) {
    const copy = catalogCache.get(key)?.[guard]?.kinds;
    if (copy && Object.hasOwn(copy, slug)) return copy[slug] ?? slug;
  }
  const k = kinds?.find((item) => item.slug === slug);
  return k?.name ?? slug;
}

export function actionName(t: TFunction, action: RuleAction): string {
  return t(`contentSecurity.ruleAction.${action}`);
}

/**
 * 规则动作的语义色：阻断/切断为红色，改写为琥珀色，仅记录为次要灰色。
 */
export function actionTone(action: RuleAction | null | undefined): string {
  switch (action) {
    case 'block':
    case 'cut':
      return 'text-destructive';
    case 'strip':
    case 'replace':
    case 'placeholder':
      return 'text-amber-600 dark:text-amber-400';
    default:
      return 'text-muted-foreground';
  }
}

/** 模式状态圆点颜色：开启为绿色，监控为琥珀色，关闭为灰色。 */
export function modeDot(mode: GuardMode): string {
  return mode === 'enforce'
    ? 'bg-emerald-500'
    : mode === 'observe'
      ? 'bg-amber-500'
      : 'bg-muted-foreground/40';
}
