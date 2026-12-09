import type { TFunction } from 'i18next';
import { api, apiPut } from '@/lib/api';
import type { RouteRow } from './types';

export const REASONING_EFFORT_LEVELS = [
  'minimal',
  'low',
  'medium',
  'high',
  'xhigh',
  'max',
  'ultra',
] as const;

export type ReasoningEffortLevel = (typeof REASONING_EFFORT_LEVELS)[number];
export type ReasoningHistoryMode =
  | 'auto'
  | 'reasoning-content'
  | 'reasoning'
  | 'content-blocks'
  | 'disabled';

export interface ModelSpec {
  context_window?: number;
  max_output_tokens?: number;
  reasoning?: boolean;
  image_input?: boolean;
  reasoning_history?: ReasoningHistoryMode;
  reasoning_effort?: {
    supported_levels: ReasoningEffortLevel[];
    default_level?: ReasoningEffortLevel;
  };
}

export interface ModelAlias {
  targets: string[];
  hide_original?: boolean;
}

export interface ModelDiscoveryConfig {
  aliases?: Record<string, ModelAlias>;
  profiles?: Record<string, Record<string, ModelSpec>>;
}

export const DISCOVERY_QUERY_KEY = ['admin', 'models', 'discovery'] as const;

export async function fetchModelDiscovery(signal?: AbortSignal): Promise<ModelDiscoveryConfig> {
  const raw = await api<unknown>('/api/admin/models/discovery', { signal });
  return normalizeDiscoveryConfig(raw);
}

export async function saveModelDiscovery(
  value: ModelDiscoveryConfig,
  expected: ModelDiscoveryConfig,
): Promise<ModelDiscoveryConfig> {
  const saved = await apiPut<unknown>('/api/admin/models/discovery', { value, expected });
  return normalizeDiscoveryConfig(saved);
}

export function normalizeDiscoveryConfig(raw: unknown): ModelDiscoveryConfig {
  if (!raw || typeof raw !== 'object' || Array.isArray(raw)) {
    return {};
  }
  const obj = raw as Record<string, unknown>;
  const out: ModelDiscoveryConfig = {};
  if (obj.aliases && typeof obj.aliases === 'object' && !Array.isArray(obj.aliases)) {
    const aliases: Record<string, ModelAlias> = {};
    for (const [name, entry] of Object.entries(obj.aliases as Record<string, unknown>)) {
      if (!entry || typeof entry !== 'object') continue;
      const e = entry as Record<string, unknown>;
      const targets = Array.isArray(e.targets)
        ? e.targets.filter((item): item is string => typeof item === 'string')
        : [];
      aliases[name] = {
        targets,
        ...(e.hide_original ? { hide_original: true } : {}),
      };
    }
    if (Object.keys(aliases).length > 0) {
      out.aliases = aliases;
    }
  }
  if (obj.profiles && typeof obj.profiles === 'object' && !Array.isArray(obj.profiles)) {
    const profiles: Record<string, Record<string, ModelSpec>> = {};
    for (const [providerId, models] of Object.entries(obj.profiles as Record<string, unknown>)) {
      if (!models || typeof models !== 'object' || Array.isArray(models)) continue;
      const cleanedModels: Record<string, ModelSpec> = {};
      for (const [modelName, spec] of Object.entries(models as Record<string, unknown>)) {
        if (!spec || typeof spec !== 'object' || Array.isArray(spec)) continue;
        const defined = definedModelSpec(spec as ModelSpec);
        if (Object.keys(defined).length > 0) {
          cleanedModels[modelName] = defined;
        }
      }
      if (Object.keys(cleanedModels).length > 0) {
        profiles[providerId] = cleanedModels;
      }
    }
    if (Object.keys(profiles).length > 0) {
      out.profiles = profiles;
    }
  }
  return out;
}

/** 剥离所有 undefined / null 字段，避免向后端提交空能力覆盖。 */
export function definedModelSpec(spec: ModelSpec): ModelSpec {
  const next: ModelSpec = {};
  if (spec.context_window != null && !Number.isNaN(spec.context_window)) {
    next.context_window = spec.context_window;
  }
  if (spec.max_output_tokens != null && !Number.isNaN(spec.max_output_tokens)) {
    next.max_output_tokens = spec.max_output_tokens;
  }
  if (spec.reasoning !== undefined && spec.reasoning !== null) {
    next.reasoning = spec.reasoning;
  }
  if (spec.image_input !== undefined && spec.image_input !== null) {
    next.image_input = spec.image_input;
  }
  if (spec.reasoning_history !== undefined && spec.reasoning_history !== null && spec.reasoning_history !== 'auto') {
    next.reasoning_history = spec.reasoning_history;
  }
  if (spec.reasoning_effort !== undefined && spec.reasoning_effort !== null) {
    next.reasoning_effort = {
      supported_levels: [...spec.reasoning_effort.supported_levels],
      ...(spec.reasoning_effort.default_level
        ? { default_level: spec.reasoning_effort.default_level }
        : {}),
    };
  }
  return next;
}

