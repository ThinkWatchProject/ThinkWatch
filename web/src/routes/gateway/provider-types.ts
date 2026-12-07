import type { ProviderOptions } from './provider-options-draft';

export interface Provider {
  id: string;
  name: string;
  display_name: string;
  provider_type: string;
  base_url: string;
  is_active: boolean;
  /**
   * Header values arrive redacted — the server never ships the stored
   * ciphertext. `encrypted` marks the ones that have a saved secret;
   * re-submitting them blank keeps it (see `merge_headers_for_storage`).
   */
  config_json?: { preset?: string; options?: ProviderOptions; aws_access_key_id?: string; signed_in?: 'zai' | 'bigmodel'; upstream_protocol?: string; headers?: { key: string; value: string; encrypted?: boolean }[] };
  /**
   * The slowest generation a stream may keep up, in tokens per second
   * over `min_speed_window_secs` seconds. `null` ⇒ off.
   */
  min_speed_tokens_per_sec: number | null;
  min_speed_window_secs: number;
  created_at: string;
}

export interface TestResult {
  success: boolean;
  message: string;
  latency_ms?: number;
  model_count?: number;
  models?: string[];
}
