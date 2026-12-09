import { describe, expect, it, vi } from 'vitest';
import { render, screen } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { KeyRound, Cpu } from 'lucide-react';
import { FilterBar, type FilterField } from './filter-bar';

describe('FilterBar', () => {
  it('支持两级 Popover 按字段搜索并添加筛选，激活后以精简 Chip 展示并可一键清除', async () => {
    const user = userEvent.setup();
    const onKeyChange = vi.fn();
    const onModelChange = vi.fn();

    const makeFields = (apiKeyId: string, model: string): FilterField[] => [
      {
        key: 'api_key_id',
        label: 'API Key',
        icon: <KeyRound className="h-3.5 w-3.5" />,
        value: apiKeyId,
        onChange: onKeyChange,
        searchPlaceholder: 'Search API keys...',
        options: [
          {
            value: 'key-1',
            aliases: ['lin-1'],
            label: 'codex',
            chipLabel: 'codex',
            description: 'tw-a91f… · alice@example.com',
            keywords: 'tw-a91f alice@example.com',
            tooltip: 'codex (tw-a91f…) · alice@example.com',
          },
          {
            value: 'key-2',
            label: 'legacy-bot',
            chipLabel: 'legacy-bot',
            description: 'tw-b22e…',
          },
        ],
      },
      {
        key: 'model',
        label: 'Model',
        icon: <Cpu className="h-3.5 w-3.5" />,
        value: model,
        onChange: onModelChange,
        options: [
          { value: 'gpt-5', label: 'gpt-5' },
          { value: 'claude-4', label: 'claude-4' },
        ],
      },
    ];

    const { rerender } = render(<FilterBar fields={makeFields('', '')} />);

    // 未激活时只展示「筛选」按钮
    await user.click(screen.getByRole('button', { name: /filter/i }));
    await user.click(screen.getByRole('button', { name: 'API Key' }));

    // 按前缀搜索
    const searchInput = screen.getByPlaceholderText('Search API keys...');
    await user.type(searchInput, 'tw-a91f');
    expect(screen.getByText('codex')).toBeInTheDocument();
    expect(screen.queryByText('legacy-bot')).not.toBeInTheDocument();

    await user.click(screen.getByText('codex'));
    expect(onKeyChange).toHaveBeenCalledWith('key-1');

    // 以 lineage_id 别名回显 Chip，Chip 仅显示精简名称而不暴露超长前缀
    rerender(<FilterBar fields={makeFields('lin-1', 'gpt-5')} />);
    expect(screen.getByRole('button', { name: 'API Key: codex' })).toBeInTheDocument();
    expect(screen.getByRole('button', { name: 'Model: gpt-5' })).toBeInTheDocument();

    // 一键清除清空所有已激活字段
    await user.click(screen.getByRole('button', { name: /clear/i }));
    expect(onKeyChange).toHaveBeenCalledWith('');
    expect(onModelChange).toHaveBeenCalledWith('');
  });

  it('当仅剩一个可选字段时点击筛选按钮直接进入该字段选项列表', async () => {
    const user = userEvent.setup();
    const onStatusChange = vi.fn();

    render(
      <FilterBar
        fields={[
          {
            key: 'status',
            label: 'Status',
            value: '',
            onChange: onStatusChange,
            options: [
              { value: 'routed', label: 'Routed' },
              { value: 'unrouted', label: 'Unrouted' },
            ],
          },
        ]}
      />,
    );

    await user.click(screen.getByRole('button', { name: /filter/i }));
    await user.click(screen.getByRole('button', { name: 'Routed' }));
    expect(onStatusChange).toHaveBeenCalledWith('routed');
  });
});
