import { render, screen } from '@testing-library/react';
import { describe, expect, it, vi } from 'vitest';
import { TrafficBar } from './TrafficBar';

describe('TrafficBar 路由标识', () => {
  it('显示供应商、标签和上游模型，并将完整标识用于提示和无障碍名称', () => {
    render(
      <TrafficBar
        segments={[
          {
            id: 'route-a',
            providerLabel: '供应商 A',
            routeLabel: '主路由',
            upstreamModel: 'gpt-6.3-astra',
            weight: 50,
          },
          {
            id: 'route-b',
            providerLabel: '供应商 B',
            upstreamModel: 'gpt-6.3-astra',
            weight: 50,
          },
        ]}
        onCommit={vi.fn()}
      />,
    );

    expect(screen.getByText('供应商 A')).toBeInTheDocument();
    expect(screen.getByText('主路由 · gpt-6.3-astra')).toBeInTheDocument();
    expect(screen.getByText('供应商 B')).toBeInTheDocument();
    expect(screen.getAllByText('gpt-6.3-astra')).toHaveLength(1);

    const firstIdentifier = '供应商 A · 主路由 · gpt-6.3-astra';
    const secondIdentifier = '供应商 B · gpt-6.3-astra';
    expect(screen.getByRole('slider', { name: firstIdentifier })).toHaveAttribute(
      'title',
      firstIdentifier,
    );
    expect(screen.getByRole('slider', { name: secondIdentifier })).toHaveAttribute(
      'title',
      secondIdentifier,
    );
  });
});
