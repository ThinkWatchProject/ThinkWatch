import { beforeEach, describe, expect, it, vi } from 'vitest';
import { screen, waitFor } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { api, apiPut } from '@/lib/api';
import { renderWithQueryClient } from '@/test/render';
import { AliasEditorDialog } from './AliasEditorDialog';
import type { ModelDiscoveryConfig } from './discovery';

vi.mock('@/lib/api', () => ({
  api: vi.fn(),
  apiPut: vi.fn(),
  ApiError: class ApiError extends Error {
    status: number;
    constructor(status: number, message: string) {
      super(message);
      this.status = status;
    }
  },
}));

describe('AliasEditorDialog', () => {
  beforeEach(() => {
    vi.resetAllMocks();
    vi.mocked(api).mockResolvedValue([
      { model_id: 'gpt-5' },
      { model_id: 'claude-opus-4-6' },
    ]);
  });

  it('appends a model to an existing alias using /api/admin/models/discovery with CAS expected', async () => {
    const user = userEvent.setup();
    const initial: ModelDiscoveryConfig = {
      aliases: {
        coding: { targets: ['gpt-5'], hide_original: false },
      },
      profiles: {
        'prov-1': { 'gpt-5': { context_window: 200_000 } },
      },
    };
    const nextExpected: ModelDiscoveryConfig = {
      aliases: {
        coding: { targets: ['gpt-5', 'claude-opus-4-6'] },
      },
      profiles: initial.profiles,
    };
    vi.mocked(apiPut).mockResolvedValueOnce(nextExpected);
    const onSaved = vi.fn();
    const onClose = vi.fn();

    renderWithQueryClient(
      <AliasEditorDialog
        mode={{ kind: 'attach', modelId: 'claude-opus-4-6' }}
        discovery={initial}
        onClose={onClose}
        onSaved={onSaved}
      />,
    );

    expect(screen.getAllByText('claude-opus-4-6').length).toBeGreaterThanOrEqual(2);
    await user.click(screen.getByRole('button', { name: 'Save' }));

    await waitFor(() =>
      expect(apiPut).toHaveBeenCalledWith('/api/admin/models/discovery', {
        value: nextExpected,
        expected: initial,
      }),
    );
    expect(onSaved).toHaveBeenCalledWith(nextExpected);
    expect(onClose).toHaveBeenCalled();
  });

  it('creates a new multi-target alias with hide_original enabled', async () => {
    const user = userEvent.setup();
    const initial: ModelDiscoveryConfig = {};
    const expectedSaved: ModelDiscoveryConfig = {
      aliases: {
        fast: { targets: ['gpt-5'], hide_original: true },
      },
    };
    vi.mocked(apiPut).mockResolvedValueOnce(expectedSaved);
    const onSaved = vi.fn();

    renderWithQueryClient(
      <AliasEditorDialog
        mode={{ kind: 'create' }}
        discovery={initial}
        onClose={vi.fn()}
        onSaved={onSaved}
      />,
    );

    await user.type(screen.getByLabelText('Alias name'), 'fast');
    await user.type(screen.getByLabelText('Target models (failover order)'), 'gpt-5');
    await user.click(screen.getByLabelText('Hide mapped original names from client model lists'));
    await user.click(screen.getByRole('button', { name: 'Save' }));

    await waitFor(() =>
      expect(apiPut).toHaveBeenCalledWith('/api/admin/models/discovery', {
        value: expectedSaved,
        expected: initial,
      }),
    );
    expect(onSaved).toHaveBeenCalledWith(expectedSaved);
  });
});
