import { describe, expect, it, vi, beforeEach } from 'vitest';
import { screen, waitFor } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { api, apiPost, hasPermission } from '@/lib/api';
import { renderWithQueryClient } from '@/test/render';
import { InFlightRequestsPanel } from './in-flight-panel';

vi.mock('@/lib/api', () => ({
  api: vi.fn(),
  apiPost: vi.fn(),
  hasPermission: vi.fn(() => true),
}));

vi.mock('sonner', () => ({
  toast: { success: vi.fn(), error: vi.fn() },
}));

describe('InFlightRequestsPanel', () => {
  beforeEach(() => {
    vi.clearAllMocks();
    vi.mocked(hasPermission).mockReturnValue(true);
    vi.mocked(api).mockResolvedValue({
      total: 1,
      items: [
        {
          trace_id: 'trace-abc123456789',
          session_id: 'sess-xyz987654321',
          model: 'gpt-5',
          provider: 'openai',
          user_email: 'dev@example.com',
          replica_id: 'rep-1',
          started_at_ms: Date.now() - 4000,
          last_seen_ms: Date.now(),
        },
      ],
    });
  });

  it('aborts a single in-flight request and confirms before aborting a session', async () => {
    const user = userEvent.setup();
    vi.mocked(apiPost)
      .mockResolvedValueOnce({ trace_id: 'trace-abc123456789', aborted: true })
      .mockResolvedValueOnce({ session_id: 'sess-xyz987654321', aborted_count: 1, trace_ids: ['trace-abc123456789'] });

    renderWithQueryClient(<InFlightRequestsPanel />);

    expect(await screen.findByText('gpt-5')).toBeInTheDocument();
    await user.click(screen.getByRole('button', { name: 'Abort request' }));
    await waitFor(() => expect(apiPost).toHaveBeenCalledWith(
      '/api/admin/gateway/in-flight/trace-abc123456789/abort',
      {},
    ));

    await user.click(screen.getByRole('button', { name: 'Abort session' }));
    expect(await screen.findByText('Abort entire session?')).toBeInTheDocument();
    const confirmButtons = screen.getAllByRole('button', { name: 'Abort session' });
    await user.click(confirmButtons[confirmButtons.length - 1]);
    await waitFor(() => expect(apiPost).toHaveBeenCalledWith(
      '/api/admin/gateway/sessions/sess-xyz987654321/abort',
      {},
    ));
  });
});
