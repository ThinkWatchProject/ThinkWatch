import type { Provider, ProviderStatusSummary } from '@/routes/gateway/provider-types';

/** Development-only demo switch. Production builds cannot enter this path. */
export function isDevDemoMode(): boolean {
  return import.meta.env.DEV
    && !import.meta.env.VITEST
    && typeof window !== 'undefined'
    && new URLSearchParams(window.location.search).get('demo') === '1';
}

export const DEMO_USER = {
  id: '00000000-0000-4000-8000-000000000001',
  email: 'demo@thinkwatch.local',
  display_name: 'ThinkWatch Demo',
  avatar_url: null,
  is_active: true,
  permissions: [
    'providers:read', 'providers:create', 'providers:update', 'providers:delete',
    'models:read', 'models:write', 'settings:read', 'settings:write',
  ],
  denied_permissions: [],
  totp_enrollment_required: false,
} as const;

export const DEMO_PROVIDERS: Provider[] = [
  {
    id: 'demo-chatgpt', name: 'chatgpt', display_name: 'chatgpt', provider_type: 'chatgpt',
    base_url: 'https://chatgpt.com/backend-api/codex', is_active: true,
    config_json: { account_meta: { email: 'demo@thinkwatch.local', plan: 'prolite' } },
    min_speed_tokens_per_sec: null, min_speed_window_secs: 60, created_at: '2026-12-17T08:30:00Z',
  },
  {
    id: 'demo-anthropic', name: 'anthropic-prod', display_name: 'anthropic-prod', provider_type: 'anthropic',
    base_url: 'https://api.anthropic.com/v1', is_active: true,
    config_json: { account_meta: { email: 'platform@acme.example', plan: 'team' } },
    min_speed_tokens_per_sec: null, min_speed_window_secs: 60, created_at: '2026-11-29T03:20:00Z',
  },
  {
    id: 'demo-gemini', name: 'gemini-lab', display_name: 'gemini-lab', provider_type: 'google',
    base_url: 'https://generativelanguage.googleapis.com', is_active: true,
    config_json: { account_meta: { needs_login: true } },
    min_speed_tokens_per_sec: null, min_speed_window_secs: 60, created_at: '2026-10-08T11:45:00Z',
  },
  {
    id: 'demo-azure', name: 'azure-eastus', display_name: 'azure-eastus', provider_type: 'azure_openai',
    base_url: 'https://acme-eastus.openai.azure.com/openai', is_active: false,
    config_json: { account_meta: { email: 'infra@acme.example', plan: 'enterprise' } },
    min_speed_tokens_per_sec: null, min_speed_window_secs: 60, created_at: '2026-09-21T16:10:00Z',
  },
];

export const DEMO_STATUS: ProviderStatusSummary[] = [
  {
    provider_id: 'demo-chatgpt', name: 'chatgpt', display_name: 'chatgpt', provider_type: 'chatgpt', is_active: true,
    account_meta: { email: 'demo@thinkwatch.local', plan: 'prolite' },
    subscription: { windows: [{ window: 'weekly', used_percent: 13, resets_at_ms: Date.now() + 4 * 86400000 }] },
  },
  {
    provider_id: 'demo-anthropic', name: 'anthropic-prod', display_name: 'anthropic-prod', provider_type: 'anthropic', is_active: true,
    account_meta: { email: 'platform@acme.example', plan: 'team' },
    subscription: { windows: [{ window: 'monthly', used_percent: 68, resets_at_ms: Date.now() + 14 * 86400000 }] },
    balance: { wallet: { amount: 184.2, currency: 'USD' } },
  },
  {
    provider_id: 'demo-gemini', name: 'gemini-lab', display_name: 'gemini-lab', provider_type: 'google', is_active: true,
    account_meta: { needs_login: true },
  },
  {
    provider_id: 'demo-azure', name: 'azure-eastus', display_name: 'azure-eastus', provider_type: 'azure_openai', is_active: false,
    account_meta: { email: 'infra@acme.example', plan: 'enterprise' },
    balance: { quota: { used: 742000, limit: 1000000, unit: 'tokens' } },
  },
];
