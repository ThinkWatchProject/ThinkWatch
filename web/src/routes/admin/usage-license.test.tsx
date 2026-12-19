import type { ReactNode } from 'react';
import { screen, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { describe, expect, it, vi, beforeEach } from 'vitest';
import { renderWithQueryClient } from '@/test/render';
import { api } from '@/lib/api';
import { UsageLicensePage } from './usage-license';

vi.mock('@/lib/api', () => ({ api: vi.fn() }));
vi.mock('@tanstack/react-router', () => ({
  Link: ({ children }: { children: ReactNode }) => <span>{children}</span>,
}));

const growth = { name: 'Growth', tokens_ceiling: 100_000_000, calls_ceiling: 100_000 };
const custom = { name: 'Custom', tokens_ceiling: null, calls_ceiling: null };
const sample = {
  month_start: '2024-02-01T00:00:00Z',
  billable_tokens_mtd: 9_000_000,
  mcp_calls_mtd: 100_000,
  current_tier: growth,
  next_tier: { name: 'Scale', tokens_ceiling: 1_000_000_000, calls_ceiling: 1_000_000 },
  tokens_daily: [{ date: '2024-02-01', value: 9_000_000 }],
  calls_daily: [{ date: '2024-02-01', value: 100_000 }],
};
const get = vi.mocked(api);
beforeEach(() => {
  get.mockReset();
});

describe('UsageLicensePage', () => {
  it('uses the server tier when MCP is the higher metric, including the exact limit', async () => {
    get.mockResolvedValue(sample);
    renderWithQueryClient(<UsageLicensePage />);
    const table = await screen.findByRole('table');
    expect(within(table).getByRole('row', { name: /Growth/ })).toHaveAttribute('aria-current', 'true');
    expect(screen.getByText(/2024-02-29 UTC/)).toBeVisible();
    expect(screen.getByRole('progressbar', { name: 'MCP tool calls' })).toHaveAttribute(
      'aria-valuenow',
      '100',
    );
    expect(screen.getByText('0 remaining in this tier')).toBeVisible();
    expect(screen.getByText('91,000,000 remaining in this tier')).toBeVisible();
    await userEvent.click(screen.getByRole('radio', { name: 'MCP' }));
    expect(screen.getAllByText('100,000')).toHaveLength(2);
    expect(get).toHaveBeenCalledTimes(1);
  });
  it('avoids rounding to 100% before the ceiling', async () => {
    get.mockResolvedValue({ ...sample, billable_tokens_mtd: 99_999_999, mcp_calls_mtd: 0 });
    renderWithQueryClient(<UsageLicensePage />);
    expect(await screen.findByText('>99.9%')).toBeVisible();
    expect(screen.getByText('1 remaining in this tier')).toBeVisible();
    expect(screen.getByText('0%')).toBeVisible();
  });
  it('does not display a false ceiling, percentage or next tier under a custom agreement', async () => {
    get.mockResolvedValue({
      ...sample,
      billable_tokens_mtd: 11_000_000_000,
      current_tier: custom,
      next_tier: null,
      tokens_daily: [],
    });
    renderWithQueryClient(<UsageLicensePage />);
    await screen.findByRole('table');
    expect(screen.queryByRole('progressbar')).toBeNull();
    expect(screen.queryByText(/Next tier/)).toBeNull();
    expect(screen.getByText('11,000,000,000')).toBeVisible();
  });
  it('recovers from an unavailable usage service without showing a fictitious tier', async () => {
    get.mockRejectedValueOnce(new Error('Usage unavailable')).mockResolvedValueOnce(sample);
    renderWithQueryClient(<UsageLicensePage />);
    expect(await screen.findByRole('alert')).toHaveTextContent('Usage unavailable');
    expect(screen.queryByRole('table')).toBeNull();
    await userEvent.click(screen.getByRole('button', { name: 'Retry' }));
    await screen.findByRole('table');
    expect(screen.queryByRole('alert')).toBeNull();
  });
});
