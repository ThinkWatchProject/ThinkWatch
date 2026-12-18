import { useCallback, useEffect } from 'react';
import { hashKey, useQuery, useQueryClient, type QueryClient } from '@tanstack/react-query';
import {
  api,
  apiPost,
  ApiError,
  broadcastLogout,
  TOTP_ENROLLMENT_REQUIRED_EVENT,
  clearCachedPermissions,
  registerKeyPair,
  startBrowserSession,
  setCachedPermissions,
} from '@/lib/api';
import type { BrowserSessionInfo } from '@/lib/crypto-store';
import { UserResponseSchema, type UserResponse } from '@/lib/schemas';
import { DEMO_USER, isDevDemoMode } from '@/lib/dev-demo';

type User = UserResponse;

interface LoginResponse {
  token_type: string;
  expires_in: number;
  session?: BrowserSessionInfo;
  permissions?: string[];
  denied_permissions?: string[];
  roles?: string[];
  password_change_required?: boolean;
  // When TOTP is required, only this field is returned
  totp_required?: boolean;
}

interface PowSolution {
  challenge_id: string;
  nonce: string;
}

/// The signed-in user, or `null` once the server has said there is none.
const ME_KEY = ['auth', 'me'];

/**
 * Forget the signed-in user and everything that was loaded on their behalf.
 *
 * The query cache outlives a session in this tab. Without the sweep, the
 * next person to sign in here would be shown the previous user's cached
 * pages — member lists, keys, audit rows — until each one refetched.
 */
function endSession(queryClient: QueryClient) {
  clearCachedPermissions();
  // The auth query has a development-mode suffix so demo and live sessions
  // never share a cache entry. Clear both variants when ending a session.
  const authKeys = [ME_KEY, [...ME_KEY, 'live'], [...ME_KEY, 'demo']];
  for (const key of authKeys) queryClient.setQueryData(key, null);
  const authHashes = new Set(authKeys.map((key) => hashKey(key)));
  queryClient.removeQueries({ predicate: (query) => !authHashes.has(query.queryHash) });
}

async function completeSsoSignIn() {
  const hash = new URLSearchParams(window.location.hash.slice(1));
  if (hash.get('sso') !== 'ok') return;
  const id = hash.get('session_id');
  const revision = hash.get('session_revision');
  const expiresAt = Number(hash.get('session_expires_at'));
  try {
    if (id && revision && expiresAt) {
      const { activateSsoKey } = await import('@/lib/crypto-store');
      await activateSsoKey({ id, revision, expires_at: expiresAt });
    } else {
      await registerKeyPair();
    }
  } finally {
    window.history.replaceState(null, '', '/');
  }
}

export function useAuth() {
  const queryClient = useQueryClient();
  const demoMode = isDevDemoMode();

  const { data: user = null, isPending: loading, error } = useQuery({
    queryKey: [...ME_KEY, demoMode ? 'demo' : 'live'],
    // No localStorage check anymore — the access cookie is opaque
    // from JS, so the only way to know if we're logged in is to
    // ask the server. /api/auth/me returns 401 if the cookie is
    // missing or invalid, which the api client handles via the
    // 401 → refresh → logout flow.
    //
    // No abort signal: every failure below reads as "signed out", and a
    // request cancelled because a component unmounted is not one.
    queryFn: async () => {
      if (demoMode) {
        setCachedPermissions([...DEMO_USER.permissions]);
        return { ...DEMO_USER, permissions: [...DEMO_USER.permissions], denied_permissions: [] };
      }
      await completeSsoSignIn();
      try {
        const u = await api<User>('/api/auth/me', { no401Redirect: true, schema: UserResponseSchema });
        setCachedPermissions(u.permissions, u.denied_permissions);
        return u;
      } catch (error) {
        if (!(error instanceof ApiError) || error.status !== 401) throw error;
        const { getSigningEntry } = await import('@/lib/crypto-store');
        if ((await getSigningEntry())?.session) throw error;
        clearCachedPermissions();
        return null;
      }
    },
    // Who is signed in only changes through this hook — login, logout, the
    // SSO callback — and each of those updates the entry itself. Left to go
    // stale, every component mounting the hook and every network reconnect
    // would refetch it, and one refetch failing on a flaky connection would
    // drop the admin to the login page mid-session.
    staleTime: Infinity,
  });

  // Listen for cross-tab logout broadcasts so this tab drops its
  // signed-in user (and the admin UI unmounts) immediately,
  // instead of waiting for the next request to 401. The broadcast
  // origin is api.ts's BroadcastChannel handler; it also clears the
  // signing key + permission cache, but the React tree only resets
  // when the user entry flips to null here.
  useEffect(() => {
    const handler = () => endSession(queryClient);
    window.addEventListener('thinkwatch:logged-out', handler);
    return () => window.removeEventListener('thinkwatch:logged-out', handler);
  }, [queryClient]);

  // A request refused with `totp_enrollment_required` means the platform
  // started requiring TOTP mid-session: reload the user so the console
  // switches to the enrollment screen.
  useEffect(() => {
    const handler = () => {
      void queryClient.refetchQueries({ queryKey: ME_KEY });
    };
    window.addEventListener(TOTP_ENROLLMENT_REQUIRED_EVENT, handler);
    return () => window.removeEventListener(TOTP_ENROLLMENT_REQUIRED_EVENT, handler);
  }, [queryClient]);

  /// Enrolling lifted the hold on this session; reload the user to leave
  /// the enrollment screen.
  const handleTotpEnrolled = useCallback(async () => {
    await queryClient.refetchQueries({ queryKey: ME_KEY });
  }, [queryClient]);

  const login = async (
    email: string,
    password: string,
    totpCode?: string,
    pow?: PowSolution,
  ): Promise<LoginResponse> => {
    const body: Record<string, unknown> = { email, password };
    if (totpCode) body.totp_code = totpCode;
    if (pow) body.pow = pow;
    const res = await startBrowserSession<LoginResponse>('/api/auth/login', body);
    if (res.totp_required) {
      return res; // Caller must handle TOTP step
    }
    // A server from before durable sessions still needs key registration.
    if (!res.session) await registerKeyPair();
    setCachedPermissions(res.permissions, res.denied_permissions);
    await queryClient.refetchQueries({ queryKey: ME_KEY });
    return res;
  };

  const logout = useCallback(async () => {
    if (demoMode) {
      endSession(queryClient);
      return;
    }
    const { getSigningEntry, clearSigningKey } = await import('@/lib/crypto-store');
    const sessionId = (await getSigningEntry())?.session?.id;
    try {
      await apiPost('/api/auth/logout', {});
    } catch (error) {
      if (!(error instanceof ApiError) || error.status !== 401) throw error;
    }
    await clearSigningKey(sessionId);
    broadcastLogout(sessionId);
    endSession(queryClient);
  }, [queryClient, demoMode]);

  const retry = () => queryClient.refetchQueries({ queryKey: ME_KEY });
  return { user, loading, error, retry, login, logout, handleTotpEnrolled };
}
