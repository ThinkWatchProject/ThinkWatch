import { useCallback, useMemo, useState } from 'react';
import { useTranslation } from 'react-i18next';
import {
  AlertCircle,
  Brain,
  Check,
  ChevronDown,
  ChevronRight,
  Copy,
  Download,
  FileCode2,
  Image as ImageIcon,
  MessageSquareText,
  Wrench,
} from 'lucide-react';
import { Alert, AlertDescription } from '@/components/ui/alert';
import { Badge } from '@/components/ui/badge';
import { Button } from '@/components/ui/button';
import { api } from '@/lib/api';
import { cn } from '@/lib/utils';
import {
  parseGatewayBodies,
  type ClientDialect,
  type ContentPart,
  type ParsedMessage,
  type ParsedRequest,
  type ParsedResponse,
  type ParsedToolDef,
} from './dialect';
import { Markdown } from './markdown';

// ---------------------------------------------------------------------------
// 接口响应类型与视图偏好
// ---------------------------------------------------------------------------

interface GatewayBodyResponse {
  id: string;
  trace_id: string | null;
  user_id: string | null;
  model_id: string | null;
  created_at: string;
  request_body: string | null;
  response_body: string | null;
  request_body_bytes: number | null;
  response_body_bytes: number | null;
  body_capture_status: string | null;
}

interface McpBodyResponse {
  id: string;
  trace_id: string | null;
  user_id: string | null;
  server_id: string | null;
  server_name: string | null;
  tool_name: string | null;
  created_at: string;
  tool_arguments: string | null;
  tool_result: string | null;
  arguments_bytes: number | null;
  result_bytes: number | null;
  body_capture_status: string | null;
}

type BodyState =
  | { kind: 'idle' }
  | { kind: 'loading' }
  | { kind: 'ok'; data: GatewayBodyResponse | McpBodyResponse }
  | { kind: 'err'; msg: string };

type ContentView = 'parsed' | 'raw';

// 在当前标签页会话内记住操作员上次手动选中的视图模式（解析 / 报文记录）
let lastPreferredView: ContentView | null = null;

const PROSE_COLLAPSE_CHARS = 2000;
const PROSE_COLLAPSE_LINES = 40;

const DIALECT_LABELS: Record<ClientDialect, string> = {
  'openai-chat': 'OpenAI Chat',
  'openai-responses': 'OpenAI Responses',
  anthropic: 'Anthropic',
  gemini: 'Gemini',
};

function formatByteSize(
  t: (key: string, opts?: Record<string, unknown>) => string,
  bytes: number | null | undefined,
): string | null {
  if (bytes == null || !Number.isFinite(bytes)) return null;
  if (bytes >= 1_000_000) {
    return t('logs.bodies.sizeMb', { mb: (bytes / 1_000_000).toFixed(1) });
  }
  if (bytes >= 1_000) {
    return t('logs.bodies.sizeKb', { kb: (bytes / 1_000).toFixed(1) });
  }
  return t('logs.bodies.size', { bytes: bytes.toLocaleString() });
}

function isLongProse(text: string): boolean {
  if (text.length > PROSE_COLLAPSE_CHARS) return true;
  let lines = 1;
  for (let i = 0; i < text.length; i++) {
    if (text.charCodeAt(i) === 10 && ++lines > PROSE_COLLAPSE_LINES) return true;
  }
  return false;
}

function truncatePreview(text: string): string {
  const byLines = text.split('\n').slice(0, 24).join('\n');
  if (byLines.length <= 1200) return byLines;
  return `${byLines.slice(0, 1200)}…`;
}

// ---------------------------------------------------------------------------
// 通用折叠行与内容块渲染
// ---------------------------------------------------------------------------

