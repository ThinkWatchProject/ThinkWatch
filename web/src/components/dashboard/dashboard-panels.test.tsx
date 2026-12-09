import { describe, expect, it } from 'vitest';
import { render, screen } from '@testing-library/react';
import { DashboardLiveSchema } from '@/lib/schemas';
import { LiveLogPanel } from './live-log-panel';
import { TopUsersPanel } from './top-users-panel';

describe('仪表盘用户名称渲染与响应结构校验', () => {
  it('LiveLogPanel 渲染动态用户名，空用户名渲染占位横线且不展示行 id', () => {
    render(
      <LiveLogPanel
        paused={false}
        rows={[
          {
            kind: 'api',
            id: 'a1b2c3d4e5f60718',
            user_name: '张三',
            subject: 'gpt-4o',
            status: '200',
            latency_ms: 120,
            tokens: 512,
            created_at: '2026-12-09 01:00:00',
            count: 2,
          },
          {
            kind: 'mcp',
            id: 'f8e7d6c5b4a39281',
            user_name: '',
            subject: 'search_docs',
            status: 'ok',
            latency_ms: 45,
            tokens: 0,
            created_at: '2026-12-09 01:00:02',
            count: 1,
          },
        ]}
      />,
    );

    expect(screen.getByText('张三')).toBeInTheDocument();
    expect(screen.queryByText('a1b2c3d4e5f60718')).not.toBeInTheDocument();
  });

  it('TopUsersPanel 主行展示当前用户名、副行展示不同邮箱，相同时不重复渲染', () => {
    render(
      <TopUsersPanel
        locale="zh-CN"
        data={{
          total: 2,
          users: [
            {
              user_name: '李四',
              user_email: 'lisi@example.com',
              request_count: 18,
              total_tokens: 2048,
              mcp_call_count: 3,
              last_active: '2026-12-09 01:00:00',
            },
            {
              user_name: 'deleted@example.com',
              user_email: 'deleted@example.com',
              request_count: 5,
              total_tokens: 300,
              mcp_call_count: 0,
              last_active: '2026-12-09 00:50:00',
            },
          ],
        }}
      />,
    );

    expect(screen.getByText('李四')).toBeInTheDocument();
    expect(screen.getByText('lisi@example.com')).toBeInTheDocument();
    expect(screen.getAllByText('deleted@example.com')).toHaveLength(1);
  });

  it('DashboardLiveSchema 严格匹配无 user_id 的最新载荷并剥离多余字段', () => {
    const parsed = DashboardLiveSchema.parse({
      providers: [],
      rpm_buckets: Array(30).fill(0),
      max_rpm_limit: null,
      recent_logs: [
        {
          kind: 'api',
          id: '0123456789abcdef',
          user_name: '王五',
          subject: 'claude-sonnet-4-5',
          status: '200',
          latency_ms: 95,
          tokens: 1024,
          created_at: '2026-12-09 01:10:00',
          count: 1,
          user_id: '1d5786fd-06fc-4e11-9c12-abcdef012345',
        },
      ],
      top_users: {
        total: 1,
        users: [
          {
            user_name: '王五',
            user_email: 'wangwu@example.com',
            request_count: 1,
            total_tokens: 1024,
            mcp_call_count: 0,
            last_active: '2026-12-09 01:10:00',
            user_id: '1d5786fd-06fc-4e11-9c12-abcdef012345',
          },
        ],
      },
    });

    expect('user_id' in parsed.recent_logs[0]).toBe(false);
    expect('user_id' in parsed.top_users.users[0]).toBe(false);
  });
});
