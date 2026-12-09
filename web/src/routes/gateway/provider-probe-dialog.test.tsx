import { describe, expect, it, vi, beforeEach } from 'vitest';
import { screen, waitFor } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { api, apiPost, hasPermission } from '@/lib/api';
import { renderWithQueryClient } from '@/test/render';
import { ProviderProbeDialog } from './provider-probe-dialog';

vi.mock('@/lib/api', () => ({
  api: vi.fn(),
  apiPost: vi.fn(),
  hasPermission: vi.fn(() => true),
}));

const sampleProvider = {
  id: 'prov-1',
  name: 'openai-main',
  display_name: 'OpenAI Main',
  provider_type: 'openai',
  base_url: 'https://api.openai.com',
  is_active: true,
  min_speed_tokens_per_sec: null,
  min_speed_window_secs: 20,
  created_at: '2026-01-01T00:00:00Z',
};

describe('ProviderProbeDialog', () => {
  beforeEach(() => {
    vi.clearAllMocks();
    vi.mocked(hasPermission).mockReturnValue(true);
    vi.mocked(api).mockResolvedValue([{ id: 'gpt-4o-mini' }]);
  });

  it('runs L1 link probe and displays segmented timings', async () => {
    const user = userEvent.setup();
    vi.mocked(apiPost).mockResolvedValueOnce({
      ok: true,
      total_ms: 88,
      segments: [
        { stage: { step: 'dns', peer: 'upstream' }, ms: 12 },
        { stage: { step: 'tcp', peer: 'upstream' }, ms: 26 },
        { stage: { step: 'tls', peer: 'upstream' }, ms: 50 },
      ],
    });

    renderWithQueryClient(<ProviderProbeDialog open onOpenChange={vi.fn()} provider={sampleProvider} />);
    await user.click(screen.getByRole('button', { name: 'Run link test' }));

    expect(apiPost).toHaveBeenCalledWith('/api/admin/providers/prov-1/probe/l1', {});
    expect(await screen.findByText('Connection healthy')).toBeInTheDocument();
    expect(screen.getByText('Total 88 ms')).toBeInTheDocument();
    expect(screen.getByText('50 ms')).toBeInTheDocument();
  });

  it('localizes L1 failure error codes with structured arguments', async () => {
    const user = userEvent.setup();
    vi.mocked(apiPost).mockResolvedValueOnce({
      ok: false,
      total_ms: 15,
      segments: [],
      failed: { step: 'tcp', peer: 'upstream' },
      error: {
        code: 'l1.tcp.refused',
        args: { addr: '127.0.0.1:443' },
        text: 'raw fallback text',
      },
    });

    renderWithQueryClient(<ProviderProbeDialog open onOpenChange={vi.fn()} provider={sampleProvider} />);
    await user.click(screen.getByRole('button', { name: 'Run link test' }));

    expect(await screen.findByText('Connection failed')).toBeInTheDocument();
    expect(screen.getByText('127.0.0.1:443 refused the connection. Check the host and port.')).toBeInTheDocument();
  });

  it('estimates L3 cost before confirming and running the speed test', async () => {
    const user = userEvent.setup();
    vi.mocked(apiPost)
      .mockResolvedValueOnce({
        provider_id: 'prov-1',
        provider_name: 'openai-main',
        model: 'gpt-4o-mini',
        input_tokens: 10,
        max_output_tokens: 8,
        estimated_max_cost_usd: '0.000084',
        is_subscription: false,
      })
      .mockResolvedValueOnce({
        provider_id: 'prov-1',
        provider_name: 'openai-main',
        model: 'gpt-4o-mini',
        ok: true,
        connect_ms: 110,
        ttft_ms: 240,
        total_ms: 520,
        tokens_per_sec: 28.6,
        input_tokens: 10,
        output_tokens: 8,
      });

    renderWithQueryClient(<ProviderProbeDialog open onOpenChange={vi.fn()} provider={sampleProvider} />);
    await user.click(screen.getByRole('tab', { name: 'L3 Model speed' }));
    await user.type(screen.getByLabelText('Model ID'), 'gpt-4o-mini');
    await user.click(screen.getByRole('button', { name: 'Estimate cost' }));

    expect(await screen.findByText('≤ $0.000084')).toBeInTheDocument();
    await user.click(screen.getByRole('button', { name: 'Confirm & run test' }));

    await waitFor(() => expect(apiPost).toHaveBeenCalledWith('/api/admin/providers/prov-1/probe/l3', {
      model: 'gpt-4o-mini',
    }));
    expect(await screen.findByText('240 ms')).toBeInTheDocument();
    expect(screen.getByText('28.6 tok/s')).toBeInTheDocument();
  });
});
