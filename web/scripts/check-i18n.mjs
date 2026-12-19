#!/usr/bin/env node
// 校验控制台全部 6 种语言包（en / zh / zh-TW / ja / ko / es）与安全规则多语言目录：
//   1. 6 份主语言包键集合与 en.json 100% 对称、值非空且 {{var}} 插值占位符集合一致
//   2. 5 份非英文安全规则目录（guard.{zh,zh-TW,ja,ko,es}.json）键集合对称且值非空
//   3. src/ 中静态引用与 DYNAMIC_ENUMS 展开键全部存在于 en.json
//   4. en.json 中不存在未被引用的死键
//
// 任意一项不通过即以退出码 1 退出，可直接接入 CI。

import { readFileSync, readdirSync, statSync } from 'node:fs';
import { join, dirname, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';

const __dirname = dirname(fileURLToPath(import.meta.url));
const webRoot = resolve(__dirname, '..');
const srcDir = join(webRoot, 'src');
const LOCALES = ['en', 'zh', 'zh-TW', 'ja', 'ko', 'es'];
const GUARD_LOCALES = ['zh', 'zh-TW', 'ja', 'ko', 'es'];
const enPath = join(webRoot, 'src/i18n/en.json');

// Dynamic template-literal patterns → list of enum values the variable(s)
// can take. The pattern is the raw inside of the backticks, e.g.
// `limits.period_${cap.period}` → key "limits.period_${...}". We resolve
// on the literal pattern after collapsing the ${...} placeholder to
// `${_}`, then substitute each value to produce concrete keys.
//
// If a source file's dynamic pattern isn't listed here, it falls back to
// being reported as "skipped" so the author is prompted to add it.

// The security page (src/routes/gateway/security/). Guard ids mirror the
// rule view `GET /api/admin/security` returns (thinkwatch-core's tw-guard).
const GUARD_IDS = ['redact', 'inspect_tools', 'content'];
const GUARD_COPY = [
  'name', 'lead', 'nowEnforce', 'testTitle', 'createTitle', 'editTitle',
  'nameHint', 'namePlaceholder', 'samplePlaceholder',
];
const RULE_ACTIONS = ['placeholder', 'cut', 'block', 'strip', 'replace', 'record'];

// Rule names, reasons, descriptions and group names come with the rule view
// from thinkwatch-core in both languages (`name_zh`, `why_zh`, `about_zh`,
// `kinds`); the console keeps no table of them.

const DYNAMIC_ENUMS = {
  ...Object.fromEntries(
    GUARD_COPY.map((field) => ['contentSecurity.guard.${_}.' + field, GUARD_IDS]),
  ),
  'contentSecurity.summary.${_}': ['enforce', 'observe', 'off'],
  'contentSecurity.ruleAction.${_}': RULE_ACTIONS,
  'contentSecurity.mode.${_}': ['enforce', 'observe', 'off'],
  'contentSecurity.now.${_}': ['observe', 'off'],
  'contentSecurity.scope.${_}': ['request', 'response'],
  'contentSecurity.scopeChoice.${_}': ['request', 'response', 'both'],
  'contentSecurity.dialog.testAsSide.${_}': ['request', 'response'],
  'contentSecurity.dialog.modeNote.${_}': ['observe', 'off'],
  // Where a saved secret came from (`sources[].kind` of a redaction event).
  'contentSecurity.log.source.${_}': ['upstream-key'],
  'contentSecurity.dialog.match.${_}': ['contains', 'regex', 'codepoints'],
  'contentSecurity.dialog.regexHint.${_}': GUARD_IDS,
  'contentSecurity.dialog.actionWhat.${_}': RULE_ACTIONS,
  'limits.surfaceShort_${_}': ['ai_gateway', 'mcp_gateway', 'console'],
  'limits.surface_${_}': ['ai_gateway', 'mcp_gateway', 'console'],
  'limits.period_${_}': ['daily', 'weekly', 'monthly'],
  'apiKeys.surface_${_}': ['ai_gateway', 'mcp_gateway', 'console'],
  'apiKeys.surfaceShort_${_}': ['ai_gateway', 'mcp_gateway', 'console'],
  // Mirrors the resource names that the backend hands out in
  // `crates/server/src/handlers/roles.rs`. Keep in sync — an entry that
  // exists in the backend catalog but not here will silently fall
  // through to the raw key (shown uppercased) in the permission tree.
  'permissions.resource.${_}': [
    'ai_gateway', 'mcp_gateway', 'api_keys', 'providers', 'mcp_servers',
    'models', 'users', 'teams', 'team_members', 'sessions',
    'roles', 'analytics', 'logs', 'log_forwarders',
    'webhooks', 'content_filter', 'pii_redactor', 'rate_limits',
    'settings', 'system',
  ],
  'permissions.action.${_}': [
    'use', 'read', 'create', 'update', 'delete', 'rotate', 'rotate_key',
    'revoke', 'write', 'read_own', 'read_team', 'read_all',
    'configure_oidc', 'edit_system',
  ],
  'roles.template_${_}': ['gateway_user', 'read_only', 'ops_admin', 'analytics_only'],
  'logs.preset.${_}': ['last1h', 'last6h', 'last24h', 'last3d', 'last7d', 'last30d'],
  // Column labels for the unified logs table — `getColumns` in
  // src/routes/logs.tsx wraps each label through `t('logs.col.<key>')`.
  // Keep in sync with the union of column keys across categories
  // (gateway, mcp, audit, access, app).
  'logs.col.${_}': [
    'time', 'model', 'provider', 'upstream', 'in', 'out', 'cost',
    'latency', 'status', 'tool', 'server', 'duration', 'user',
    'action', 'resource', 'ip', 'apiKeyId', 'method', 'path', 'port', 'level',
    'target', 'message', 'span',
  ],
  // Tags emitted by the Promise.all loader in src/routes/admin/settings.tsx.
  // Keep in lockstep with the `tag('<name>', ...)` calls there.
  'settingsPage.loadKey.${_}': ['serverInfo', 'auditConfig', 'settings', 'health', 'roles'],
  'settings.logging.categoryHints.${_}': ['audit', 'gateway', 'mcp', 'access', 'app'],
  'models.webTools.${_}': ['maxResults', 'readPages', 'pageChars', 'timeout', 'concurrency', 'interval', 'cache', 'maxCalls'],
  'mcpStore.category.${_}': [
    'developer', 'database', 'communication', 'cloud',
    'utility', 'knowledge', 'productivity',
  ],
  'mcpServers.authModeBadge.${_}.title': ['oauth', 'static', 'direct'],
  'mcpServers.authModeBadge.${_}.description': ['oauth', 'static', 'direct'],
  'mcpServers.credentialOwnerBadge.${_}.title': ['per_user', 'admin_shared'],
  'mcpServers.credentialOwnerBadge.${_}.description': ['per_user', 'admin_shared'],
  'setup.steps.${_}': ['welcome', 'admin', 'settings', 'complete'],
  'unifiedLogs.${_}': ['audit', 'gateway', 'mcp', 'access', 'app'],
  'unifiedLogs.${_}Desc': ['audit', 'gateway', 'mcp', 'access', 'app'],
  'systemStatus.${_}': ['operational', 'degraded', 'down', 'unknown'],
  'userLimitOverrides.bulk_${_}': ['disable', 'delete'],
  'userLimitOverrides.expiry_${_}': ['4h', '24h', '7d', '30d', 'custom', 'permanent'],
  'userLimitsTab.source_${_}': ['role', 'override'],
  'users.bulk.action_${_}': ['activate', 'deactivate', 'delete'],
  // Conditional ternary — enumerate the three literal outcomes.
  "common.${_}": ['healthy', 'down', 'unknown'],
  'limits.metric_${_}': ['requests', 'tokens'],
  // Tier names come from crates/server/src/handlers/usage_license.rs::tiers()
  // lowercased client-side. Keep in sync with the backend array.
  'usageLicense.tier.${_}': ['starter', 'growth', 'scale', 'enterprise', 'custom'],
  'stats.metric.${_}': ['requests', 'tokens', 'cost', 'success', 'latency', 'cache'],
  'stats.group.${_}': ['model', 'provider', 'api_key', 'user', 'team', 'cost_center'],
  'stats.period.${_}': ['today', 'yesterday', '24h', '7d', '30d', 'mtd'],
  'stats.chart.${_}': ['area', 'bar', 'line'],
  'stats.${_}': ['hour', 'day'],
  'dashboard.range.${_}': ['24h', '7d', '30d'],
  'models.costPreview.${_}': ['input', 'output'],
  // Routing strategy / affinity / circuit-breaker enums — kept in
  // lockstep with crates/gateway/src/strategy.rs::RoutingStrategy
  // and crates/gateway/src/router.rs::AffinityMode.
  'models.strategy.${_}': ['weighted', 'latency', 'health', 'latency_health'],
  'providers.usageMeasures.${_}': ['requests', 'tokens', 'cost'],
  'providers.usagePeriods.${_}': ['minute', 'hour', 'day', 'week', 'month'],
  'providers.balancePeriod.${_}': ['today', 'month', 'total'],
  'providers.balanceSources.${_}': ['auto', 'off', 'openrouter', 'deepseek', 'moonshot', 'sub2api', 'newapi', 'thinkwatch'],
  'providers.coreMsg.${_}': [
    'l1_timeout', 'l1_unreachable', 'l1_config_system_proxy', 'l1_config_invalid_env_proxy',
    'l1_config_proxy_undefined', 'l1_config_bad_url', 'l1_config_unsupported_scheme',
    'l1_config_no_host', 'l1_config_proxy_addr_form', 'l1_config_proxy_addr_ipv6_form',
    'l1_config_proxy_addr_ipv6_brackets', 'l1_config_proxy_port_not_a_number',
    'l1_dns_timeout', 'l1_dns_failed', 'l1_dns_no_records',
    'l1_tcp_refused', 'l1_tcp_timeout', 'l1_tcp_unreachable', 'l1_tcp_failed',
    'l1_io_refused', 'l1_io_reset', 'l1_io_aborted', 'l1_io_timed_out',
    'l1_io_addr_not_available', 'l1_io_not_found', 'l1_io_permission_denied',
    'l1_io_eof', 'l1_io_broken_pipe', 'l1_io_host_unreachable', 'l1_io_network_unreachable',
    'l1_tls_bad_hostname', 'l1_tls_failed', 'l1_tls_cert_expired',
    'l1_tls_cert_untrusted_issuer', 'l1_tls_cert_invalid',
    'l1_socks5_not_socks5', 'l1_socks5_auth_required', 'l1_socks5_credentials_too_long',
    'l1_socks5_auth_rejected', 'l1_socks5_no_acceptable_auth', 'l1_socks5_unsupported_auth',
    'l1_socks5_host_too_long', 'l1_socks5_unknown_address_type', 'l1_socks5_general_failure',
    'l1_socks5_not_allowed', 'l1_socks5_network_unreachable', 'l1_socks5_host_unreachable',
    'l1_socks5_connection_refused', 'l1_socks5_ttl_expired', 'l1_socks5_command_unsupported',
    'l1_socks5_address_type_unsupported', 'l1_socks5_rejected',
    'l1_http_proxy_headers_too_large', 'l1_http_proxy_auth_required',
    'l1_http_proxy_unreadable_response', 'l1_http_proxy_connect_rejected',
    'gw_balance_rejected', 'gw_balance_status', 'gw_balance_unrecognized',
    'gw_balance_timeout', 'gw_balance_connect', 'gw_balance_request_failed',
  ],
  'models.affinity.${_}': ['none', 'provider', 'route'],
  'models.health.${_}': ['closed', 'open', 'half_open'],
  // describeApiError in src/lib/api.ts builds `errors.byStatus.${n}` /
  // `errors.byType.${t}` off the wire. Types come from AppError in
  // crates/common/src/errors.rs — keep both arrays in sync with it.
  'errors.byStatus.${_}': ['401', '403', '404', '429', '503'],
  'errors.byType.${_}': [
    'unauthorized', 'forbidden', 'not_found', 'bad_request',
    'rate_limited', 'conflict', 'service_unavailable', 'internal_error',
    'totp_enrollment_required',
  ],
};

// Normalize an observed dynamic pattern (from source) to the form used as
// a key in DYNAMIC_ENUMS: replace every ${...} with ${_}.
function normalizeDynamic(pattern) {
  return pattern.replace(/\$\{[^}]*\}/g, '${_}');
}

