export const balanceSources = ['auto', 'off', 'openrouter', 'deepseek', 'moonshot', 'sub2api', 'newapi', 'thinkwatch'] as const;
type BalanceSource = typeof balanceSources[number];
export const onProxyFails = ['fail', 'direct'] as const;
export type OnProxyFail = typeof onProxyFails[number];
export const reasoningHistories = ['auto', 'reasoning-content', 'reasoning', 'content-blocks', 'disabled'] as const;
export type ReasoningHistory = typeof reasoningHistories[number];
export type ProviderProxy = string;

export interface ProviderOptions {
  proxy: ProviderProxy | null;
  on_proxy_fail?: OnProxyFail;
  forward_client_identity: boolean;
  use_client_prompt_cache_key?: boolean;
  reasoning_history?: ReasoningHistory;
  reasoning_history_group?: string | null;
  max_concurrent: number | null;
  limits: UsageLimit[];
  extra_body: Record<string, unknown>;
  balance: BalanceSource;
}

export interface ProviderOptionsDraft extends Omit<
  ProviderOptions,
  'extra_body' | 'max_concurrent' | 'limits' | 'on_proxy_fail' | 'use_client_prompt_cache_key' | 'reasoning_history' | 'reasoning_history_group'
> {
  on_proxy_fail: OnProxyFail;
  use_client_prompt_cache_key: boolean;
  reasoning_history: ReasoningHistory;
  reasoningHistoryGroup: string;
  extraBody: string;
  maxConcurrent: string;
  limits: LimitDraft[];
}

export function optionsDraft(saved?: ProviderOptions): ProviderOptionsDraft {
  return {
    proxy: saved?.proxy ?? null,
    on_proxy_fail: saved?.on_proxy_fail ?? 'fail',
    limits: usageDraft(saved?.limits),
    maxConcurrent: saved?.max_concurrent?.toString() ?? '',
    forward_client_identity: saved?.forward_client_identity ?? false,
    use_client_prompt_cache_key: saved?.use_client_prompt_cache_key ?? false,
    reasoning_history: saved?.reasoning_history ?? 'auto',
    reasoningHistoryGroup: saved?.reasoning_history_group ?? '',
    balance: saved?.balance ?? 'auto',
    extraBody: Object.keys(saved?.extra_body ?? {}).length ? JSON.stringify(saved?.extra_body, null, 2) : '',
  };
}

/** 校验思考历史共享分组标识：留空合法，否则 1-64 个可打印字符 */
export function validReasoningHistoryGroup(value: string): boolean {
  const trimmed = value.trim();
  if (!trimmed) return true;
  if (trimmed.length > 64) return false;
  for (let i = 0; i < trimmed.length; i += 1) {
    const code = trimmed.charCodeAt(i);
    if (code < 0x20 || code === 0x7f) return false;
  }
  return true;
}

export function hasCustomOptions(options: ProviderOptions): boolean {
  return Boolean(
    options.proxy
    || (options.on_proxy_fail && options.on_proxy_fail !== 'fail')
    || options.max_concurrent
    || options.limits.length
    || options.forward_client_identity
    || options.use_client_prompt_cache_key
    || (options.reasoning_history && options.reasoning_history !== 'auto')
    || options.reasoning_history_group
    || Object.keys(options.extra_body).length
    || options.balance !== 'auto',
  );
}

export function extraBody(text: string): Record<string, unknown> | null {
  try {
    const extra: unknown = text.trim() ? JSON.parse(text) : {};
    return extra && typeof extra === 'object' && !Array.isArray(extra) ? extra as Record<string, unknown> : null;
  } catch {
    return null;
  }
}

export function concurrency(value: string): number | null {
  const parsed = Number(value);
  return /^\d+$/.test(value) && parsed >= 1 && parsed <= 1000 ? parsed : null;
}

export function providerOptions(draft: ProviderOptionsDraft): ProviderOptions | null {
  const limit = concurrency(draft.maxConcurrent);
  if (draft.maxConcurrent && limit === null) return null;
  if (!validReasoningHistoryGroup(draft.reasoningHistoryGroup)) return null;
  const extra = extraBody(draft.extraBody);
  const limits = usageLimits(draft.limits);
  if (!extra || !limits) return null;
  const group = draft.reasoningHistoryGroup.trim() || null;
  return {
    proxy: draft.proxy,
    on_proxy_fail: draft.on_proxy_fail,
    max_concurrent: limit,
    limits,
    forward_client_identity: draft.forward_client_identity,
    use_client_prompt_cache_key: draft.use_client_prompt_cache_key,
    reasoning_history: draft.reasoning_history,
    reasoning_history_group: group,
    balance: draft.balance,
    extra_body: extra,
  };
}

export const periods = ['minute', 'hour', 'day', 'week', 'month'] as const;
export const measures = ['requests', 'tokens', 'cost'] as const;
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

export function rollingMax(period: Period) {
  return period === 'minute' ? 60 : period === 'hour' ? 24 : null;
}

export function validMaximum(measure: Measure, limit: number) {
  return measure === 'cost' ? Number.isFinite(limit) && limit >= 0.01 : Number.isSafeInteger(limit) && limit > 0;
}

export function validEvery(rolling: number | null, every: number) {
  return rolling === null || (Number.isInteger(every) && every >= 1 && every <= rolling);
}

export function usageLimits(drafts: LimitDraft[]): UsageLimit[] | null {
  const limits: UsageLimit[] = [];
  for (const draft of drafts) {
    const limit = Number(draft.maximum);
    const maxEvery = rollingMax(draft.period);
    const every = Number(draft.every);
    if (!validMaximum(draft.measure, limit) || !validEvery(maxEvery, every)) return null;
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