function FoldSection({
  title,
  summary,
  icon,
  defaultOpen = false,
  children,
}: {
  title: string;
  summary?: string;
  icon?: React.ReactNode;
  defaultOpen?: boolean;
  children: React.ReactNode;
}) {
  const [open, setOpen] = useState(defaultOpen);
  return (
    <div className="rounded-md border border-border/70 bg-muted/20">
      <button
        type="button"
        onClick={() => setOpen((v) => !v)}
        className="flex w-full items-center gap-2 px-2.5 py-1.5 text-left text-xs hover:bg-muted/40"
      >
        {open ? (
          <ChevronDown className="h-3.5 w-3.5 shrink-0 text-muted-foreground" />
        ) : (
          <ChevronRight className="h-3.5 w-3.5 shrink-0 text-muted-foreground" />
        )}
        {icon}
        <span className="font-medium text-foreground">{title}</span>
        {summary && <span className="truncate text-muted-foreground">{summary}</span>}
      </button>
      {open && <div className="border-t border-border/60 p-3">{children}</div>}
    </div>
  );
}

function ExpandableProse({ text, renderMarkdown }: { text: string; renderMarkdown: boolean }) {
  const { t } = useTranslation();
  const long = isLongProse(text);
  const [expanded, setExpanded] = useState(false);
  const shown = long && !expanded ? truncatePreview(text) : text;

  return (
    <div className="space-y-1.5">
      {renderMarkdown ? (
        <Markdown text={shown} />
      ) : (
        <div className="whitespace-pre-wrap break-words text-sm leading-relaxed">{shown}</div>
      )}
      {long && (
        <button
          type="button"
          onClick={() => setExpanded((v) => !v)}
          className="text-xs font-medium text-primary hover:underline"
        >
          {expanded
            ? t('logs.bodies.collapseText')
            : t('logs.bodies.expandText', { chars: text.length.toLocaleString() })}
        </button>
      )}
    </div>
  );
}

function ToolCallCard({ name, id, args }: { name: string; id?: string; args: string }) {
  const { t } = useTranslation();
  const [copied, setCopied] = useState(false);
  const prettyArgs = useMemo(() => {
    try {
      return JSON.stringify(JSON.parse(args), null, 2);
    } catch {
      return args;
    }
  }, [args]);

  const handleCopy = () => {
    void navigator.clipboard?.writeText(prettyArgs).then(() => {
      setCopied(true);
      setTimeout(() => setCopied(false), 1500);
    });
  };

  return (
    <FoldSection
      title={name}
      summary={id ? `#${id}` : t('logs.bodies.toolCall')}
      icon={<Wrench className="h-3.5 w-3.5 shrink-0 text-amber-500" />}
      defaultOpen={prettyArgs.length < 240}
    >
      <div className="space-y-1.5">
        <div className="flex justify-end">
          <Button size="sm" variant="ghost" className="h-6 px-2 text-xs" onClick={handleCopy}>
            {copied ? <Check className="mr-1 h-3 w-3 text-emerald-500" /> : <Copy className="mr-1 h-3 w-3" />}
            {copied ? t('common.copied') : t('common.copy')}
          </Button>
        </div>
        <pre className="max-h-64 overflow-auto rounded bg-muted/50 p-2 font-mono text-xs leading-relaxed">
          <code>{prettyArgs}</code>
        </pre>
      </div>
    </FoldSection>
  );
}