export function isEmptyModelSpec(spec?: ModelSpec | null): boolean {
  if (!spec) return true;
  return Object.keys(definedModelSpec(spec)).length === 0;
}

export function specsEqual(a?: ModelSpec | null, b?: ModelSpec | null): boolean {
  const left = a ? definedModelSpec(a) : {};
  const right = b ? definedModelSpec(b) : {};
  return JSON.stringify(left) === JSON.stringify(right);
}

export function validateModelSpec(spec: ModelSpec): boolean {
  const defined = definedModelSpec(spec);
  for (const num of [defined.context_window, defined.max_output_tokens]) {
    if (num !== undefined && (!Number.isInteger(num) || num < 1 || num > 4294967295)) {
      return false;
    }
  }
  if (
    defined.reasoning === false &&
    defined.reasoning_effort &&
    defined.reasoning_effort.supported_levels.length > 0
  ) {
    return false;
  }
  if (
    defined.reasoning_effort?.default_level &&
    !defined.reasoning_effort.supported_levels.includes(defined.reasoning_effort.default_level)
  ) {
    return false;
  }
  return true;
}

export function getRouteProfile(
  config: ModelDiscoveryConfig,
  providerId: string,
  upstreamModel: string,
): ModelSpec | undefined {
  const raw = config.profiles?.[providerId]?.[upstreamModel];
  if (!raw) return undefined;
  const defined = definedModelSpec(raw);
  return Object.keys(defined).length > 0 ? defined : undefined;
}

/**
 * 不可变地更新或清除 `(providerId, upstreamModel)` 的能力覆盖。
 * 当 `spec` 为空时移除该模型条目（并在该提供商无剩余覆盖时移除空对象）。
 */
export function withUpdatedRouteProfile(
  config: ModelDiscoveryConfig,
  providerId: string,
  upstreamModel: string,
  spec: ModelSpec | null,
): ModelDiscoveryConfig {
  const nextProfiles: Record<string, Record<string, ModelSpec>> = {};
  for (const [pid, models] of Object.entries(config.profiles ?? {})) {
    nextProfiles[pid] = { ...models };
  }

  const trimmedModel = upstreamModel.trim();
  const defined = spec ? definedModelSpec(spec) : {};
  if (!providerId || !trimmedModel || Object.keys(defined).length === 0) {
    if (nextProfiles[providerId]) {
      delete nextProfiles[providerId][trimmedModel];
      if (Object.keys(nextProfiles[providerId]).length === 0) {
        delete nextProfiles[providerId];
      }
    }
  } else {
    nextProfiles[providerId] = {
      ...(nextProfiles[providerId] ?? {}),
      [trimmedModel]: defined,
    };
  }

  const out: ModelDiscoveryConfig = {};
  if (config.aliases && Object.keys(config.aliases).length > 0) {
    out.aliases = config.aliases;
  }
  if (Object.keys(nextProfiles).length > 0) {
    out.profiles = nextProfiles;
  }
  return out;
}

/** 格式化大 Token 数为紧凑刻度（如 200K / 1M），用于路由行能力覆盖徽标。 */
function formatCompactTokens(tokens: number): string {
  if (tokens >= 1_000_000 && tokens % 1_000_000 === 0) {
    return `${tokens / 1_000_000}M`;
  }
  if (tokens >= 1_000) {
    const k = tokens / 1_000;
    return Number.isInteger(k) ? `${k}K` : `${k.toFixed(1)}K`;
  }
  return String(tokens);
}

/** 将一条能力覆盖浓缩为简洁标签列表，用于在模型抽屉路由行直接展示。 */
export function summarizeModelSpec(spec: ModelSpec, t: TFunction): string[] {
  const defined = definedModelSpec(spec);
  const badges: string[] = [];
  if (defined.context_window != null) {
    badges.push(
      t('models.capability.badgeContext', { value: formatCompactTokens(defined.context_window) }),
    );
  }
  if (defined.max_output_tokens != null) {
    badges.push(
      t('models.capability.badgeOutput', { value: formatCompactTokens(defined.max_output_tokens) }),
    );
  }
  if (defined.image_input === true) {
    badges.push(t('models.capability.badgeImagesOn'));
  } else if (defined.image_input === false) {
    badges.push(t('models.capability.badgeImagesOff'));
  }
  if (defined.reasoning === true) {
    badges.push(t('models.capability.badgeReasoningOn'));
  } else if (defined.reasoning === false) {
    badges.push(t('models.capability.badgeReasoningOff'));
  }
  if (defined.reasoning_effort) {
    if (defined.reasoning_effort.supported_levels.length === 0) {
      badges.push(t('models.capability.badgeEffortFixed'));
    } else {
      badges.push(
        t('models.capability.badgeEffortLevels', {
          levels: defined.reasoning_effort.supported_levels.join('/'),
        }),
      );
    }
  }
  if (defined.reasoning_history) {
    badges.push(defined.reasoning_history);
  }
  return badges;
}

