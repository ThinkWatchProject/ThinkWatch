// @vitest-environment node
import { describe, expect, it } from 'vitest';
import {
  aliasesReferencingModel,
  findOrphanProfiles,
  getRouteProfile,
  specsEqual,
  validateAliasDraft,
  validateModelSpec,
  withDeletedAlias,
  withUpdatedRouteProfile,
  withUpsertedAlias,
  type ModelDiscoveryConfig,
} from './discovery';

describe('model discovery helpers', () => {
  it('updates and cleans up per-route capability profiles without leaving empty provider maps', () => {
    const base: ModelDiscoveryConfig = {
      aliases: { fast: { targets: ['gpt-5'] } },
    };

    const withOverride = withUpdatedRouteProfile(base, 'prov-1', 'gpt-5', {
      context_window: 200_000,
      reasoning: true,
    });
    expect(getRouteProfile(withOverride, 'prov-1', 'gpt-5')).toEqual({
      context_window: 200_000,
      reasoning: true,
    });
    expect(withOverride.aliases).toEqual({ fast: { targets: ['gpt-5'] } });

    // 清空该路由能力覆盖后应移除 provider 空壳，同时保留 aliases
    const cleared = withUpdatedRouteProfile(withOverride, 'prov-1', 'gpt-5', {});
    expect(cleared.profiles).toBeUndefined();
    expect(cleared.aliases).toEqual({ fast: { targets: ['gpt-5'] } });
  });

  it('detects orphan profiles not matched by any active route', () => {
    const cfg: ModelDiscoveryConfig = {
      profiles: {
        'prov-1': {
          'gpt-5': { context_window: 200_000 },
          'legacy-model': { max_output_tokens: 4096 },
        },
        'prov-2': {
          'claude-sonnet': { image_input: true },
        },
      },
    };
    const orphans = findOrphanProfiles(cfg, [
      { provider_id: 'prov-1', upstream_model: 'gpt-5' },
    ]);
    expect(orphans).toEqual([
      {
        providerId: 'prov-1',
        upstreamModel: 'legacy-model',
        spec: { max_output_tokens: 4096 },
      },
      {
        providerId: 'prov-2',
        upstreamModel: 'claude-sonnet',
        spec: { image_input: true },
      },
    ]);
  });

  it('lists alias references for a model with 1-based failover rank and hideOriginal flag', () => {
    const cfg: ModelDiscoveryConfig = {
      aliases: {
        coding: { targets: ['claude-opus', 'gpt-5'], hide_original: true },
        fast: { targets: ['gpt-5'] },
      },
    };
    expect(aliasesReferencingModel(cfg, 'gpt-5')).toEqual([
      { name: 'coding', position: 2, total: 2, hideOriginal: true },
      { name: 'fast', position: 1, total: 1, hideOriginal: false },
    ]);
  });

  it('validates alias drafts against model collisions, duplicates, and chained aliases', () => {
    const models = new Set(['gpt-5', 'claude-opus']);
    const aliases = { fast: { targets: ['gpt-5'] } };

    expect(validateAliasDraft({ name: '', targets: ['gpt-5'] }, models, aliases)).toBe('empty_name');
    expect(validateAliasDraft({ name: 'bad *', targets: ['gpt-5'] }, models, aliases)).toBe('invalid_name');
    expect(validateAliasDraft({ name: 'gpt-5', targets: ['claude-opus'] }, models, aliases)).toBe('name_collision');
    expect(validateAliasDraft({ name: 'fast', targets: ['claude-opus'] }, models, aliases)).toBe('alias_collision');
    expect(validateAliasDraft({ previousName: 'fast', name: 'fast', targets: ['claude-opus'] }, models, aliases)).toBeNull();
    expect(validateAliasDraft({ name: 'coding', targets: ['gpt-5', 'gpt-5'] }, models, aliases)).toBe('duplicate_target');
    expect(validateAliasDraft({ name: 'coding', targets: ['fast'] }, models, aliases)).toBe('alias_target');
    expect(validateAliasDraft({ name: 'coding', targets: ['claude-opus', 'gpt-5'] }, models, aliases)).toBeNull();
  });

  it('upserts, renames, and deletes aliases while preserving capability profiles', () => {
    const base: ModelDiscoveryConfig = {
      aliases: { fast: { targets: ['gpt-5'] } },
      profiles: { 'prov-1': { 'gpt-5': { context_window: 128_000 } } },
    };
    const renamed = withUpsertedAlias(base, {
      previousName: 'fast',
      name: 'coding',
      targets: ['claude-opus', 'gpt-5'],
      hide_original: true,
    });
    expect(renamed.aliases).toEqual({
      coding: { targets: ['claude-opus', 'gpt-5'], hide_original: true },
    });
    expect(renamed.profiles).toEqual(base.profiles);

    const deleted = withDeletedAlias(renamed, 'coding');
    expect(deleted.aliases).toBeUndefined();
    expect(deleted.profiles).toEqual(base.profiles);
  });

  it('validates and compares ModelSpec values accurately', () => {
    expect(validateModelSpec({ context_window: 0 })).toBe(false);
    expect(validateModelSpec({ reasoning: false, reasoning_effort: { supported_levels: ['high'] } })).toBe(false);
    expect(validateModelSpec({ reasoning: true, reasoning_effort: { supported_levels: ['low', 'high'], default_level: 'high' } })).toBe(true);
    expect(specsEqual({ reasoning_history: 'auto' }, {})).toBe(true);
    expect(specsEqual({ context_window: 1000 }, { context_window: 1000 })).toBe(true);
  });
});
