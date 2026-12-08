import { describe, expect, it, vi, beforeEach } from 'vitest';
import { screen, waitFor } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { renderWithQueryClient } from '@/test/render';
import { BodyViewer } from './body-viewer';

vi.mock('@/lib/api', () => ({
  api: vi.fn(),
}));

import { api } from '@/lib/api';

const mockApi = vi.mocked(api);

beforeEach(() => {
  vi.clearAllMocks();
});

describe('BodyViewer 交互内容解析与双视图切换', () => {
  it('显式点击后加载正文，请求截断时降级提示且回答正常渲染表格，可切换到报文记录', async () => {
    const truncatedReq = '{"model":"gpt-6.2-sol","input":[{"role":"user","content":"truncated...';
    const respJson = JSON.stringify({
      object: 'response',
      status: 'completed',
      output: [
        { type: 'reasoning', summary: [] },
        {
          type: 'message',
          role: 'assistant',
          content: [
            {
              type: 'output_text',
              text: '| Track | Result |\n| --- | --- |\n| Song 18 | failed |',
            },
          ],
        },
      ],
      usage: { output_tokens_details: { reasoning_tokens: 64 } },
    });

    mockApi.mockResolvedValueOnce({
      id: 'log-1',
      trace_id: 'tr-1',
      user_id: 'u-1',
      model_id: 'gpt-6.2-sol',
      created_at: '2026-12-08T15:08:02Z',
      request_body: truncatedReq,
      response_body: respJson,
      request_body_bytes: 8 * 1024 * 1024,
      response_body_bytes: 399 * 1024,
      body_capture_status: 'truncated',
    });

    const user = userEvent.setup();
    renderWithQueryClient(
      <BodyViewer
        category="gateway"
        logId="log-1"
        totalBytes={8 * 1024 * 1024}
        outputTokens={517}
      />,
    );

    // 初始仅显示显式按钮，不自动发起请求
    expect(mockApi).not.toHaveBeenCalled();
    await user.click(screen.getByRole('button'));

    await waitFor(() => {
      expect(screen.getByText('Song 18')).toBeInTheDocument();
    });

    expect(mockApi).toHaveBeenCalledWith('/api/admin/gateway/logs/log-1/body');
    expect(screen.getByText(/517 token/)).toBeInTheDocument();
    expect(screen.getByRole('tab', { name: 'Parsed' })).toHaveAttribute('aria-selected', 'true');

    // 切换到报文记录视图
    await user.click(screen.getByRole('tab', { name: 'Raw payload' }));
    expect(screen.getByRole('tab', { name: 'Raw payload' })).toHaveAttribute('aria-selected', 'true');
    expect(screen.getByText(/gpt-6\.2-sol/)).toBeInTheDocument();
  });
});
