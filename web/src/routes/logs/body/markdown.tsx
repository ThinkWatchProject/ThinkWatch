import { Fragment, memo, useMemo, useState, type ReactNode } from 'react';
import { Check, Copy } from 'lucide-react';
import { Button } from '@/components/ui/button';
import { Separator } from '@/components/ui/separator';
import {
  Table,
  TableBody,
  TableCell,
  TableHead,
  TableHeader,
  TableRow,
} from '@/components/ui/table';
import { cn } from '@/lib/utils';

// 零外部依赖的安全 GFM Markdown 渲染器：
// 所有块级与行内节点全部直接渲染为 React 元素，绝不经过 dangerouslySetInnerHTML，
// 确保审计日志里模型输出的 `<script>` / `<img>` 原样以纯文本展示，杜绝 XSS 风险。

type BlockNode =
  | { type: 'heading'; level: number; text: string }
  | { type: 'code'; lang: string; code: string }
  | { type: 'table'; headers: string[]; alignments: ('left' | 'center' | 'right')[]; rows: string[][] }
  | { type: 'list'; ordered: boolean; items: string[] }
  | { type: 'blockquote'; text: string }
  | { type: 'hr' }
  | { type: 'paragraph'; text: string };

const TABLE_SEP_RE = /^\s*\|?(?:\s*:?-{3,}:?\s*\|)+\s*:?-{3,}:?\s*\|?\s*$/;

function splitTableCells(line: string): string[] {
  let trimmed = line.trim();
  if (trimmed.startsWith('|')) trimmed = trimmed.slice(1);
  if (trimmed.endsWith('|')) trimmed = trimmed.slice(0, -1);
  const cells: string[] = [];
  let buf = '';
  let escaped = false;
  for (const ch of trimmed) {
    if (escaped) {
      buf += ch;
      escaped = false;
      continue;
    }
    if (ch === '\\') {
      escaped = true;
      continue;
    }
    if (ch === '|') {
      cells.push(buf.trim());
      buf = '';
    } else {
      buf += ch;
    }
  }
  cells.push(buf.trim());
  return cells;
}

function parseAlignments(sepLine: string): ('left' | 'center' | 'right')[] {
  return splitTableCells(sepLine).map((cell) => {
    const left = cell.startsWith(':');
    const right = cell.endsWith(':');
    if (left && right) return 'center';
    if (right) return 'right';
    return 'left';
  });
}

function isTableStart(lines: string[], i: number): boolean {
  if (i + 1 >= lines.length) return false;
  if (!lines[i].includes('|')) return false;
  return TABLE_SEP_RE.test(lines[i + 1]);
}

