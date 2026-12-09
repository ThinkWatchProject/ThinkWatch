import type { TFunction } from 'i18next';

/**
 * Core（tw-gateway / tw-types）返回的结构化消息：
 * `code` 为稳定点分错误码，`args` 为字符串插值参数，`text` 为英文回退文案。
 */
export interface CoreMsg {
  code: string;
  args?: Record<string, string>;
  text: string;
}

export const CORE_MSG_KEYS = [
  'l1_timeout',
  'l1_unreachable',
  'l1_config_system_proxy',
  'l1_config_invalid_env_proxy',
  'l1_config_proxy_undefined',
  'l1_config_bad_url',
  'l1_config_unsupported_scheme',
  'l1_config_no_host',
  'l1_config_proxy_addr_form',
  'l1_config_proxy_addr_ipv6_form',
  'l1_config_proxy_addr_ipv6_brackets',
  'l1_config_proxy_port_not_a_number',
  'l1_dns_timeout',
  'l1_dns_failed',
  'l1_dns_no_records',
  'l1_tcp_refused',
  'l1_tcp_timeout',
  'l1_tcp_unreachable',
  'l1_tcp_failed',
  'l1_io_refused',
  'l1_io_reset',
  'l1_io_aborted',
  'l1_io_timed_out',
  'l1_io_addr_not_available',
  'l1_io_not_found',
  'l1_io_permission_denied',
  'l1_io_eof',
  'l1_io_broken_pipe',
  'l1_io_host_unreachable',
  'l1_io_network_unreachable',
  'l1_tls_bad_hostname',
  'l1_tls_failed',
  'l1_tls_cert_expired',
  'l1_tls_cert_untrusted_issuer',
  'l1_tls_cert_invalid',
  'l1_socks5_not_socks5',
  'l1_socks5_auth_required',
  'l1_socks5_credentials_too_long',
  'l1_socks5_auth_rejected',
  'l1_socks5_no_acceptable_auth',
  'l1_socks5_unsupported_auth',
  'l1_socks5_host_too_long',
  'l1_socks5_unknown_address_type',
  'l1_socks5_general_failure',
  'l1_socks5_not_allowed',
  'l1_socks5_network_unreachable',
  'l1_socks5_host_unreachable',
  'l1_socks5_connection_refused',
  'l1_socks5_ttl_expired',
  'l1_socks5_command_unsupported',
  'l1_socks5_address_type_unsupported',
  'l1_socks5_rejected',
  'l1_http_proxy_headers_too_large',
  'l1_http_proxy_auth_required',
  'l1_http_proxy_unreadable_response',
  'l1_http_proxy_connect_rejected',
  'gw_balance_rejected',
  'gw_balance_status',
  'gw_balance_unrecognized',
  'gw_balance_timeout',
  'gw_balance_connect',
  'gw_balance_request_failed',
] as const;

type CoreMsgKey = (typeof CORE_MSG_KEYS)[number];

const KNOWN_CORE_MSG_KEYS = new Set<string>(CORE_MSG_KEYS);

/**
 * 将 Core 的结构化 `Msg` 按当前界面语言翻译；未收录的底层透传码直接展示原文 `text`。
 */
export function formatCoreMsg(msg: CoreMsg | null | undefined, t: TFunction): string {
  if (!msg) return '';
  const normalized = msg.code.replace(/\./g, '_');
  if (KNOWN_CORE_MSG_KEYS.has(normalized)) {
    const key = normalized as CoreMsgKey;
    return t(`providers.coreMsg.${key}`, msg.args ?? {});
  }
  return msg.text;
}
