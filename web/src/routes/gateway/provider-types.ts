import type { CoreMsg } from './core-msg';
import type { ProviderOptions } from './provider-options-draft';

export interface AccountMeta {
  email?: string | null;
  plan?: string | null;
  expires_at?: string | null;
  needs_login?: boolean;
  last_error?: string | null;
}

export interface OAuthMeta {
  endpoint: string;
  client_id?: string | null;
  refresh_before?: string | null;
  has_refresh_token: boolean;
  has_client_secret: boolean;
  needs_login?: boolean;
  last_error?: string | null;
}

export interface Provider {
  id: string;
  name: string;
  display_name: string;
  provider_type: string;
  base_url: string;
  is_active: boolean;
  /**
   * 服务端会对敏感密文脱敏，仅返回 encrypted 标记与脱敏后的 account_meta。
   */
  config_json?: {
    monthly_usd_cents?: number;
    preset?: string;
    options?: ProviderOptions;
    aws_access_key_id?: string;
    signed_in?: 'zai' | 'bigmodel';
    upstream_protocol?: string;
    account_meta?: AccountMeta;
    oauth_meta?: OAuthMeta;
    headers?: { key: string; value: string; encrypted?: boolean }[];
  };
  /**
   * 流式输出最低平均生成速率（tokens/s），null 表示关闭。
   */
  min_speed_tokens_per_sec: number | null;
  min_speed_window_secs: number;
  created_at: string;
}

export interface ProviderStatusSummary {
  provider_id: string;
  quota_exhausted?: boolean;
  name: string;
  display_name: string;
  provider_type: string;
  is_active: boolean;
  account_meta?: AccountMeta | null;
  balance?: {
    wallet?: { amount: number; currency: string } | null;
    quota?: { used: number; limit: number; unit: string } | null;
    windows?: { used: number; limit: number; unit: string; window: string; resets_at_ms: number | null }[];
    spent?: { amount: number; currency: string; period: string } | null;
    expires_at_ms?: number | null;
    error?: CoreMsg | null;
  } | null;
  subscription?: {
    windows: { window: string; used_percent: number; resets_at_ms: number | null }[];
    reset_credits?: number | null;
  } | null;
  fetched_at_ms?: number | null;
}

export interface TestResult {
  success: boolean;
  message: string;
  latency_ms?: number;
  model_count?: number;
  models?: string[];
}

/** 与 ThinkWatch Lite / Codex 客户端一致的 ChatGPT 套餐展示名称映射 */
const CHATGPT_PLANS: Record<string, string> = {
  free: 'Free',
  go: 'Go',
  plus: 'Plus',
  pro: 'Pro 200',
  prolite: 'Pro 100',
  promax: 'Pro 500',
  team: 'Business',
  business: 'Enterprise',
  self_serve_business_prolite: 'Business Premium',
  self_serve_business_usage_based: 'Business',
  enterprise: 'Enterprise',
  ent26: 'Enterprise',
  enterprise_cbp_automation: 'Enterprise (Automation)',
  enterprise_cbp_usage_based: 'Enterprise',
  edu: 'Edu',
  edu_plus: 'Edu Plus',
  edu_pro: 'Edu Pro',
};

export function chatgptPlanLabel(plan: string | null | undefined): string | null {
  if (!plan) return null;
  return Object.hasOwn(CHATGPT_PLANS, plan) ? CHATGPT_PLANS[plan] : plan;
}
