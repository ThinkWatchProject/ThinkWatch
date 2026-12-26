import type { ZodType } from 'zod';
import type { BrowserSessionInfo } from './crypto-store';

export const API_BASE = import.meta.env.VITE_API_BASE ?? '';

interface ApiOptions<T = unknown> {
  method?: string;
  body?: unknown;
  headers?: Record<string, string>;
  /// Optional zod schema. When provided, the response is validated at
  /// runtime — a schema mismatch is logged via console.error AND throws,
  /// so callers find out immediately if the backend changes shape.
  schema?: ZodType<T>;
  /// Quietly reject an anonymous 401 on background authentication probes.
  no401Redirect?: boolean;
  /// Optional AbortSignal for cancelling in-flight requests (e.g. from
  /// useEffect cleanup). Passed through to the underlying fetch call.
  signal?: AbortSignal;
}

// --- Auth model ---
//
// Access and refresh tokens live in HttpOnly cookies set by the
// server on login/refresh/SSO. The browser auto-attaches them to
// every request to the same origin (we use credentials: 'include'
// below for the explicit declaration). The page JS NEVER reads
// access_token / refresh_token — they're not in localStorage and
// they can't be read out of the cookie either, so an XSS payload
// can't exfiltrate them.
//
// Request signing uses ECDSA P-256 with a client-generated key pair.
// The private key is non-extractable (stored in IndexedDB) so XSS
// cannot exfiltrate it. After login, the client generates a key pair
// and registers the public key with the server via POST /api/auth/register-key.
// No secret travels from server to client.
//
// `permissions` for hasPermission() come from the /api/auth/me
// response (cached in `permissionsCache` below). The JWT cookie is
// opaque to the client, so claims have to come over the wire.

let permissionsCache: Set<string> = new Set();
let deniedPermissionsCache: Set<string> = new Set();

export function setCachedPermissions(perms: string[] | undefined, denied?: string[]): void {
  permissionsCache = new Set(perms ?? []);
  deniedPermissionsCache = new Set(denied ?? []);
}

export function clearCachedPermissions(): void {
  permissionsCache = new Set();
  deniedPermissionsCache = new Set();
}

// --- ECDSA P-256 Signing (Web Crypto API) ---