function ContentPartsView({
  parts,
  renderMarkdown,
}: {
  parts: ContentPart[];
  renderMarkdown: boolean;
}) {
  const { t } = useTranslation();
  return (
    <div className="space-y-2.5">
      {parts.map((part, idx) => {
        switch (part.kind) {
          case 'thinking':
            return (
              <FoldSection
                key={idx}
                title={t('logs.bodies.thinking')}
                summary={t('logs.bodies.charCount', { count: part.text.length.toLocaleString() })}
                icon={<Brain className="h-3.5 w-3.5 shrink-0 text-purple-500" />}
                defaultOpen={false}
              >
                <div className="whitespace-pre-wrap break-words text-xs leading-relaxed text-muted-foreground">
                  {part.text}
                </div>
              </FoldSection>
            );
          case 'text':
            return <ExpandableProse key={idx} text={part.text} renderMarkdown={renderMarkdown} />;
          case 'tool_call':
            return <ToolCallCard key={idx} name={part.name} id={part.id} args={part.args} />;
          case 'tool_result':
            return (
              <FoldSection
                key={idx}
                title={part.name || t('logs.bodies.toolResult')}
                summary={
                  [part.id ? `#${part.id}` : '', part.isError ? t('common.error') : '']
                    .filter(Boolean)
                    .join(' · ') || undefined
                }
                icon={
                  <Wrench
                    className={cn(
                      'h-3.5 w-3.5 shrink-0',
                      part.isError ? 'text-destructive' : 'text-sky-500',
                    )}
                  />
                }
                defaultOpen={part.text.length < 240}
              >
                <ExpandableProse text={part.text || '—'} renderMarkdown={false} />
              </FoldSection>
            );
          case 'image': {
            const size = formatByteSize(t, part.bytes);
            return (
              <div
                key={idx}
                className="inline-flex items-center gap-1.5 rounded border bg-muted/30 px-2 py-1 text-xs text-muted-foreground"
              >
                <ImageIcon className="h-3.5 w-3.5" />
                <span>{t('logs.bodies.imagePart')}</span>
                {part.mediaType && <code className="font-mono text-[11px]">{part.mediaType}</code>}
                {size && <span>· {size}</span>}
              </div>
            );
          }
          case 'other':
            return (
              <Badge key={idx} variant="outline" className="font-mono text-[11px]">
                {part.label}
              </Badge>
            );
        }
      })}
    </div>
  );
}

function MessageRow({ message, renderMarkdown }: { message: ParsedMessage; renderMarkdown: boolean }) {
  const { t } = useTranslation();
  const roleLabel =
    message.role === 'assistant'
      ? t('logs.bodies.roleAssistant')
      : message.role === 'tool'
        ? t('logs.bodies.roleTool')
        : t('logs.bodies.roleUser');
  return (
    <div className="grid grid-cols-1 gap-2 sm:grid-cols-[4.5rem_minmax(0,1fr)]">
      <div className="pt-0.5 text-xs font-medium text-muted-foreground">{roleLabel}</div>
      <div className="min-w-0">
        <ContentPartsView parts={message.parts} renderMarkdown={renderMarkdown} />
      </div>
    </div>
  );
}

function ToolsFold({ tools }: { tools: ParsedToolDef[] }) {
  const { t } = useTranslation();
  const preview = tools
    .slice(0, 4)
    .map((item) => item.name)
    .join(', ');
  const suffix = tools.length > 4 ? ` +${tools.length - 4}` : '';

  return (
    <FoldSection
      title={t('logs.bodies.toolsCount', { count: tools.length })}
      summary={`${preview}${suffix}`}
      icon={<Wrench className="h-3.5 w-3.5 shrink-0 text-muted-foreground" />}
    >
      <div className="space-y-2">
        {tools.map((tool, i) => (
          <div key={`${tool.name}-${i}`} className="rounded border bg-background/60 p-2 text-xs">
            <div className="font-mono font-medium text-foreground">{tool.name}</div>
            {tool.description && (
              <p className="mt-0.5 text-muted-foreground">{tool.description}</p>
            )}
          </div>
        ))}
      </div>
    </FoldSection>
  );
}

function TruncatedNotice({
  kind,
  onSwitchRaw,
}: {
  kind: 'request' | 'response';
  onSwitchRaw: () => void;
}) {
  const { t } = useTranslation();
  return (
    <div className="flex flex-wrap items-center justify-between gap-2 rounded-md border border-dashed border-muted-foreground/35 bg-muted/20 px-3 py-2.5 text-xs text-muted-foreground">
      <span>
        {kind === 'request'
          ? t('logs.bodies.requestTruncatedNotice')
          : t('logs.bodies.responseTruncatedNotice')}
      </span>
      <Button
        size="sm"
        variant="ghost"
        className="h-6 px-2 text-xs text-foreground"
        onClick={onSwitchRaw}
      >
        {t('logs.bodies.switchToRaw')}
      </Button>
    </div>
  );
}

