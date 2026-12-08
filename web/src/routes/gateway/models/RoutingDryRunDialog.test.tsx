import { beforeEach, describe, expect, it, vi } from 'vitest';
import { screen, waitFor } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { apiPost } from '@/lib/api';
import { renderWithQueryClient } from '@/test/render';
import { RoutingDryRunDialog } from './RoutingDryRunDialog';

vi.mock('@/lib/api', () => ({
  apiPost: vi.fn(),
}));

describe('RoutingDryRunDialog', () => {
  beforeEach(() => {
    vi.clearAllMocks();
  });

  it('runs a dry-run simulation and displays matched rule, alias chain, and probabilities', async () => {
    const user = userEvent.setup();
    vi.mocked(apiPost).mockResolvedValueOnce({
      requested_model: 'fast',
      effective_model_after_rule: 'fast',
      alias_targets: ['gpt-4o-mini', 'claude-haiku'],
      resolved_model: 'gpt-4o-mini',
      strategy: 'weighted',
      rejected: false,
      matched_rule: { id: 'r1', name: 'aux-fast' },
      effective_reasoning_effort: 'low',
      active_priority_tier: 10,
      candidates: [
        {
          route_id: 'rt-1',
          provider_id: 'p1',
          provider_name: 'openai-primary',
          upstream_model: 'gpt-4o-mini',
          priority: 10,
          weight: 100,
          health_state: 'closed',
          error_pct: 0,
          eligible: true,
          probability: 1,
        },
        {
          route_id: 'rt-2',
          provider_id: 'p2',
          provider_name: 'openai-backup',
          upstream_model: 'gpt-4o-mini',
          priority: 50,
          weight: 100,
          health_state: 'closed',
          error_pct: 0,
          eligible: false,
          probability: 0,
          excluded_reason: 'lower_priority',
        },
      ],
    });

    renderWithQueryClient(<RoutingDryRunDialog open onOpenChange={vi.fn()} />);
    await user.type(screen.getByLabelText('Requested model or alias'), 'fast');
    await user.click(screen.getByRole('button', { name: 'Run simulation' }));

    await waitFor(() => expect(apiPost).toHaveBeenCalledWith('/api/admin/routing/dry-run', expect.objectContaining({
      model: 'fast',
      client_type: 'chat',
      auxiliary: false,
    })));
    expect(await screen.findByText('Matched rule: aux-fast')).toBeInTheDocument();
    expect(screen.getByText('100.0%')).toBeInTheDocument();
    expect(screen.getByText('Lower priority tier')).toBeInTheDocument();
  });
});