/** Base64url-encode a Uint8Array (no padding). */
function base64urlEncode(bytes: Uint8Array): string {
  let binary = '';
  for (const b of bytes) binary += String.fromCharCode(b);
  return btoa(binary).replace(/\+/g, '-').replace(/\//g, '_').replace(/=+$/, '');
}

async function signRequest(
  method: string,
  path: string,
  bodyStr: string | undefined,
  privateKey?: CryptoKey,
): Promise<Record<string, string>> {
  if (!privateKey) return {};

  const timestamp = Math.floor(Date.now() / 1000).toString();
  const nonce = crypto.randomUUID();

  // SHA-256 of body
  const bodyBytes = new TextEncoder().encode(bodyStr ?? '');
  const bodyHash = Array.from(new Uint8Array(await crypto.subtle.digest('SHA-256', bodyBytes)))
    .map(b => b.toString(16).padStart(2, '0'))
    .join('');

  // String-to-sign (same format as before)
  const stringToSign = `${method.toUpperCase()}\n${path}\n${timestamp}\n${nonce}\n${bodyHash}`;

  // Sign with ECDSA P-256 + SHA-256
  const sigBytes = new Uint8Array(
    await crypto.subtle.sign(
      { name: 'ECDSA', hash: 'SHA-256' },
      privateKey,
      new TextEncoder().encode(stringToSign),
    ),
  );

  return {
    'X-Signature-Timestamp': timestamp,
    'X-Signature-Nonce': nonce,
    'X-Signature': `ecdsa-p256:${base64urlEncode(sigBytes)}`,
  };
}

/**
 * Generate an ECDSA key pair and register the public key with the server.
 * Called after login, register, SSO callback, and token refresh.
 *
 * Cross-tab coordination: two tabs both refreshing at roughly the same
 * time used to each generate a fresh key and POST it to /register-key,
 * with whichever request arrived second silently invalidating the
 * first tab's signing capability. We now (a) serialise via
 * `navigator.locks` so only one tab is inside the critical section at
 * a time, and (b) skip the re-generate if another tab finished one
 * very recently (5s window). The IDB key entry is shared across tabs
 * for the same origin, so the late-arriving tab just reads what the
 * winner wrote.
 */
const KEYPAIR_LAST_REGISTERED_KEY = 'thinkwatch_keypair_last_registered_ms';
const KEYPAIR_REUSE_WINDOW_MS = 5_000;

async function doRegisterKeyPair(): Promise<void> {
  const { generateAndStoreKeyPair } = await import('./crypto-store');
  const publicJwk = await generateAndStoreKeyPair();
  const res = await fetch(`${API_BASE}/api/auth/register-key`, {
    method: 'POST',
    credentials: 'include',
    headers: { 'Content-Type': 'application/json' },
    body: JSON.stringify({ public_key: publicJwk }),
  });
  // A rejected registration leaves the browser holding a private key
  // the server never accepted: every signed request after this point
  // fails verification, which surfaces as the session mysteriously
  // ending rather than as the failure it is. Fail here, where the
  // caller can still say what went wrong.
  if (!res.ok) {
    throw new Error(`register-key failed with ${res.status}`);
  }
  try {
    localStorage.setItem(KEYPAIR_LAST_REGISTERED_KEY, String(Date.now()));
  } catch {
    // Private-mode browsers throw on localStorage write; skipping the
    // throttle is fine — `navigator.locks` still serialises.
  }
}

export async function registerKeyPair(): Promise<void> {
  const inWindow = () => {
    try {
      const ts = parseInt(localStorage.getItem(KEYPAIR_LAST_REGISTERED_KEY) ?? '0', 10);
      return Date.now() - ts < KEYPAIR_REUSE_WINDOW_MS;
    } catch {
      return false;
    }
  };

  if (typeof navigator !== 'undefined' && 'locks' in navigator) {
    await navigator.locks.request('thinkwatch-register-keypair', async () => {
      if (inWindow()) return;
      await doRegisterKeyPair();
    });
    return;
  }
  // Fallback for environments without the Web Locks API (older
  // browsers / jsdom in tests). No cross-tab coordination, but the
  // throttle still avoids back-to-back regenerations within one tab.
  if (inWindow()) return;
  await doRegisterKeyPair();
}

interface BrowserSignInResponse {
  session?: BrowserSessionInfo;
}

function withSessionLock<T>(operation: () => Promise<T>): Promise<T> {
  return navigator.locks
    ? navigator.locks.request('thinkwatch-browser-session', operation)
    : operation();
}

export async function startBrowserSession<T extends BrowserSignInResponse>(
  path: string,
  body: unknown,
): Promise<T> {
  return withSessionLock(async () => {
    const { generateKeyPair, saveSigningKey } = await import('./crypto-store');
    const pair = await generateKeyPair();
    const result = await api<T>(path, {
      method: 'POST',
      body,
      headers: { 'X-ThinkWatch-Browser-Key': JSON.stringify(pair.publicJwk) },
      no401Redirect: true,
    });
    if (result.session) await saveSigningKey(pair, result.session);
    return result;
  });
}

const REFRESH_PATH = '/api/auth/refresh';
let refreshPromise: Promise<void> | null = null;
const authChannel = typeof BroadcastChannel === 'undefined'
  ? null : new BroadcastChannel('thinkwatch-auth');

function notifyLogout() {
  clearCachedPermissions();
  window.dispatchEvent(new CustomEvent('thinkwatch:logged-out'));
}

if (authChannel) {
  authChannel.onmessage = async (event: MessageEvent<{ type: string; sessionId?: string }>) => {
    if (event.data?.type !== 'logged-out') return;
    const { getSigningEntry, clearSigningKey } = await import('./crypto-store');
    const activeId = (await getSigningEntry())?.session?.id;
    if (activeId && activeId !== event.data.sessionId) return;
    await clearSigningKey(event.data.sessionId);
    notifyLogout();
  };
}

async function tryRefreshToken(before?: BrowserSessionInfo): Promise<void> {
  if (refreshPromise) return refreshPromise;

  const refresh = async () => {
    const { getSigningEntry, updateBrowserSession } = await import('./crypto-store');
    const entry = await getSigningEntry();
    const current = entry?.session;
    // Another tab has already updated the shared cookies.
    if (current?.id !== before?.id) throw new ApiError('The signed-in session changed', 409, 'session_refresh_conflict');
    if (current?.revision !== before?.revision) return;
    const headers = current ? await signRequest('POST', REFRESH_PATH, '{}', entry?.privateKey) : {};
    const res = await fetch(`${API_BASE}${REFRESH_PATH}`, {
      method: 'POST',
      credentials: 'include',
      headers: {
        'Content-Type': 'application/json',
        ...(current ? { 'X-ThinkWatch-Browser-Session': '1' } : {}),
        ...headers,
      },
      body: '{}',
    });
    if (!res.ok) throw await responseError(res);
    const data = await res.json();
    if (current && data.session?.id === current.id) {
      await updateBrowserSession(current, data.session);
    }
    if (Array.isArray(data.permissions)) {
      setCachedPermissions(data.permissions, data.denied_permissions);
    }
  };

  refreshPromise = withSessionLock(refresh);
  try {
    await refreshPromise;
  } finally {
    refreshPromise = null;
  }
}

async function expireBrowserSession(expected?: BrowserSessionInfo) {
  const { clearSigningKey, getSigningEntry } = await import('./crypto-store');
  await withSessionLock(async () => {
    const current = (await getSigningEntry())?.session;
    if (current?.id !== expected?.id || current?.revision !== expected?.revision) return;
    await clearSigningKey(expected?.id);
    authChannel?.postMessage({ type: 'logged-out', sessionId: expected?.id });
    notifyLogout();
  });
}

// --- Write notifications ---
//
// Screens keep what they load in the query cache (src/lib/query-client.ts),
// and one write can change what several of them hold: adding a team member
// moves the team list's member count, the user list's team column and the
// team's own page. The screen making a write refreshes what it shows, but it
// rarely knows what else the write touched. Every write passes through
// `api()`, so this is where the cache hears about all of them.

const writeListeners = new Set<() => void>();

/// Run `listener` after every successful request that isn't a GET.
/// Returns a function that unsubscribes it.
export function onSuccessfulWrite(listener: () => void): () => void {
  writeListeners.add(listener);
  return () => {
    writeListeners.delete(listener);
  };
}

function notifyWrite(method: string): void {
  if (method.toUpperCase() === 'GET') return;
  for (const listener of writeListeners) listener();
}

// --- API Client ---

function validate<T>(path: string, json: unknown, schema?: ZodType<T>): T {
  if (!schema) return json as T;
  const parsed = schema.safeParse(json);
  if (!parsed.success) {
    console.error(`API response failed schema validation for ${path}`, parsed.error, json);
    throw new Error(`Invalid response shape from ${path}`);
  }
  return parsed.data;
}

async function responseError(res: Response): Promise<ApiError> {
  const body = await res.json().catch(() => ({}));
  const error = body?.error;
  const message = typeof error === 'string' ? error : error?.message ?? body?.message;
  return apiFailure(message || res.statusText || 'Request failed', res.status, error?.type);
}

export async function api<T>(path: string, options: ApiOptions<T> = {}): Promise<T> {
  const method = options.method ?? 'GET';
  const body = options.body ? JSON.stringify(options.body) : undefined;
  const { getSigningEntry } = await import('./crypto-store');
  const entry = await getSigningEntry();
  const session = entry?.session;
  const send = async (privateKey?: CryptoKey) => fetch(`${API_BASE}${path}`, {
    method,
    credentials: 'include',
    headers: {
      'Content-Type': 'application/json',
      ...await signRequest(method, path, body, privateKey),
      ...options.headers,
    },
    body,
    signal: options.signal,
  });

  const retry = async () => {
    const current = await getSigningEntry();
    if (current?.session?.id !== session?.id) {
      throw new ApiError('The signed-in session changed', 409, 'session_refresh_conflict');
    }
    return send(current?.privateKey);
  };

  let res = await send(entry?.privateKey);
  if (res.status === 401 && !options.headers?.['X-ThinkWatch-Browser-Key']) {
    const error = await responseError(res);
    if (path === '/api/auth/login' || (path === '/api/auth/password' && error.type === 'unauthorized')) {
      throw error;
    }
    try {
      if (error.type === 'session_ended') throw error;
      await tryRefreshToken(session);
    } catch (refreshError) {
      if (refreshError instanceof ApiError && (
        refreshError.type === 'session_ended' || (!session && refreshError.status === 401)
      )) {
        if (session || entry || !options.no401Redirect) {
          await expireBrowserSession(session);
        }
      } else if (refreshError instanceof ApiError && refreshError.type === 'session_refresh_conflict') {
        // A concurrent renewal may have updated the cookies even if
        // this request reached the server with the preceding token.
        res = await retry();
        if (res.ok) {
          notifyWrite(method);
          return validate(path, await res.json(), options.schema);
        }
      }
      throw refreshError;
    }
    res = await retry();
  }

  if (!res.ok) {
    const error = await responseError(res);
    if (error.type === 'session_ended') await expireBrowserSession(session);
    if (res.status === 401 && !session && !options.no401Redirect) {
      await expireBrowserSession();
    }
    throw error;
  }

  notifyWrite(method);
  return validate(path, await res.json(), options.schema);
}

/// Event fired when the server holds this session at TOTP enrollment
/// (the platform started requiring TOTP after this page loaded). The
/// auth hook reloads the signed-in user, which switches the console to
/// the enrollment screen.
export const TOTP_ENROLLMENT_REQUIRED_EVENT = 'thinkwatch:totp-enrollment-required';

function apiFailure(message: string, status: number, type: string | undefined): ApiError {
  if (type === 'totp_enrollment_required' && typeof window !== 'undefined') {
    window.dispatchEvent(new CustomEvent(TOTP_ENROLLMENT_REQUIRED_EVENT));
  }
  return new ApiError(message, status, type);
}

/**
 * Structured API failure carrying the HTTP status + the server's
 * `error.type` tag (`unauthorized`, `forbidden`, `rate_limited`,
 * `service_unavailable`, …) so consumers can render a translated,
 * actionable message instead of a raw English fragment. Toast
 * helpers below pick the i18n key off `type` first, falling back to
 * `status`, finally to the bare server message.
 */
export class ApiError extends Error {
  status: number;
  type?: string;
  constructor(message: string, status: number, type?: string) {
    super(message);
    this.name = 'ApiError';
    this.status = status;
    this.type = type;
  }
}

/**
 * Resolve a translated, actionable message for an API failure.
 *
 * `type` (server-supplied) gives the most specific tag; falling back
 * to status code keeps the mapping working for legacy responses; the
 * raw server message is the last resort when nothing else matches.
 * `t` is passed in instead of imported so this stays usable from
 * non-React contexts (toast handlers in api.ts itself).
 */
export function describeApiError(
  err: unknown,
  t: (key: string, fallback?: { defaultValue?: string }) => string,
): string {
  if (err instanceof ApiError) {
    if (err.type) {
      const typeKey = `errors.byType.${err.type}`;
      const translated = t(typeKey, { defaultValue: '' });
      if (translated) return translated;
    }
    const statusKey = `errors.byStatus.${err.status}`;
    const byStatus = t(statusKey, { defaultValue: '' });
    if (byStatus) return byStatus;
    return err.message;
  }
  if (err instanceof Error) return err.message;
  return t('errors.generic');
}

export const apiGet = <T>(path: string) =>
  api<T>(path, { method: 'GET' });

export const apiPost = <T>(path: string, body: unknown) =>
  api<T>(path, { method: 'POST', body });

export const apiPatch = <T>(path: string, body: unknown) =>
  api<T>(path, { method: 'PATCH', body });

export const apiPut = <T>(path: string, body: unknown) =>
  api<T>(path, { method: 'PUT', body });

export const apiDelete = <T>(path: string) =>
  api<T>(path, { method: 'DELETE' });

/// Returns the cached permission set populated from /api/auth/me.
/// Empty until the auth hook has fetched once. Never throws.
export function currentUserPermissions(): string[] {
  return Array.from(permissionsCache);
}

export function hasPermission(perm: string): boolean {
  if (deniedPermissionsCache.has(perm)) return false;
  return permissionsCache.has(perm);
}

/// Broadcast "logged out" to other tabs so they all clear their
/// in-memory state and redirect together. Used by use-auth's
/// logout flow.
export function broadcastLogout(sessionId?: string): void {
  authChannel?.postMessage({ type: 'logged-out', sessionId });
}
