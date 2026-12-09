import { useState } from 'react';
import { beforeEach, describe, expect, it, vi } from 'vitest';
import { screen, waitFor } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { api, apiPut } from '@/lib/api';
import { renderWithQueryClient } from '@/test/render';
import { WebToolsPanel } from './WebToolsPanel';

vi.mock('@/lib/api', () => ({
  api: vi.fn(),
  apiPut: vi.fn(),
  apiPost: vi.fn(),
  hasPermission: vi.fn(() => true),
  ApiError: class ApiError extends Error {
    status: number;
    constructor(status: number, message: string) {
      super(message);
      this.status = status;
    }
  },
}));

function Harness() {
  const [configOpen, setConfigOpen] = useState(false);
  const [testOpen, setTestOpen] = useState(false);
  return (
    <WebToolsPanel
      configOpen={configOpen}
      onConfigOpenChange={setConfigOpen}
      testOpen={testOpen}
      onTestOpenChange={setTestOpen}
    />
  );
}

describe('WebToolsPanel', () => {
  beforeEach(() => {
    vi.clearAllMocks();
  });

  it('opens configuration dialog when switching to hosted mode without authorized keys', async () => {
    const user = userEvent.setup();
    vi.mocked(api).mockImplementation(async (path: string) => {
      if (path === '/api/admin/models/web-tools') {
        return { enabled_lineages: [], execution: { mode: 'upstream' } };
      }
      if (path === '/api/admin/providers/proxies') {
        return ['corp-proxy'];
      }
      if (path.startsWith('/api/keys')) {
        return {
          data: [
            {
              lineage_id: 'lin-1',
              key_prefix: 'tw-1234',
              name: 'Codex Key',
              surfaces: ['ai_gateway'],
              is_active: true,
            },
          ],
          total: 1,
        };
      }
      return {};
    });

    renderWithQueryClient(<Harness />);
    const hostedRadio = await screen.findByRole('radio', { name: 'Hosted' });
    await user.click(hostedRadio);

    expect(await screen.findByText('Configure Hosted Web Tools')).toBeInTheDocument();
    expect(await screen.findByText('Codex Key (tw-1234)')).toBeInTheDocument();
  });

  it('switches immediately between hosted and upstream when keys are already configured', async () => {
    const user = userEvent.setup();
    const initial = {
      enabled_lineages: ['lin-1'],
      execution: { mode: 'core', proxy: 'corp-proxy' },
    };
    const next = {
      enabled_lineages: ['lin-1'],
      execution: { mode: 'upstream', proxy: 'corp-proxy' },
    };
    vi.mocked(api).mockImplementation(async (path: string) => {
      if (path === '/api/admin/models/web-tools') return initial;
      if (path.startsWith('/api/keys')) {
        return {
          data: [
            {
              lineage_id: 'lin-1',
              key_prefix: 'tw-1234',
              name: 'Codex Key',
              surfaces: ['ai_gateway'],
              is_active: true,
            },
          ],
          total: 1,
        };
      }
      return [];
    });
    vi.mocked(apiPut).mockResolvedValueOnce(next);

    renderWithQueryClient(<Harness />);
    expect(await screen.findByText('corp-proxy')).toBeInTheDocument();

    await user.click(screen.getByRole('radio', { name: 'Upstream' }));
    await waitFor(() =>
      expect(apiPut).toHaveBeenCalledWith('/api/admin/models/web-tools', {
        value: next,
        expected: initial,
      }),
    );
  });
});
