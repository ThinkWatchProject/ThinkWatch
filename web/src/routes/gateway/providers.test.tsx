import { QueryClient, QueryClientProvider } from '@tanstack/react-query';
import { render, screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { afterEach, expect, it, vi } from 'vitest';
import { api, apiPost } from '@/lib/api';
import { ProvidersPage } from './providers';

vi.mock(import('@tanstack/react-router'), async (original) => ({
  ...(await original()),
  useNavigate: () => vi.fn(),
}));

vi.mock('@/lib/api', () => ({
  api: vi.fn(),
  apiPost: vi.fn(),
  apiDelete: vi.fn(),
  hasPermission: () => true,
}));

afterEach(() => vi.unstubAllGlobals());

it('shows live quota changes, skips expired windows and refreshes just the selected account', async () => {
  const close = vi.fn();
  const socket = { onmessage: null as null | ((event: { data: string }) => void), close };
  vi.stubGlobal('WebSocket', class {
    constructor(url: string) {
      expect(url).toContain('/api/dashboard/ws?ticket=one-use');
      return socket;
    }
  });
  const provider = {
    id: 'pro', name: 'demo', display_name: 'Demo', provider_type: 'chatgpt',
    is_active: true, created_at: '2026-01-01',
  };
  const summary = (used: number) => ({
    ...provider, provider_id: provider.id, fetched_at_ms: Date.now(), quota_exhausted: used >= 100,
    account_meta: { plan: 'pro', email: 'account@example.com' },
    subscription: { windows: [
      { window: '5h', used_percent: 100, resets_at_ms: Date.now() - 30_000 },
      { window: 'weekly', used_percent: used, resets_at_ms: Date.now() + 600_000 },
    ] },
  });
  let used = 12;
  vi.mocked(api).mockImplementation(async (path) => {
    if (path === '/api/admin/providers/ws-ticket') return { ticket: 'one-use' };
    if (path === '/api/admin/providers/status-summary') return [summary(used)];
    if (path === '/api/admin/providers') return [provider];
    return [];
  });
  const user = userEvent.setup();
  const client = new QueryClient();
  const view = render(<QueryClientProvider client={client}><ProvidersPage /></QueryClientProvider>);
  const row = await screen.findByRole('row', { name: /Demo/ });
  const cells = within(row).getAllByRole('cell');
  expect(cells[1]).toHaveTextContent('Pro 200');
  expect(cells[1]).toHaveTextContent('account@example.com');
  await within(cells[2]).findByText('weekly · 12%');
  expect(cells[2].title).toMatch(/Last updated/);
  await waitFor(() => expect(socket.onmessage).toBeTypeOf('function'));
  expect(cells[3]).toHaveTextContent('Active');
  used = 100;
  socket.onmessage?.({ data: JSON.stringify({ type: 'providers_changed' }) });
  await within(cells[2]).findByText('weekly · 100%');
  expect(cells[3]).toHaveTextContent('Quota exhausted');
  vi.mocked(apiPost).mockResolvedValue(summary(48));
  await user.click(within(cells[2]).getByRole('button', { name: 'Refresh quota' }));
  expect(apiPost).toHaveBeenCalledWith('/api/admin/providers/pro/refresh-status', {});
  await within(cells[2]).findByText('weekly · 48%');
  expect(cells[3]).toHaveTextContent('Active');
  view.unmount();
  expect(close).toHaveBeenCalledOnce();
});
