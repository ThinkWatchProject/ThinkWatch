import { beforeEach, describe, expect, it, vi } from 'vitest';
import { screen, waitFor } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { api, apiPatch } from '@/lib/api';
import { renderWithQueryClient } from '@/test/render';
import { AddToAliasDialog } from './AddToAliasDialog';

vi.mock('@/lib/api', () => ({
  api: vi.fn(),
  apiPatch: vi.fn(),
}));

describe('AddToAliasDialog', () => {
  beforeEach(() => {
    vi.clearAllMocks();
  });

  it('从按分类分组的设置响应中读取现有别名并提交新别名', async () => {
    const user = userEvent.setup();
    const onClose = vi.fn();

    // 模拟 GET /api/admin/settings 的真实后端响应结构：Record<string, SettingEntry[]>
    vi.mocked(api).mockResolvedValue({
      gateway: [
        {
          key: 'gateway.model_discovery',
          value: {
            aliases: {
              fast: { targets: ['gpt-4o-mini'], hide_original: false },
            },
          },
          category: 'gateway',
          description: '',
          updated_at: '2026-01-01T00:00:00Z',
        },
      ],
    });
    vi.mocked(apiPatch).mockResolvedValueOnce({});

    renderWithQueryClient(
      <AddToAliasDialog open modelId="claude-3-7-sonnet" onClose={onClose} />,
    );

    // 弹窗正常渲染并显示目标模型
    expect(await screen.findByText('claude-3-7-sonnet')).toBeInTheDocument();

    // 输入新别名并保存
    const input = await screen.findByPlaceholderText('fast / coding');
    await user.type(input, 'coding');

    const saveButton = screen.getByRole('button', { name: /save/i });
    await waitFor(() => expect(saveButton).not.toBeDisabled());
    await user.click(saveButton);

    await waitFor(() => {
      expect(apiPatch).toHaveBeenCalledWith('/api/admin/settings', {
        settings: {
          'gateway.model_discovery': {
            aliases: {
              fast: { targets: ['gpt-4o-mini'], hide_original: false },
              coding: { targets: ['claude-3-7-sonnet'], hide_original: false },
            },
          },
        },
        expected: {
          'gateway.model_discovery': {
            aliases: {
              fast: { targets: ['gpt-4o-mini'], hide_original: false },
            },
          },
        },
      });
    });
    expect(onClose).toHaveBeenCalledTimes(1);
  });
});
