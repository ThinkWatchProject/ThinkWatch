import { describe, expect, it } from 'vitest';
import { render, screen } from '@testing-library/react';
import { Markdown } from './markdown';

describe('Markdown 安全渲染器', () => {
  it('渲染 GFM 表格、行内代码与围栏代码块', () => {
    const sample = [
      '**FE3F 测试结果**，版本 `1.0.74`。',
      '',
      '| 曲目 | 真机结果 |',
      '| --- | --- |',
      '| 第 18 首 | 报 `moving_target` |',
      '',
      '```json',
      '{"ok": true}',
      '```',
    ].join('\n');

    const { container } = render(<Markdown text={sample} />);
    expect(screen.getByText('FE3F 测试结果')).toBeInTheDocument();
    expect(screen.getByText('1.0.74').tagName).toBe('CODE');
    expect(container.querySelector('table')).not.toBeNull();
    expect(screen.getByText('第 18 首')).toBeInTheDocument();
    expect(screen.getByText('moving_target').tagName).toBe('CODE');
    expect(screen.getByText('{"ok": true}')).toBeInTheDocument();
  });

  it('将 HTML 脚本标签按纯文本安全转义渲染', () => {
    const { container } = render(<Markdown text={'<script>alert(1)</script> [link](https://example.com)'} />);
    expect(container.querySelector('script')).toBeNull();
    expect(container.querySelector('a')).toBeNull();
    expect(screen.getByText(/<script>alert\(1\)<\/script>/)).toBeInTheDocument();
    expect(screen.getByTitle('https://example.com')).toHaveTextContent('link');
  });
});
