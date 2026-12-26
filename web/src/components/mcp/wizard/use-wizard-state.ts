import { useCallback, useEffect, useState } from 'react';
import { skipToken, useQuery, useQueryClient } from '@tanstack/react-query';
import { api, apiDelete } from '@/lib/api';
import {
  PersistedWizardStateSchema,
  type PersistedWizardState,
  type SharedPending,
  type WizardState,
} from './types';

const STORAGE_KEY_PREFIX = 'mcp:wizard:';
const RESUME_FRAGMENT = 'wizard_resume=';
const TEMPLATE_QUERY_PARAM = 'template';

function genSessionId(): string {
  if (typeof crypto !== 'undefined' && 'randomUUID' in crypto) {
    return crypto.randomUUID();
  }
  // Fallback used by older browsers in the test harness — random
  // enough for state-blob keying, the OAuth state HMAC catches
  // tampering anyway.
  return `wizard-${Math.random().toString(36).slice(2)}-${Date.now()}`;
}

function defaultState(sessionId: string): WizardState {
  return {
    wizard_session_id: sessionId,
    endpoint_url: '',
    transport_type: 'streamable_http',
    probe: null,
    oauth_probe: null,
    auth_shape: 'anonymous',
    oauth: {
      issuer: '',
      authorization_endpoint: '',
      token_endpoint: '',
      revocation_endpoint: '',
      userinfo_endpoint: '',
      client_id: '',
      client_secret: '',
      scopes: '',
    },
    static_token_help_url: '',
    auth_header_name: 'Authorization',
    auth_value_template: 'Bearer {{token}}',
    credential_owner: 'per_user',
    shared_pending: null,
    name: '',
    namespace_prefix: '',
    display_label: '',
    description: '',
    custom_headers: [],
    cache_ttl_secs: '',
    step: 1,
  };
}

function readStorage(sessionId: string): WizardState | null {
  if (typeof window === 'undefined') return null;
  const raw = window.sessionStorage.getItem(STORAGE_KEY_PREFIX + sessionId);
  if (!raw) return null;
  let json: unknown;
  try {
    json = JSON.parse(raw);
  } catch {
    return null;
  }
  // Validate against PersistedWizardStateSchema. A schema drift after
  // deploy (renamed enum, removed field) would otherwise leave the
  // wizard in a state with `auth_shape === undefined` etc., which the
  // step-skip logic in server-wizard.tsx soft-locks on. Hard fail
  // (clear the blob, fall back to a fresh wizard) is the right UX.
  const result = PersistedWizardStateSchema.safeParse(json);
  if (!result.success) {
    console.warn(
      `[wizard] sessionStorage blob failed schema validation for session ${sessionId}; starting fresh:`,
      result.error.issues,
    );
    window.sessionStorage.removeItem(STORAGE_KEY_PREFIX + sessionId);
    return null;
  }
  return {
    ...result.data,
    oauth: { ...result.data.oauth, client_secret: '' },
    oauth_probe: result.data.oauth_probe
      ? { ...result.data.oauth_probe, client_secret: null }
      : null,
    custom_headers: result.data.custom_headers.map(([name]) => [name, '']),
    shared_pending: result.data.shared_pending,
  };
}

function writeStorage(state: WizardState) {
  if (typeof window === 'undefined') return;
  // Scrub the in-memory plaintext token before persisting — losing
  // the tab kills the token, but disk never sees it.
  const persisted: PersistedWizardState = {
    ...state,
    oauth: { ...state.oauth, client_secret: '' },
    oauth_probe: state.oauth_probe
      ? { ...state.oauth_probe, client_secret: null }
      : null,
    custom_headers: state.custom_headers.map(([name]) => [name, '']),
    shared_pending:
      state.shared_pending?.kind === 'oauth_done'
        ? state.shared_pending
        : null,
  };
  window.sessionStorage.setItem(
    STORAGE_KEY_PREFIX + state.wizard_session_id,
    JSON.stringify(persisted),
  );
}

function clearStorage(sessionId: string) {
  if (typeof window === 'undefined') return;
  window.sessionStorage.removeItem(STORAGE_KEY_PREFIX + sessionId);
}