function ParsedRequestSection({
  request,
}: {
  request: ParsedRequest;
}) {
  const { t } = useTranslation();
  const earlier = request.messages.length > 1 ? request.messages.slice(0, -1) : [];
  const latest = request.messages.length > 0 ? request.messages[request.messages.length - 1] : null;
  const systemText = request.system.join('\n\n');

  return (
    <div className="space-y-2.5">
      {request.params.length > 0 && (
        <div className="flex flex-wrap gap-1.5">
          {request.params.map((p) => (
            <Badge key={p.label} variant="secondary" className="font-mono text-[11px] font-normal">
              {p.label}={p.value}
            </Badge>
          ))}
        </div>
      )}
      {systemText && (
        <FoldSection
          title={t('logs.bodies.systemPrompt')}
          summary={t('logs.bodies.charCount', { count: systemText.length.toLocaleString() })}
        >
          <ExpandableProse text={systemText} renderMarkdown={false} />
        </FoldSection>
      )}
      {request.tools.length > 0 && <ToolsFold tools={request.tools} />}
      {earlier.length > 0 && (
        <FoldSection
          title={t('logs.bodies.earlierMessages', { count: earlier.length })}
        >
          <div className="space-y-4">
            {earlier.map((msg, idx) => (
              <MessageRow key={idx} message={msg} renderMarkdown={msg.role === 'assistant'} />
            ))}
          </div>
        </FoldSection>
      )}
      {latest ? (
        <MessageRow message={latest} renderMarkdown={latest.role === 'assistant'} />
      ) : (
        !systemText && (
          <div className="text-xs italic text-muted-foreground">{t('logs.bodies.noMessages')}</div>
        )
      )}
    </div>
  );
}

function ParsedResponseSection({ response }: { response: ParsedResponse }) {
  const { t } = useTranslation();
  if (response.error) {
    return (
      <Alert variant="destructive">
        <AlertCircle className="h-4 w-4" />
        <AlertDescription className="text-xs">
          {response.error.type ? `[${response.error.type}] ` : ''}
          {response.error.message}
        </AlertDescription>
      </Alert>
    );
  }

  return (
    <div className="grid grid-cols-1 gap-2 sm:grid-cols-[4.5rem_minmax(0,1fr)]">
      <div className="pt-0.5 text-xs font-medium text-muted-foreground">
        {t('logs.bodies.roleAssistant')}
      </div>
      <div className="min-w-0 space-y-2.5">
        {response.hasHiddenThinking && (
          <div className="flex items-center gap-2 text-xs text-muted-foreground">
            <span className="inline-flex items-center gap-1 font-medium text-foreground">
              <Brain className="h-3.5 w-3.5 text-purple-500" />
              {t('logs.bodies.thinking')}
            </span>
            <span>{t('logs.bodies.thinkingOmitted')}</span>
          </div>
        )}
        {response.parts.length > 0 ? (
          <ContentPartsView parts={response.parts} renderMarkdown />
        ) : (
          !response.hasHiddenThinking && (
            <div className="text-xs italic text-muted-foreground">{t('logs.bodies.noBody')}</div>
          )
        )}
      </div>
    </div>
  );
}

// ---------------------------------------------------------------------------
// 原始报文视图（请求 / 响应格式化 JSON + 复制 + 原始字节下载）
// ---------------------------------------------------------------------------