export interface OrphanProfileEntry {
  providerId: string;
  upstreamModel: string;
  spec: ModelSpec;
}

/** 找出配置中未对应任何当前模型路由的历史能力覆盖。 */
export function findOrphanProfiles(
  config: ModelDiscoveryConfig,
  routes: ReadonlyArray<Pick<RouteRow, 'provider_id' | 'upstream_model'>>,
): OrphanProfileEntry[] {
  const activePairs = new Set(routes.map((r) => `${r.provider_id}\u0000${r.upstream_model}`));
  const orphans: OrphanProfileEntry[] = [];
  for (const [providerId, models] of Object.entries(config.profiles ?? {})) {
    for (const [upstreamModel, spec] of Object.entries(models)) {
      if (!activePairs.has(`${providerId}\u0000${upstreamModel}`)) {
        orphans.push({ providerId, upstreamModel, spec: definedModelSpec(spec) });
      }
    }
  }
  return orphans;
}

export interface AliasReference {
  name: string;
  /** 该模型在别名目标链中的顺位（从 1 开始）。 */
  position: number;
  total: number;
  hideOriginal: boolean;
}

/** 反查引用指定真实模型 ID 的所有别名。 */
export function aliasesReferencingModel(
  config: ModelDiscoveryConfig,
  modelId: string,
): AliasReference[] {
  const refs: AliasReference[] = [];
  for (const [name, alias] of Object.entries(config.aliases ?? {})) {
    const idx = alias.targets.indexOf(modelId);
    if (idx !== -1) {
      refs.push({
        name,
        position: idx + 1,
        total: alias.targets.length,
        hideOriginal: Boolean(alias.hide_original),
      });
    }
  }
  return refs.sort((a, b) => a.name.localeCompare(b.name));
}

export type AliasValidationError =
  | 'empty_name'
  | 'invalid_name'
  | 'name_collision'
  | 'alias_collision'
  | 'empty_targets'
  | 'too_many_targets'
  | 'invalid_target'
  | 'duplicate_target'
  | 'alias_target';

const EXACT_NAME_PATTERN = /^[^\s*?]+$/;

export function validateAliasDraft(
  draft: { previousName?: string; name: string; targets: string[] },
  existingModelIds: ReadonlySet<string>,
  existingAliases: Record<string, ModelAlias>,
): AliasValidationError | null {
  const trimmedName = draft.name.trim();
  if (!trimmedName) return 'empty_name';
  if (trimmedName.length > 256 || !EXACT_NAME_PATTERN.test(trimmedName)) {
    return 'invalid_name';
  }
  if (existingModelIds.has(trimmedName)) {
    return 'name_collision';
  }
  if (trimmedName !== draft.previousName && trimmedName in existingAliases) {
    return 'alias_collision';
  }
  if (draft.targets.length === 0) return 'empty_targets';
  if (draft.targets.length > 16) return 'too_many_targets';

  const seen = new Set<string>();
  const otherAliases = new Set(
    Object.keys(existingAliases).filter((k) => k !== draft.previousName),
  );
  otherAliases.add(trimmedName);

  for (const rawTarget of draft.targets) {
    const target = rawTarget.trim();
    if (!target || target.length > 256 || !EXACT_NAME_PATTERN.test(target)) {
      return 'invalid_target';
    }
    if (otherAliases.has(target)) {
      return 'alias_target';
    }
    if (seen.has(target)) {
      return 'duplicate_target';
    }
    seen.add(target);
  }
  return null;
}

export function withUpsertedAlias(
  config: ModelDiscoveryConfig,
  params: {
    previousName?: string;
    name: string;
    targets: string[];
    hide_original: boolean;
  },
): ModelDiscoveryConfig {
  const nextAliases: Record<string, ModelAlias> = { ...(config.aliases ?? {}) };
  const trimmedName = params.name.trim();
  if (params.previousName && params.previousName !== trimmedName) {
    delete nextAliases[params.previousName];
  }
  nextAliases[trimmedName] = {
    targets: params.targets.map((item) => item.trim()),
    ...(params.hide_original ? { hide_original: true } : {}),
  };
  const out: ModelDiscoveryConfig = { aliases: nextAliases };
  if (config.profiles && Object.keys(config.profiles).length > 0) {
    out.profiles = config.profiles;
  }
  return out;
}

export function withDeletedAlias(
  config: ModelDiscoveryConfig,
  name: string,
): ModelDiscoveryConfig {
  const nextAliases: Record<string, ModelAlias> = { ...(config.aliases ?? {}) };
  delete nextAliases[name];
  const out: ModelDiscoveryConfig = {};
  if (Object.keys(nextAliases).length > 0) {
    out.aliases = nextAliases;
  }
  if (config.profiles && Object.keys(config.profiles).length > 0) {
    out.profiles = config.profiles;
  }
  return out;
}