function readResumeIdFromHash(): string | null {
  if (typeof window === 'undefined') return null;
  const hash = window.location.hash.replace(/^#/, '');
  if (!hash.startsWith(RESUME_FRAGMENT)) return null;
  const id = decodeURIComponent(hash.slice(RESUME_FRAGMENT.length));
  return id || null;
}

function readTemplateSlugFromQuery(): string | null {
  if (typeof window === 'undefined') return null;
  const params = new URLSearchParams(window.location.search);
  const slug = params.get(TEMPLATE_QUERY_PARAM);
  return slug && slug.trim() ? slug.trim() : null;
}

/** Subset of `McpStoreTemplate` the wizard actually consumes for prefill. */
interface StoreTemplateForWizard {
  slug: string;
  name: string;
  endpoint_template?: string | null;
  oauth_issuer?: string | null;
  oauth_authorization_endpoint?: string | null;
  oauth_token_endpoint?: string | null;
  oauth_revocation_endpoint?: string | null;
  oauth_userinfo_endpoint?: string | null;
  oauth_default_scopes?: string[];
  auth_shape: string;
  static_token_help_url?: string | null;
  auth_header_name?: string | null;
  auth_value_template?: string | null;
}

/** Apply a freshly-fetched template's defaults onto a fresh wizard
 *  state. Only used for the first-mount prefill — subsequent edits
 *  live in sessionStorage and are never re-applied.
 *
 *  Important: many seeded templates store empty-string `''` for
 *  optional URL fields (self-deploy templates leave `endpoint_template`
 *  blank intentionally — admin pastes their own). `??` lets `''`
 *  through as a "real" value and overwrites the wizard's default. We
 *  use `pickFilled` to coalesce empty + null into the base. */
function pickFilled<T extends string | undefined | null>(
  fromTemplate: T,
  fallback: string,
): string {
  return fromTemplate && fromTemplate.length > 0 ? fromTemplate : fallback;
}

function applyTemplateDefaults(
  base: WizardState,
  tmpl: StoreTemplateForWizard,
): WizardState {
  const shape = (tmpl.auth_shape || 'anonymous') as WizardState['auth_shape'];
  return {
    ...base,
    template_slug: tmpl.slug,
    template_name: tmpl.name,
    endpoint_url: pickFilled(tmpl.endpoint_template, base.endpoint_url),
    auth_shape: shape,
    static_token_help_url: pickFilled(
      tmpl.static_token_help_url,
      base.static_token_help_url,
    ),
    auth_header_name: pickFilled(tmpl.auth_header_name, base.auth_header_name),
    auth_value_template: pickFilled(
      tmpl.auth_value_template,
      base.auth_value_template,
    ),
    oauth: {
      ...base.oauth,
      issuer: pickFilled(tmpl.oauth_issuer, base.oauth.issuer),
      authorization_endpoint: pickFilled(
        tmpl.oauth_authorization_endpoint,
        base.oauth.authorization_endpoint,
      ),
      token_endpoint: pickFilled(
        tmpl.oauth_token_endpoint,
        base.oauth.token_endpoint,
      ),
      revocation_endpoint: pickFilled(
        tmpl.oauth_revocation_endpoint,
        base.oauth.revocation_endpoint,
      ),
      userinfo_endpoint: pickFilled(
        tmpl.oauth_userinfo_endpoint,
        base.oauth.userinfo_endpoint,
      ),
      scopes: (tmpl.oauth_default_scopes ?? []).join(' ') || base.oauth.scopes,
    },
    // Pre-set the metadata defaults from the template name so Step 4
    // already shows something sensible. Admin can edit before submit.
    name: base.name || tmpl.name,
  };
}

interface WizardController {
  state: WizardState;
  /** Patch one or more top-level fields of the wizard state. */
  patch: (partial: Partial<WizardState>) => void;
  /** Like `patch`, but for nested OAuth fields. */
  patchOAuth: (partial: Partial<WizardState['oauth']>) => void;
  /** Move to the given step. */
  goToStep: (step: 1 | 2 | 3 | 4) => void;
  /** Wipe sessionStorage + any pending Redis credential. */
  reset: () => Promise<void>;
  /** Whether this wizard came back from an OAuth callback. */
  resumed: boolean;
  /** True while we're awaiting the OAuth-resume credential probe. */
  resumeChecking: boolean;
  /** True while the `?template=<slug>` prefill fetch is in flight. */
  templateLoading: boolean;
}

/**
 * Hook owning the registration wizard's state machine. State is
 * mirrored to `sessionStorage` so the OAuth admin_shared redirect
 * cycle (leave page → upstream auth → callback → land back on
 * `/mcp/servers/new#wizard_resume=…`) doesn't lose what the admin
 * filled in.
 *
 * Resume contract:
 *   1. URL hash carries `#wizard_resume={session_id}` after the
 *      callback redirect.
 *   2. The hook reads sessionStorage for that session_id and rehydrates.
 *   3. If `auth_shape='oauth'` and `credential_owner='admin_shared'`,
 *      we GET `/api/admin/mcp/wizards/{id}/credential-status` to
 *      confirm the Redis blob landed; on 200 we set
 *      `shared_pending = { kind: 'oauth_done', ... }`.
 *   4. The wizard renders Step 3 with a green confirmation card and
 *      lets the admin click forward to Step 4.
 */
export function useWizardState(): WizardController {
  // Source the session once, in a lazy initialiser.
  //
  // **These are not refs.** All three values are decided on the first render
  // and only read afterwards — that is state with no setter. Writing them to
  // refs during render and reading them back is precisely what the compiler
  // cannot reason about: it is allowed to skip a re-render, and a ref that
  // was only ever assigned during render has no defined value when it does.
  //
  // The session id comes from the URL hash (resume), or is generated fresh.
  // Template prefill from `?template=<slug>` fires only on the very first
  // mount of a fresh session; resumes already carry `template_slug` in their
  // sessionStorage blob, so they skip the fetch.
  const [init] = useState(() => {
    const fromHash = readResumeIdFromHash();
    if (fromHash) {
      const restored = readStorage(fromHash);
      return {
        sessionId: fromHash,
        // A resume marker pointing at a session we do not have locally is
        // rare (private window, cleared sessionStorage). Fall through to a
        // fresh wizard and let the admin start over.
        resumed: Boolean(restored),
        templateSlug: null as string | null,
        initialState: restored || defaultState(fromHash),
      };
    }
    const id = genSessionId();
    return {
      sessionId: id,
      resumed: false,
      templateSlug: readTemplateSlugFromQuery(),
      initialState: defaultState(id),
    };
  });

  const queryClient = useQueryClient();
  const [state, setState] = useState<WizardState>(init.initialState);

  // Strip `#wizard_resume=` from the URL on resume mounts.
  useEffect(() => {
    if (!init.resumed) return;
    if (typeof window !== 'undefined') {
      window.history.replaceState(null, '', window.location.pathname);
    }
  }, [init.resumed]);

  // Template prefill — fetch the template by slug and apply its
  // defaults onto the wizard state. Runs once on mount when the wizard
  // was opened from `/mcp/store` via `/mcp/servers/new?template=...`.
  const slug = init.templateSlug;
  const templateQuery = useQuery({
    queryKey: ['mcp', 'store', slug],
    queryFn: slug
      ? ({ signal }) =>
          api<StoreTemplateForWizard>(`/api/mcp/store/${encodeURIComponent(slug)}`, {
            signal,
          }).catch((err: unknown) => {
            // Slug doesn't exist (404) or backend hiccup — leave the
            // wizard in its empty default state. The admin can still
            // register a server manually; we just can't claim it came
            // from this template. Log to console so a misrouted slug or
            // backend regression isn't entirely silent in DevTools.
            if (!signal.aborted) {
              console.warn(`[wizard] template prefill failed for slug=${slug}:`, err);
            }
            throw err;
          })
      : skipToken,
    // Applied once, onto a fresh wizard — a refetch would have nowhere to go.
    staleTime: Infinity,
  });
  // In flight — Step 1 shows a spinner instead of letting the admin type
  // into a URL field that's about to be overwritten by the template's
  // `endpoint_template`.
  const templateLoading = templateQuery.isLoading;

  // Apply the defaults during the render the template arrives in, so no
  // frame shows Step 1 without them.
  const template = templateQuery.data;
  const [templateApplied, setTemplateApplied] = useState(false);
  if (template && !templateApplied) {
    setTemplateApplied(true);
    setState((s) => applyTemplateDefaults(s, template));
  }

  // Strip `?template=` only once the prefill has landed: a failed prefill
  // leaves the slug in the URL, so a refresh tries it again.
  useEffect(() => {
    if (!templateApplied) return;
    if (typeof window !== 'undefined') {
      window.history.replaceState(null, '', window.location.pathname);
    }
  }, [templateApplied]);

  // Resume probe — confirm the OAuth dance landed a credential blob. Only
  // an admin_shared resume has one to confirm, and switching the owner back
  // to admin_shared probes again: switching away cleared `shared_pending`.
  const probeCredential = init.resumed && state.credential_owner === 'admin_shared';
  const credentialQuery = useQuery({
    queryKey: ['admin', 'mcp', 'wizards', init.sessionId, 'credential-status'],
    queryFn: probeCredential
      ? ({ signal }) =>
          api<{
            credential_type: string;
            upstream_subject?: string | null;
            expires_at?: string | null;
            scopes: string[];
          }>(`/api/admin/mcp/wizards/${encodeURIComponent(init.sessionId)}/credential-status`, {
            signal,
          })
      : skipToken,
    // A landed probe moves the wizard to Step 3. A network reconnect
    // must not refetch it and pull the admin back there mid-wizard.
    refetchOnReconnect: false,
  });
  const resumeChecking = probeCredential && credentialQuery.isLoading;

  // Each successful probe lands in the wizard state once, during the
  // render it arrives in. A 404 = blob not there (TTL expired, or callback
  // hasn't run): shared_pending stays null, and Step 3 will show "OAuth
  // flow didn't complete — re-run authorize".
  const credential = credentialQuery.data;
  const [landedProbeAt, setLandedProbeAt] = useState(0);
  if (probeCredential && credential && credentialQuery.dataUpdatedAt !== landedProbeAt) {
    setLandedProbeAt(credentialQuery.dataUpdatedAt);
    const sharedPending: SharedPending = {
      kind: 'oauth_done',
      upstream_subject: credential.upstream_subject ?? null,
      expires_at: credential.expires_at ?? null,
      scopes: credential.scopes ?? [],
    };
    setState((s) => ({ ...s, shared_pending: sharedPending, step: 3 }));
  }

  // Persist on every mutation.
  useEffect(() => {
    writeStorage(state);
  }, [state]);

  const patch = useCallback(
    (partial: Partial<WizardState>) => {
      // Leaving admin_shared discards the resume probe, one still in flight
      // included: its answer is about the owner the admin just left, and
      // switching back probes again from scratch.
      if (partial.credential_owner && partial.credential_owner !== 'admin_shared') {
        queryClient.removeQueries({
          queryKey: ['admin', 'mcp', 'wizards', init.sessionId, 'credential-status'],
        });
      }
      setState((s) => ({ ...s, ...partial }));
    },
    [queryClient, init.sessionId],
  );

  const patchOAuth = useCallback((partial: Partial<WizardState['oauth']>) => {
    setState((s) => ({ ...s, oauth: { ...s.oauth, ...partial } }));
  }, []);

  const goToStep = useCallback((step: 1 | 2 | 3 | 4) => {
    setState((s) => ({ ...s, step }));
  }, []);

  const reset = useCallback(async () => {
    const sid = init.sessionId;
    clearStorage(sid);
    // Best-effort — discard the Redis blob if any. Failure is fine,
    // it'll TTL out within an hour.
    try {
      await apiDelete(`/api/admin/mcp/wizards/${encodeURIComponent(sid)}/credential-status`);
    } catch {
      /* ignore */
    }
  }, [init.sessionId]);

  return {
    state,
    patch,
    patchOAuth,
    goToStep,
    reset,
    resumed: init.resumed,
    resumeChecking,
    templateLoading,
  };
}