function RawBodyPanel({
  label,
  body,
  bytes,
  downloadName,
}: {
  label: string;
  body: string | null;
  bytes: number | null;
  downloadName: string;
}) {
  const { t } = useTranslation();
  const [copied, setCopied] = useState(false);

  const display = useMemo(() => {
    if (!body) return '';
    try {
      return JSON.stringify(JSON.parse(body), null, 2);
    } catch {
      return body;
    }
  }, [body]);

  const handleCopy = useCallback(() => {
    if (!body) return;
    void navigator.clipboard?.writeText(display).then(() => {
      setCopied(true);
      setTimeout(() => setCopied(false), 1500);
    });
  }, [body, display]);

  const handleDownload = useCallback(() => {
    if (!body) return;
    // 下载保留服务端存储的原始字节流，确保审计取证逐字节一致
    const blob = new Blob([body], { type: 'application/json' });
    const url = URL.createObjectURL(blob);
    const a = document.createElement('a');
    a.href = url;
    a.download = downloadName;
    document.body.appendChild(a);
    a.click();
    a.remove();
    URL.revokeObjectURL(url);
  }, [body, downloadName]);

  const sizeLabel = formatByteSize(t, bytes);

  return (
    <div className="space-y-1.5">
      <div className="flex items-center justify-between gap-2">
        <div className="flex items-baseline gap-2">
          <span className="text-xs font-medium text-foreground">{label}</span>
          {sizeLabel && (
            <span className="text-xs tabular-nums text-muted-foreground">{sizeLabel}</span>
          )}
        </div>
        {body && (
          <div className="flex items-center gap-1">
            <Button size="sm" variant="ghost" className="h-6 px-2 text-xs" onClick={handleCopy}>
              {copied ? <Check className="mr-1 h-3 w-3 text-emerald-500" /> : <Copy className="mr-1 h-3 w-3" />}
              {copied ? t('common.copied') : t('common.copy')}
            </Button>
            <Button size="sm" variant="ghost" className="h-6 px-2 text-xs" onClick={handleDownload}>
              <Download className="mr-1 h-3 w-3" />
              {t('logs.bodies.download')}
            </Button>
          </div>
        )}
      </div>
      {body == null || body === '' ? (
        <div className="text-xs italic text-muted-foreground">{t('logs.bodies.noBody')}</div>
      ) : (
        <pre className="max-h-96 overflow-auto rounded-md border bg-muted/35 p-3 font-mono text-xs leading-relaxed">
          <code>{display}</code>
        </pre>
      )}
    </div>
  );
}

// ---------------------------------------------------------------------------
// 顶层导出组件：保留显式点击触发二级审计 + 升级双视图可视化
// ---------------------------------------------------------------------------