function isBlockStarter(lines: string[], i: number): boolean {
  const line = lines[i];
  if (/^\s*```/.test(line)) return true;
  if (/^\s*#{1,6}\s+/.test(line)) return true;
  if (/^\s*(?:[-*_]\s*){3,}$/.test(line)) return true;
  if (/^\s*>\s?/.test(line)) return true;
  if (/^\s*[-*+]\s+/.test(line)) return true;
  if (/^\s*\d+\.\s+/.test(line)) return true;
  if (isTableStart(lines, i)) return true;
  return false;
}

function parseBlocks(src: string): BlockNode[] {
  const lines = src.replace(/\r\n?/g, '\n').split('\n');
  const blocks: BlockNode[] = [];
  let i = 0;

  while (i < lines.length) {
    const line = lines[i];
    if (line.trim() === '') {
      i++;
      continue;
    }

    // 围栏代码块
    const fence = /^\s*```([^\s`]*)\s*$/.exec(line);
    if (fence) {
      const lang = fence[1] ?? '';
      const codeLines: string[] = [];
      i++;
      while (i < lines.length && !/^\s*```\s*$/.test(lines[i])) {
        codeLines.push(lines[i]);
        i++;
      }
      if (i < lines.length) i++;
      blocks.push({ type: 'code', lang, code: codeLines.join('\n') });
      continue;
    }

    // 标题
    const heading = /^\s*(#{1,6})\s+(.*)$/.exec(line);
    if (heading) {
      blocks.push({ type: 'heading', level: heading[1].length, text: heading[2].trim() });
      i++;
      continue;
    }

    // 分隔线
    if (/^\s*(?:[-*_]\s*){3,}$/.test(line)) {
      blocks.push({ type: 'hr' });
      i++;
      continue;
    }

    // GFM 表格
    if (isTableStart(lines, i)) {
      const headers = splitTableCells(lines[i]);
      const alignments = parseAlignments(lines[i + 1]);
      const rows: string[][] = [];
      i += 2;
      while (i < lines.length && lines[i].trim() !== '' && lines[i].includes('|')) {
        rows.push(splitTableCells(lines[i]));
        i++;
      }
      blocks.push({ type: 'table', headers, alignments, rows });
      continue;
    }

    // 引用块
    if (/^\s*>\s?/.test(line)) {
      const quoteLines: string[] = [];
      while (i < lines.length && /^\s*>\s?/.test(lines[i])) {
        quoteLines.push(lines[i].replace(/^\s*>\s?/, ''));
        i++;
      }
      blocks.push({ type: 'blockquote', text: quoteLines.join('\n') });
      continue;
    }

    // 无序 / 有序列表
    const ulMatch = /^\s*[-*+]\s+(.*)$/.exec(line);
    const olMatch = /^\s*\d+\.\s+(.*)$/.exec(line);
    if (ulMatch || olMatch) {
      const ordered = !!olMatch;
      const itemRe = ordered ? /^\s*\d+\.\s+(.*)$/ : /^\s*[-*+]\s+(.*)$/;
      const items: string[] = [];
      while (i < lines.length) {
        const m = itemRe.exec(lines[i]);
        if (!m) break;
        items.push(m[1]);
        i++;
      }
      blocks.push({ type: 'list', ordered, items });
      continue;
    }

    // 普通段落（保留单换行）
    const paraLines: string[] = [line];
    i++;
    while (i < lines.length && lines[i].trim() !== '' && !isBlockStarter(lines, i)) {
      paraLines.push(lines[i]);
      i++;
    }
    blocks.push({ type: 'paragraph', text: paraLines.join('\n') });
  }

  return blocks;
}

// 行内格式正则：代码段 > 链接 > 粗体 > 删除线 > 斜体
const INLINE_RE =
  /(`[^`\n]+`)|(!?\[([^\]]+)\]\(([^)\s]+)\))|(\*\*([^*\n]+)\*\*|__([^_\n]+)__)|(~~([^~\n]+)~~)|(\*([^*\n]+)\*)/g;

function renderInlineLine(text: string, keyPrefix: string): ReactNode[] {
  const nodes: ReactNode[] = [];
  let last = 0;
  let idx = 0;
  INLINE_RE.lastIndex = 0;
  let m: RegExpExecArray | null;

  while ((m = INLINE_RE.exec(text)) !== null) {
    if (m.index > last) {
      nodes.push(text.slice(last, m.index));
    }
    const key = `${keyPrefix}-${idx++}`;
    if (m[1]) {
      nodes.push(
        <code
          key={key}
          className="rounded bg-muted px-1 py-0.5 font-mono text-[0.85em] text-foreground"
        >
          {m[1].slice(1, -1)}
        </code>,
      );
    } else if (m[2]) {
      const isImg = m[2].startsWith('!');
      const label = m[3];
      const href = m[4];
      nodes.push(
        <span
          key={key}
          title={href}
          className={cn(
            isImg
              ? 'inline-block rounded border px-1.5 py-0.5 text-xs text-muted-foreground'
              : 'underline decoration-muted-foreground/50 underline-offset-2',
          )}
        >
          {isImg ? `[${label}]` : label}
        </span>,
      );
    } else if (m[5]) {
      nodes.push(
        <strong key={key} className="font-semibold text-foreground">
          {m[6] ?? m[7]}
        </strong>,
      );
    } else if (m[8]) {
      nodes.push(
        <del key={key} className="text-muted-foreground line-through">
          {m[9]}
        </del>,
      );
    } else if (m[10]) {
      nodes.push(
        <em key={key} className="italic">
          {m[11]}
        </em>,
      );
    }
    last = m.index + m[0].length;
  }

  if (last < text.length) {
    nodes.push(text.slice(last));
  }
  return nodes;
}

function renderMultilineInline(text: string, keyPrefix: string): ReactNode {
  const lines = text.split('\n');
  if (lines.length === 1) return renderInlineLine(text, keyPrefix);
  return lines.map((line, i) => (
    <Fragment key={`${keyPrefix}-l${i}`}>
      {i > 0 && <br />}
      {renderInlineLine(line, `${keyPrefix}-l${i}`)}
    </Fragment>
  ));
}

function CodeBlock({ lang, code }: { lang: string; code: string }) {
  const [copied, setCopied] = useState(false);

  const handleCopy = () => {
    void navigator.clipboard?.writeText(code).then(() => {
      setCopied(true);
      setTimeout(() => setCopied(false), 1500);
    });
  };

  return (
    <div className="overflow-hidden rounded-md border bg-muted/40">
      <div className="flex items-center justify-between border-b bg-muted/60 px-2.5 py-1 text-[11px] text-muted-foreground">
        <span className="font-mono">{lang || 'text'}</span>
        <Button
          type="button"
          variant="ghost"
          size="icon-xs"
          onClick={handleCopy}
          className="size-5 text-muted-foreground hover:text-foreground"
        >
          {copied ? <Check className="size-3 text-emerald-500" /> : <Copy className="size-3" />}
        </Button>
      </div>
      <pre className="overflow-x-auto p-3 font-mono text-xs leading-relaxed">
        <code>{code}</code>
      </pre>
    </div>
  );
}

export const Markdown = memo(function Markdown({
  text,
  className,
}: {
  text: string;
  className?: string;
}) {
  const blocks = useMemo(() => parseBlocks(text), [text]);

  return (
    <div className={cn('space-y-2.5 text-sm leading-relaxed break-words', className)}>
      {blocks.map((block, idx) => {
        const key = `b-${idx}`;
        switch (block.type) {
          case 'heading': {
            const cls =
              block.level <= 2
                ? 'text-base font-semibold tracking-tight'
                : block.level === 3
                  ? 'text-sm font-semibold'
                  : 'text-sm font-medium';
            return (
              <div key={key} className={cls}>
                {renderInlineLine(block.text, key)}
              </div>
            );
          }
          case 'code':
            return <CodeBlock key={key} lang={block.lang} code={block.code} />;
          case 'table':
            return (
              <div key={key} className="overflow-x-auto rounded-md border">
                <Table className="text-xs">
                  <TableHeader className="bg-muted/40">
                    <TableRow>
                      {block.headers.map((h, ci) => (
                        <TableHead
                          key={ci}
                          className={cn(
                            'h-8 px-3 font-medium',
                            block.alignments[ci] === 'right' && 'text-right',
                            block.alignments[ci] === 'center' && 'text-center',
                          )}
                        >
                          {renderInlineLine(h, `${key}-h${ci}`)}
                        </TableHead>
                      ))}
                    </TableRow>
                  </TableHeader>
                  <TableBody>
                    {block.rows.map((row, ri) => (
                      <TableRow key={ri}>
                        {block.headers.map((_, ci) => (
                          <TableCell
                            key={ci}
                            className={cn(
                              'px-3 py-2 align-top whitespace-normal',
                              block.alignments[ci] === 'right' && 'text-right',
                              block.alignments[ci] === 'center' && 'text-center',
                            )}
                          >
                            {renderInlineLine(row[ci] ?? '', `${key}-r${ri}c${ci}`)}
                          </TableCell>
                        ))}
                      </TableRow>
                    ))}
                  </TableBody>
                </Table>
              </div>
            );
          case 'list':
            if (block.ordered) {
              return (
                <ol key={key} className="list-decimal space-y-1 pl-5">
                  {block.items.map((item, ii) => (
                    <li key={ii}>{renderInlineLine(item, `${key}-i${ii}`)}</li>
                  ))}
                </ol>
              );
            }
            return (
              <ul key={key} className="list-disc space-y-1 pl-5">
                {block.items.map((item, ii) => (
                  <li key={ii}>{renderInlineLine(item, `${key}-i${ii}`)}</li>
                ))}
              </ul>
            );
          case 'blockquote':
            return (
              <blockquote
                key={key}
                className="border-l-2 border-muted-foreground/40 pl-3 text-muted-foreground"
              >
                {renderMultilineInline(block.text, key)}
              </blockquote>
            );
          case 'hr':
            return <Separator key={key} />;
          case 'paragraph':
            return (
              <p key={key} className="leading-relaxed">
                {renderMultilineInline(block.text, key)}
              </p>
            );
        }
      })}
    </div>
  );
});
