// Types and pure helpers for the Settings page.
//
// Extracted out of the main settings.tsx to make the page file
// merely large instead of unmanageable. The page component still
// owns all editable state and the save flow — this file holds
// the data shapes and the value-coercion helpers.

export interface SystemInfo {
  version: string;
  uptime: string;
  rust_version: string;
  server_host: string;
  gateway_port: number;
  console_port: number;
  public_protocol: string;
  public_host: string;
  public_port: number;
}

/// Response of GET /api/admin/settings/oidc — bundles everything
/// the wizard needs in one round-trip.
export interface OidcSettings {
  active: OidcActiveSnapshot;
  draft: OidcDraftSnapshot | null;
  test_result: OidcTestResult | null;
  default_redirect_url: string;
}

export interface OidcActiveSnapshot {
  enabled: boolean;
  /// True when the active config was successfully discovered at
  /// startup. `enabled && configured` is the live-SSO predicate.
  configured: boolean;
  issuer_url: string | null;
  client_id: string | null;
  redirect_url: string | null;
  has_secret: boolean;
  email_claim: string;
  name_claim: string;
  provider_preset: string | null;
}

export interface OidcDraftSnapshot {
  provider_preset: string | null;
  issuer_url: string | null;
  client_id: string | null;
  redirect_url: string | null;
  has_secret: boolean;
  email_claim: string | null;
  name_claim: string | null;
}

export interface OidcTestResult {
  passed: boolean;
  /// Unix epoch seconds.
  at: number;
  error: string | null;
  claims_preview: {
    subject: string;
    email: string | null;
    name: string | null;
    issuer: string;
  } | null;
}

export interface OidcDiscoveryMetadata {
  issuer: string;
  authorization_endpoint: string;
  token_endpoint: string;
  userinfo_endpoint?: string;
  jwks_uri?: string;
}

export interface AuditConfig {
  clickhouse_url: string;
  clickhouse_db: string;
  connected: boolean;
}

export interface SettingEntry {
  key: string;
  value: unknown;
  category: string;
  description: string;
  updated_at: string;
}

/// Look up a setting value by `<category>.<shortKey>` from the
/// grouped response of GET /api/admin/settings.
export function getSettingValue(
  settings: Record<string, SettingEntry[]>,
  category: string,
  shortKey: string,
): unknown {
  const entries = settings[category];
  if (!Array.isArray(entries)) return undefined;
  const fullKey = `${category}.${shortKey}`;
  const entry = entries.find((e) => e.key === fullKey);
  return entry?.value;
}

/// Coerce an unknown setting value into a number with a fallback.
export function num(v: unknown, fallback = 0): number {
  if (v === undefined || v === null || v === '') return fallback;
  const n = Number(v);
  return Number.isNaN(n) ? fallback : n;
}

/// Coerce an unknown setting value into a string with a fallback.
export function str(v: unknown, fallback = ''): string {
  if (v === undefined || v === null) return fallback;
  return String(v);
}