export function BodyViewer({
  category,
  logId,
  totalBytes,
  outputTokens,
}: {
  category: 'gateway' | 'mcp';
  logId: string;
  totalBytes: number | null;
  outputTokens?: number | null;
}) {
  const { t } = useTranslation();
  const [state, setState] = useState<BodyState>({ kind: 'idle' });
  const [chosenView, setChosenView] = useState<ContentView | null>(lastPreferredView);

  const selectView = useCallback((v: ContentView) => {
    lastPreferredView = v;
    setChosenView(v);
  }, []);

  const fetchBody = useCallback(() => {
    if (state.kind === 'loading' || state.kind === 'ok') return;
    setState({ kind: 'loading' });
    const path =
      category === 'gateway'
        ? `/api/admin/gateway/logs/${encodeURIComponent(logId)}/body`
        : `/api/admin/mcp/logs/${encodeURIComponent(logId)}/body`;
    api<GatewayBodyResponse | McpBodyResponse>(path)
      .then((data) => setState({ kind: 'ok', data }))
      .catch((err: unknown) =>
        setState({
          kind: 'err',
          msg: err instanceof Error ? err.message : 'unknown',
        }),
      );
  }, [category, logId, state.kind]);

  const parsedGateway = useMemo(() => {
    if (state.kind !== 'ok' || category !== 'gateway') return null;
    const d = state.data as GatewayBodyResponse;
    return parseGatewayBodies({
      requestBody: d.request_body,
      responseBody: d.response_body,
      requestBytes: d.request_body_bytes,
      responseBytes: d.response_body_bytes,
      captureStatus: d.body_capture_status,
    });
  }, [category, state]);

  if (state.kind === 'idle') {
    const sizeLabel = formatByteSize(t, totalBytes);
    const buttonLabel = sizeLabel
      ? t(category === 'gateway' ? 'logs.bodies.viewWithSize' : 'logs.bodies.viewMcpWithSize', {
          size: sizeLabel,
        })
      : t(category === 'gateway' ? 'logs.bodies.view' : 'logs.bodies.viewMcp');
    return (
      <div className="space-y-1 rounded-md border border-dashed border-muted-foreground/40 p-2.5">
        <Button size="sm" variant="outline" onClick={fetchBody} aria-label={buttonLabel}>
          {buttonLabel}
        </Button>
        <p className="text-xs text-muted-foreground">{t('logs.bodies.permRequired')}</p>
      </div>
    );
  }

  if (state.kind === 'loading') {
    return <div className="text-xs text-muted-foreground">{t('logs.bodies.loading')}</div>;
  }

  if (state.kind === 'err') {
    return (
      <Alert variant="destructive">
        <AlertDescription>{t('logs.bodies.fetchFailed', { msg: state.msg })}</AlertDescription>
      </Alert>
    );
  }

  const status = state.data.body_capture_status;
  const statusLabel =
    status === 'captured'
      ? t('logs.bodies.statusCaptured')
      : status === 'truncated'
        ? t('logs.bodies.statusTruncated')
        : status === 'disabled'
          ? t('logs.bodies.statusDisabled')
          : status === 'from_cache'
            ? t('logs.bodies.statusFromCache')
            : status === 'offloaded'
              ? t('logs.bodies.statusOffloaded')
              : status === 'error'
                ? t('logs.bodies.statusError')
                : null;

  // MCP 日志直接展示参数与结果原始报文
  if (category === 'mcp') {
    const d = state.data as McpBodyResponse;
    return (
      <div className="space-y-3 rounded-md border bg-card p-3">
        {statusLabel && <div className="text-xs italic text-muted-foreground">{statusLabel}</div>}
        <RawBodyPanel
          label={t('logs.bodies.arguments')}
          body={d.tool_arguments}
          bytes={d.arguments_bytes}
          downloadName={`${logId}-arguments.json`}
        />
        <RawBodyPanel
          label={t('logs.bodies.result')}
          body={d.tool_result}
          bytes={d.result_bytes}
          downloadName={`${logId}-result.json`}
        />
      </div>
    );
  }

  const d = state.data as GatewayBodyResponse;
  const hasParsedSide =
    parsedGateway != null &&
    (parsedGateway.request.kind === 'parsed' || parsedGateway.response.kind === 'parsed');
  const activeView: ContentView = chosenView ?? (hasParsedSide ? 'parsed' : 'raw');
  const reqSizeLabel = formatByteSize(t, d.request_body_bytes);
  const respSizeLabel = formatByteSize(t, d.response_body_bytes);

  return (
    <div className="space-y-3 rounded-md border bg-card p-3.5">
      {/* 顶部工具栏：解析 / 报文记录切换 + 方言与采集状态 */}
      <div className="flex flex-wrap items-center justify-between gap-2">
        <div
          role="tablist"
          aria-label={t('logs.bodies.viewModeLabel')}
          className="inline-flex items-center rounded-md border bg-muted/40 p-0.5 text-xs"
        >
          <button
            type="button"
            role="tab"
            aria-selected={activeView === 'parsed'}
            onClick={() => selectView('parsed')}
            className={cn(
              'inline-flex items-center gap-1.5 rounded px-2.5 py-1 font-medium transition-colors',
              activeView === 'parsed'
                ? 'bg-background text-foreground shadow-sm'
                : 'text-muted-foreground hover:text-foreground',
            )}
          >
            <MessageSquareText className="h-3.5 w-3.5" />
            {t('logs.bodies.viewParsed')}
          </button>
          <button
            type="button"
            role="tab"
            aria-selected={activeView === 'raw'}
            onClick={() => selectView('raw')}
            className={cn(
              'inline-flex items-center gap-1.5 rounded px-2.5 py-1 font-medium transition-colors',
              activeView === 'raw'
                ? 'bg-background text-foreground shadow-sm'
                : 'text-muted-foreground hover:text-foreground',
            )}
          >
            <FileCode2 className="h-3.5 w-3.5" />
            {t('logs.bodies.viewRaw')}
          </button>
        </div>

        <div className="flex flex-wrap items-center gap-2">
          {parsedGateway?.dialect && (
            <Badge variant="outline" className="text-[11px] font-normal">
              {DIALECT_LABELS[parsedGateway.dialect]}
            </Badge>
          )}
          {statusLabel && (
            <span className="text-xs italic text-muted-foreground">{statusLabel}</span>
          )}
        </div>
      </div>

      {/* 脱敏语义提示（与 Lite 对齐） */}
      <p className="text-xs text-muted-foreground">{t('logs.bodies.redactedNotice')}</p>

      {activeView === 'parsed' && parsedGateway ? (
        <div className="space-y-4">
          {/* 请求区 */}
          <section className="space-y-2">
            <div className="flex items-baseline gap-2 border-b pb-1.5">
              <h4 className="text-xs font-semibold text-foreground">{t('logs.bodies.request')}</h4>
              {reqSizeLabel && (
                <span className="text-xs tabular-nums text-muted-foreground">{reqSizeLabel}</span>
              )}
            </div>
            {parsedGateway.request.kind === 'parsed' ? (
              <ParsedRequestSection request={parsedGateway.request.data} />
            ) : parsedGateway.request.kind === 'truncated' ? (
              <TruncatedNotice kind="request" onSwitchRaw={() => selectView('raw')} />
            ) : parsedGateway.request.kind === 'unparseable' ? (
              <TruncatedNotice kind="request" onSwitchRaw={() => selectView('raw')} />
            ) : (
              <div className="text-xs italic text-muted-foreground">{t('logs.bodies.noBody')}</div>
            )}
          </section>

          {/* 回答区 */}
          <section className="space-y-2">
            <div className="flex flex-wrap items-baseline gap-2 border-b pb-1.5">
              <h4 className="text-xs font-semibold text-foreground">{t('logs.bodies.answer')}</h4>
              <span className="text-xs tabular-nums text-muted-foreground">
                {[
                  outputTokens != null ? `${outputTokens.toLocaleString()} token` : null,
                  respSizeLabel,
                ]
                  .filter(Boolean)
                  .join(' · ')}
              </span>
              {parsedGateway.response.kind === 'parsed' && parsedGateway.response.data.stopReason && (
                <Badge variant="secondary" className="px-1.5 py-0 font-mono text-[10px] font-normal">
                  {parsedGateway.response.data.stopReason}
                </Badge>
              )}
            </div>
            {parsedGateway.response.kind === 'parsed' ? (
              <ParsedResponseSection response={parsedGateway.response.data} />
            ) : parsedGateway.response.kind === 'truncated' ||
              parsedGateway.response.kind === 'unparseable' ? (
              <TruncatedNotice kind="response" onSwitchRaw={() => selectView('raw')} />
            ) : (
              <div className="text-xs italic text-muted-foreground">{t('logs.bodies.noBody')}</div>
            )}
          </section>
        </div>
      ) : (
        <div className="space-y-4">
          <RawBodyPanel
            label={t('logs.bodies.request')}
            body={d.request_body}
            bytes={d.request_body_bytes}
            downloadName={`${logId}-request.json`}
          />
          <RawBodyPanel
            label={t('logs.bodies.response')}
            body={d.response_body}
            bytes={d.response_body_bytes}
            downloadName={`${logId}-response.json`}
          />
        </div>
      )}
    </div>
  );
}