const RED = '\x1b[31m';
const GREEN = '\x1b[32m';
const YELLOW = '\x1b[33m';
const RESET = '\x1b[0m';

function flattenMap(obj, prefix = '', out = new Map()) {
  for (const [k, v] of Object.entries(obj)) {
    const path = prefix ? `${prefix}.${k}` : k;
    if (v && typeof v === 'object' && !Array.isArray(v)) {
      flattenMap(v, path, out);
    } else {
      out.set(path, v);
    }
  }
  return out;
}

function extractPlaceholders(str) {
  if (typeof str !== 'string') return [];
  const matches = str.match(/\{\{[^}]+\}\}/g) || [];
  return [...new Set(matches)].sort();
}

function walk(dir, exts = ['.ts', '.tsx']) {
  const out = [];
  for (const name of readdirSync(dir)) {
    if (name.startsWith('.') || name === 'node_modules' || name === 'dist') continue;
    const full = join(dir, name);
    const s = statSync(full);
    if (s.isDirectory()) {
      out.push(...walk(full, exts));
    } else if (exts.some((e) => name.endsWith(e))) {
      out.push(full);
    }
  }
  return out;
}

// Match: t('foo.bar') / t("foo.bar") / t(`foo.bar`) — but NOT t(`foo.${x}`)
// For template literal `t(\`foo.${x}\`)` we report as dynamic.
const T_CALL = /\bt\(\s*(['"`])([^'"`$)]+)\1/g;
// Dynamic forms:
//   (a) direct — t(`foo.${x}`)
//   (b) bare   — `foo.${x}` on its own line (e.g. assigned then passed to t()).
//       We accept any template literal whose prefix looks like a dotted
//       i18n key. False positives are harmless — they just add entries
//       to the "no DYNAMIC_ENUMS" warning list until you resolve them.
const T_DYNAMIC = /\bt\(\s*`([^`]*\$\{[^}]*\}[^`]*)`/g;
const T_DYNAMIC_BARE = /`([a-zA-Z][\w]*(?:\.[a-zA-Z][\w]*)+[^`]*\$\{[^}]*\}[^`]*)`/g;
// Plain string literal that looks like an i18n key — used both for static
// `t(key)` indirection (store key in variable, then call t) and for the
// unused-keys audit below. Same shape as an i18n key: at least one dot.
const KEY_LITERAL = /(['"`])([a-zA-Z][\w]*(?:\.[a-zA-Z][\w]*)+)\1/g;

function extractTKeys(file) {
  const src = readFileSync(file, 'utf8');
  const keys = new Set();
  const literalKeys = new Set();
  const dynamic = new Set();
  let m;
  while ((m = T_CALL.exec(src)) !== null) {
    const key = m[2];
    if (/^[a-zA-Z][\w]*(\.[a-zA-Z][\w]*)+$/.test(key)) keys.add(key);
  }
  while ((m = T_DYNAMIC.exec(src)) !== null) dynamic.add(m[1]);
  while ((m = T_DYNAMIC_BARE.exec(src)) !== null) dynamic.add(m[1]);
  while ((m = KEY_LITERAL.exec(src)) !== null) literalKeys.add(m[2]);
  return { keys, dynamic, literalKeys };
}

// ---------------------------------------------------------------------------
// Step 1: 6 语言主包键对称、非空值与 {{var}} 插值占位符校验 + 安全规则目录校验
// ---------------------------------------------------------------------------

const en = JSON.parse(readFileSync(enPath, 'utf8'));
const enMap = flattenMap(en);
const enKeys = new Set(enMap.keys());

let failed = false;

for (const locale of LOCALES) {
  const localePath = join(webRoot, `src/i18n/${locale}.json`);
  const data = JSON.parse(readFileSync(localePath, 'utf8'));
  const map = flattenMap(data);
  const keys = new Set(map.keys());

  const missing = [...enKeys].filter((k) => !keys.has(k));
  const extra = [...keys].filter((k) => !enKeys.has(k));
  const emptyVals = [];
  const placeholderMismatches = [];

  for (const [k, val] of map) {
    if (typeof val !== 'string' || val.trim().length === 0) {
      emptyVals.push(k);
      continue;
    }
    if (locale !== 'en' && enMap.has(k)) {
      const expected = extractPlaceholders(enMap.get(k));
      const actual = extractPlaceholders(val);
      if (expected.join('|') !== actual.join('|')) {
        placeholderMismatches.push({ key: k, expected, actual });
      }
    }
  }

  if (missing.length > 0) {
    console.error(`${RED}✗ Keys present in en.json but missing in ${locale}.json:${RESET}`);
    for (const k of missing) console.error(`    ${k}`);
    failed = true;
  }
  if (extra.length > 0) {
    console.error(`${RED}✗ Keys present in ${locale}.json but missing in en.json:${RESET}`);
    for (const k of extra) console.error(`    ${k}`);
    failed = true;
  }
  if (emptyVals.length > 0) {
    console.error(`${RED}✗ Empty or non-string values in ${locale}.json:${RESET}`);
    for (const k of emptyVals) console.error(`    ${k}`);
    failed = true;
  }
  if (placeholderMismatches.length > 0) {
    console.error(`${RED}✗ Placeholder mismatch in ${locale}.json:${RESET}`);
    for (const { key, expected, actual } of placeholderMismatches) {
      console.error(`    ${key}: expected [${expected.join(', ')}], got [${actual.join(', ')}]`);
    }
    failed = true;
  }
}

// 校验安全规则 5 份非英文目录与 guard.zh.json 键集合对称
const baseGuardPath = join(webRoot, 'src/routes/gateway/security/guard.zh.json');
const baseGuardMap = flattenMap(JSON.parse(readFileSync(baseGuardPath, 'utf8')));
const baseGuardKeys = new Set(baseGuardMap.keys());

for (const locale of GUARD_LOCALES) {
  const guardPath = join(webRoot, `src/routes/gateway/security/guard.${locale}.json`);
  const gMap = flattenMap(JSON.parse(readFileSync(guardPath, 'utf8')));
  const gKeys = new Set(gMap.keys());
  const missing = [...baseGuardKeys].filter((k) => !gKeys.has(k));
  const extra = [...gKeys].filter((k) => !baseGuardKeys.has(k));
  const emptyVals = [...gMap.entries()]
    .filter(([, v]) => typeof v !== 'string' || v.trim().length === 0)
    .map(([k]) => k);

  if (missing.length > 0 || extra.length > 0 || emptyVals.length > 0) {
    console.error(`${RED}✗ guard.${locale}.json parity check failed:${RESET}`);
    for (const k of missing) console.error(`    missing: ${k}`);
    for (const k of extra) console.error(`    extra: ${k}`);
    for (const k of emptyVals) console.error(`    empty: ${k}`);
    failed = true;
  }
}

if (!failed) {
  console.log(
    `${GREEN}✓${RESET} ${LOCALES.length}-locale parity (${LOCALES.join('/')}): ${enKeys.size} keys & ${baseGuardKeys.size} guard entries`,
  );
}

// ---------------------------------------------------------------------------
// Step 2: every used key exists in en.json
// ---------------------------------------------------------------------------

const usedKeys = new Set();
const referencedLiterals = new Set(); // strings matching the key shape
const dynamicHits = new Map(); // pattern -> file
for (const file of walk(srcDir)) {
  const { keys, dynamic, literalKeys } = extractTKeys(file);
  for (const k of keys) usedKeys.add(k);
  for (const k of literalKeys) referencedLiterals.add(k);
  for (const d of dynamic) {
    if (!dynamicHits.has(d)) dynamicHits.set(d, file);
  }
}

const undefinedKeys = [...usedKeys].filter((k) => !enKeys.has(k));
if (undefinedKeys.length > 0) {
  console.error(`${RED}✗ Keys referenced in source but missing from en.json:${RESET}`);
  for (const k of undefinedKeys.sort()) console.error(`    ${k}`);
  failed = true;
} else {
  console.log(`${GREEN}✓${RESET} all ${usedKeys.size} statically-used keys exist in en.json`);
}

// ---------------------------------------------------------------------------
// Step 3: expand each dynamic pattern via DYNAMIC_ENUMS and verify
// ---------------------------------------------------------------------------

const unresolvedPatterns = [];
const missingDynamicKeys = [];
const expandedDynamicKeys = new Set();
let resolvedPatternCount = 0;
let resolvedKeyCount = 0;

for (const [pattern, file] of dynamicHits) {
  const norm = normalizeDynamic(pattern);
  const values = DYNAMIC_ENUMS[norm];
  if (!values) {
    unresolvedPatterns.push({ pattern, file });
    continue;
  }
  resolvedPatternCount += 1;
  for (const v of values) {
    const key = norm.replace('${_}', v);
    resolvedKeyCount += 1;
    expandedDynamicKeys.add(key);
    if (!enKeys.has(key)) {
      missingDynamicKeys.push({ key, pattern, file });
    }
  }
}

if (missingDynamicKeys.length > 0) {
  console.error(
    `${RED}✗ Dynamic keys expanded from DYNAMIC_ENUMS but missing from en.json:${RESET}`,
  );
  for (const { key, pattern } of missingDynamicKeys) {
    console.error(`    ${key}  (from \`${pattern}\`)`);
  }
  failed = true;
} else if (resolvedPatternCount > 0) {
  console.log(
    `${GREEN}✓${RESET} ${resolvedPatternCount} dynamic pattern(s) expanded — all ${resolvedKeyCount} enumerated keys exist`,
  );
}

if (unresolvedPatterns.length > 0) {
  console.error(
    `${RED}✗ ${unresolvedPatterns.length} dynamic pattern(s) lack a DYNAMIC_ENUMS entry — declare the enum so all keys can be verified:${RESET}`,
  );
  for (const { pattern, file } of unresolvedPatterns) {
    console.error(`    \`${pattern}\` in ${file.replace(webRoot + '/', '')}`);
  }
  failed = true;
}

// ---------------------------------------------------------------------------
// Step 4: every en.json key is actually referenced somewhere.
//
// A key counts as referenced if it appears as:
//   - a static t('foo.bar') call, OR
//   - a plain string literal matching the dotted-key shape (covers
//     indirection like `const k = 'foo.bar'; t(k)`), OR
//   - an expansion of a dynamic pattern registered in DYNAMIC_ENUMS.
//
// With step 3 failing on unresolved patterns, we know every dynamic-key
// namespace is enumerated — so anything left unreferenced here is dead.
// ---------------------------------------------------------------------------

const unusedKeys = [];
for (const key of enKeys) {
  if (usedKeys.has(key)) continue;
  if (referencedLiterals.has(key)) continue;
  if (expandedDynamicKeys.has(key)) continue;
  unusedKeys.push(key);
}

if (unusedKeys.length > 0) {
  console.error(
    `${RED}✗ ${unusedKeys.length} key(s) in en.json are not referenced anywhere in src/ — delete them or wire them up:${RESET}`,
  );
  for (const k of unusedKeys.sort()) console.error(`    ${k}`);
  failed = true;
} else {
  console.log(`${GREEN}✓${RESET} every en.json key is referenced (no dead keys)`);
}

process.exit(failed ? 1 : 0);
