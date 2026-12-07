import { QueryClient, QueryClientProvider } from '@tanstack/react-query';
import { render, screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { expect, it, vi } from 'vitest';
import { api, apiPost } from '@/lib/api';
import { ProvidersPage } from './providers';

vi.mock(import('@tanstack/react-router'), async (importOriginal) => ({
  ...(await importOriginal()),
  useNavigate: () => vi.fn(),
}));

vi.mock('@/lib/api', () => ({
  api: vi.fn(),
  apiDelete: vi.fn(),
  apiPatch: vi.fn(),
  apiPost: vi.fn(),
  apiPut: vi.fn(),
  hasPermission: () => true,
}));

it('creates a proxy from the Providers page and refreshes the catalog', async () => {
  const path = '/api/admin/providers/proxy-configs';
  const deployment = {
    name: 'deployed', id: null, kind: null, addr: null, username: null, providers: 0,
  };
  const managed = {
    name: 'office', id: 'proxy-1', kind: 'socks5h', addr: 'proxy.example.com:1080',
    username: 'proxy-user', providers: 0,
  };
  let created = false;
  vi.mocked(api).mockImplementation(async (url) => {
    const rows = url === path ? (created ? [deployment, managed] : [deployment]) : [];
    return rows;
  });
  vi.mocked(apiPost).mockImplementation(async () => {
    created = true;
    return 'proxy-1';
  });
  const queryClient = new QueryClient();
  const user = userEvent.setup();
  render(<QueryClientProvider client={queryClient}><ProvidersPage /></QueryClientProvider>);

  await user.click(screen.getByRole('tab', { name: 'Outbound proxy' }));
  const deployed = await screen.findByRole('row', { name: /deployed/ });
  expect(within(deployed).queryByRole('button', { name: /edit/i })).toBeNull();
  await user.click(screen.getByRole('button', { name: 'Add proxy' }));
  const dialog = screen.getByRole('dialog', { name: 'Add proxy' });
  await user.type(within(dialog).getByLabelText('Name'), 'office');
  await user.type(within(dialog).getByLabelText('Proxy address'), 'proxy.example.com:1080');
  await user.click(within(dialog).getByRole('checkbox', { name: 'Use username and password' }));
  await user.type(within(dialog).getByLabelText('Proxy username'), 'proxy-user');
  await user.type(within(dialog).getByLabelText('Password'), 'example-pass');
  await user.click(within(dialog).getByRole('button', { name: 'Save' }));

  expect(apiPost).toHaveBeenCalledWith(path, {
    name: 'office', kind: 'socks5h', addr: 'proxy.example.com:1080',
    auth: { username: 'proxy-user', password: 'example-pass' },
  });
  await waitFor(() => expect(screen.queryByRole('dialog')).not.toBeInTheDocument());
  await user.click(await screen.findByRole('button', { name: 'Edit proxy office' }));
  expect(screen.getByLabelText('Password')).toHaveValue('');
});
