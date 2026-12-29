import { CORE_PROVIDER_PRESETS } from './core-provider-presets';

export const PROVIDER_PRESETS = CORE_PROVIDER_PRESETS.filter((preset) => preset.id !== 'ollama');
export type ProviderPreset = (typeof PROVIDER_PRESETS)[number];
/** Headers a preset starts with besides its credential. The form shows them, and they can be changed or removed there. */
export const PRESET_HEADERS: Partial<Record<ProviderPreset['id'], [string, string][]>> = {
  trustedrouter: [['X-Title', 'ThinkWatch']],
};
export const PROTOCOLS = ['openai-chat', 'openai-responses', 'anthropic', 'gemini'] as const;
export type ProviderProtocol = typeof PROTOCOLS[number] | 'bedrock' | '';

export function providerTypeFor(preset: ProviderPreset, protocol: ProviderProtocol) {
  if (preset.id === 'azure') return 'azure_v1';
  if (protocol === 'bedrock') return 'bedrock';
  if (protocol === 'anthropic') return 'anthropic';
  if (protocol === 'gemini') return 'google';
  return protocol ? 'openai' : 'custom';
}

export function protocolsFor(preset: ProviderPreset): readonly ProviderProtocol[] {
  if (!('protocols' in preset)) return [];
  return preset.protocols === 'all' ? ['', ...PROTOCOLS] : preset.protocols;
}


export function nameFromAddress(address: string) {
  try {
    return new URL(address).hostname.replace(/^api\./, '').split('.')[0] || '';
  } catch {
    return '';
  }
}
