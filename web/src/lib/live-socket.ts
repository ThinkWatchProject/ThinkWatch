import { api } from '@/lib/api';
import { WsTicketSchema } from '@/lib/schemas';

interface LiveSocketOptions {
  ticketPath: string;
  range?: string;
  onMessage: (payload: unknown) => void;
  onConnected?: (connected: boolean) => void;
  onClose?: () => void;
}

/** Each connection consumes a new signed ticket. Pause hidden tabs and
 * discard late ticket responses after visibility changes or unmount. */
export function openLiveSocket(options: LiveSocketOptions) {
  let socket: WebSocket | null = null;
  let timer: ReturnType<typeof setTimeout> | undefined;
  let generation = 0;
  let backoff = 1000;

  function disconnect() {
    generation++;
    clearTimeout(timer);
    if (socket) {
      socket.onopen = socket.onmessage = socket.onerror = socket.onclose = null;
      socket.close();
      socket = null;
    }
  }

  function retry() {
    clearTimeout(timer);
    timer = setTimeout(connect, backoff);
    backoff = Math.min(backoff * 2, 15_000);
  }

  async function connect() {
    disconnect();
    if (document.hidden) return;
    const attempt = generation;
    try {
      const { ticket } = await api<{ ticket: string }>(options.ticketPath, {
        method: 'POST', schema: WsTicketSchema,
      });
      if (attempt !== generation || document.hidden) return;
      const base = import.meta.env.VITE_API_BASE ?? '';
      const url = new URL(`${base}/api/dashboard/ws`, window.location.origin);
      url.protocol = url.protocol === 'https:' ? 'wss:' : 'ws:';
      url.searchParams.set('ticket', ticket);
      if (options.range) url.searchParams.set('range', options.range);
      socket = new WebSocket(url.toString());
    } catch {
      if (attempt === generation) retry();
      return;
    }
    socket.onopen = () => {
      backoff = 1000;
      options.onConnected?.(true);
    };
    socket.onmessage = (event) => {
      try {
        options.onMessage(JSON.parse(event.data));
      } catch (error) {
        console.warn('Invalid live update', error);
      }
    };
    socket.onerror = () => options.onConnected?.(false);
    socket.onclose = () => {
      options.onConnected?.(false);
      options.onClose?.();
      retry();
    };
  }

  void connect();
  document.addEventListener('visibilitychange', connect);
  return () => {
    document.removeEventListener('visibilitychange', connect);
    disconnect();
  };
}
