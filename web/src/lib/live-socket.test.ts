import { afterEach, expect, it, vi } from 'vitest';
import { api } from './api';
import { openLiveSocket } from './live-socket';

vi.mock('./api', () => ({ api: vi.fn() }));

afterEach(() => {
  vi.useRealTimers();
  vi.unstubAllGlobals();
});

it('renews the ticket after a disconnect and stops retrying after cleanup', async () => {
  vi.useFakeTimers();
  const sockets: { url: string; onclose?: () => void }[] = [];
  vi.stubGlobal('WebSocket', class {
    constructor(public url: string) { sockets.push(this); }
    close() {}
  });
  vi.mocked(api).mockResolvedValueOnce({ ticket: 'first' }).mockResolvedValueOnce({ ticket: 'second' });
  const stop = openLiveSocket({
    ticketPath: '/api/dashboard/ws-ticket', range: '7d', onMessage: vi.fn(),
  });
  await vi.advanceTimersByTimeAsync(0);
  expect(sockets[0].url).toContain('ticket=first&range=7d');
  sockets[0].onclose?.();
  await vi.advanceTimersByTimeAsync(1000);
  expect(sockets[1].url).toContain('ticket=second&range=7d');
  sockets[1].onclose?.();
  stop();
  await vi.advanceTimersByTimeAsync(30_000);
  expect(api).toHaveBeenCalledTimes(2);
});
