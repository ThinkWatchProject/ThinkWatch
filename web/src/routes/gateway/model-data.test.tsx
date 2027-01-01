import { beforeEach, expect, it, vi } from 'vitest';
import { screen } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { api, apiPost, hasPermission } from '@/lib/api';
import { renderWithQueryClient } from '@/test/render';
import { ModelDataPanel } from './model-data';

vi.mock('@/lib/api', () => ({
  api: vi.fn(),
  apiPost: vi.fn(),
  hasPermission: vi.fn(),
}));

const bank = { id: 'dubias', models: 90, checked: null, stale: false, version: '2026-12-30' };
beforeEach(() => {
  vi.clearAllMocks();
  vi.mocked(api).mockResolvedValue([bank]);
});

it('shows the retained version when a refresh fails', async () => {
  const user = userEvent.setup();
  vi.mocked(hasPermission).mockReturnValue(true);
  vi.mocked(apiPost).mockResolvedValue([{ ...bank, stale: true }]);
  renderWithQueryClient(<ModelDataPanel />);
  expect(await screen.findByText('Dubias')).toBeVisible();
  await user.click(screen.getByRole('button', { name: 'Update now' }));
  expect(await screen.findByText(/previous data retained/)).toBeVisible();
  expect(screen.getByText('2026-12-30')).toBeVisible();
  expect(apiPost).toHaveBeenCalledWith('/api/admin/providers/model-data/refresh', {});
});

it('only scores pasted replies and hides the update action for readers', async () => {
  const user = userEvent.setup();
  vi.mocked(hasPermission).mockReturnValue(false);
  vi.mocked(apiPost).mockResolvedValue({
    status: 'ranked', counts: [312], version: bank.version, matches: [{ model: 'sample-model', score: 3.56 }],
  });
  renderWithQueryClient(<ModelDataPanel />);
  expect(await screen.findByText('Dubias')).toBeVisible();
  expect(screen.queryByRole('button', { name: 'Update now' })).not.toBeInTheDocument();
  await user.click(screen.getByRole('button', {name: 'Model fingerprint test'}));
  expect(apiPost).not.toHaveBeenCalled();
  await user.type(screen.getAllByRole('textbox')[0], '14,67');
  await user.click(screen.getByRole('button', { name: /Compare replies/ }));
  expect(await screen.findByText(/sample-model/)).toBeVisible();
  expect(apiPost).toHaveBeenCalledWith('/api/admin/providers/model-data/fingerprint', [
    { expected: expect.any(Number), text: '14,67' },
  ]);
});
