import { useEffect, useRef, useState } from 'react';
import { useResetOnChange } from '@/hooks/use-reset-on-change';

import { openLiveSocket } from '@/lib/live-socket';
import { api } from '@/lib/api';
import { DashboardLiveSchema, type DashboardLive } from '@/lib/schemas';

/**
 * Live snapshot via WebSocket. Falls back to a one-shot HTTP fetch if WS
 * can't connect (e.g. behind a proxy that doesn't speak the upgrade).
 *
 * Reconnects with exponential backoff up to 15s, pauses while the tab
 * is hidden, and re-mints a single-use ticket on every reconnect so
 * the JWT never appears in the WS URL.
 */
export function useLiveDashboard(range: string) {
  const [live, setLive] = useState<DashboardLive | null>(null);
  const [connected, setConnected] = useState(false);
  // Ref mirror so the WS callbacks can read "have we ever received data?"
  // without capturing a stale closure.
  //
  // **Mirrored in an effect, not during render.** Assigning a ref while
  // rendering writes during a pass React is free to throw away, which
  // leaves the ref holding a value that was never committed.
  const liveRef = useRef<DashboardLive | null>(null);
  useEffect(() => {
    liveRef.current = live;
  }, [live]);

  // Clear the previous range's snapshot so the panels (especially the
  // top-users leaderboard, which is range-scoped) show their skeleton
  // during the reconnect handshake instead of rendering old-window data
  // under the new range's eyebrow. The ticket mint + WS upgrade + first
  // frame round-trip is typically <500ms but can stretch on a cold-start;
  // without this the UI would show a mismatched window for that interval
  // with no loading signal.
  //
  // Done during render rather than at the top of the effect below, so the
  // stale window is never painted at all — from an effect it is cleared one
  // frame after the new range is already on screen.
  useResetOnChange(range, () => setLive(null));

  useEffect(() => openLiveSocket({
    ticketPath: '/api/dashboard/ws-ticket',
    range,
    onConnected: setConnected,
    onMessage: (payload) => setLive(payload as DashboardLive),
    onClose: () => {
      if (liveRef.current === null) {
        api<DashboardLive>(`/api/dashboard/live?range=${encodeURIComponent(range)}`, {
          schema: DashboardLiveSchema,
        })
          .then(setLive)
          .catch((err) => console.warn('[dashboard] live fallback fetch failed:', err));
      }
    },
  }), [range]);

  return { live, connected };
}
