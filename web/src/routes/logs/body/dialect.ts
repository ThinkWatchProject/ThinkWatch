// AI 网关日志报文多协议解析器：
// 自动探测 OpenAI Chat Completions、OpenAI Responses、Anthropic Messages 与 Gemini，
// 将落库的请求体 / 响应体（含原始 SSE 兜底）结构化为对话内容块，并对单侧超大截断独立降级。

export type ClientDialect = 'openai-chat' | 'openai-responses' | 'anthropic' | 'gemini';

export type ContentPart =
  | { kind: 'text'; text: string }
  | { kind: 'thinking'; text: string; redacted?: boolean }
  | { kind: 'tool_call'; id?: string; name: string; args: string }
  | { kind: 'tool_result'; id?: string; name?: string; text: string; isError?: boolean }
  | { kind: 'image'; mediaType: string | null; bytes: number | null }
  | { kind: 'other'; label: string };

export interface ParsedToolDef {
  name: string;
  description?: string;
  schema?: unknown;
}

export interface ParsedMessage {
  role: 'user' | 'assistant' | 'tool';
  parts: ContentPart[];
}

export interface ParsedRequest {
  dialect: ClientDialect;
  system: string[];
  tools: ParsedToolDef[];
  messages: ParsedMessage[];
  params: { label: string; value: string }[];
}

export interface ParsedResponse {
  dialect: ClientDialect;
  parts: ContentPart[];
  stopReason?: string;
  hasHiddenThinking?: boolean;
  error?: { type?: string; message: string };
}

export type RequestParseResult =
  | { kind: 'empty' }
  | { kind: 'truncated' }
  | { kind: 'unparseable' }
  | { kind: 'parsed'; data: ParsedRequest };

export type ResponseParseResult =
  | { kind: 'empty' }
  | { kind: 'truncated' }
  | { kind: 'unparseable' }
  | { kind: 'parsed'; data: ParsedResponse };

type Json = unknown;
type Obj = Record<string, Json>;

const isObj = (v: Json): v is Obj => typeof v === 'object' && v !== null && !Array.isArray(v);
const str = (v: Json, key: string): string | undefined => {
  if (!isObj(v)) return undefined;
  const x = v[key];
  return typeof x === 'string' ? x : undefined;
};
const arr = (v: Json, key: string): Json[] => {
  if (!isObj(v)) return [];
  const x = v[key];
  return Array.isArray(x) ? x : [];
};
const get = (v: Json, key: string): Json => (isObj(v) ? v[key] : undefined);
const num = (v: Json, key: string): number | undefined => {
  const x = get(v, key);
  return typeof x === 'number' && Number.isFinite(x) ? x : undefined;
};

function tryParseJson(raw: string): Json | undefined {
  try {
    return JSON.parse(raw) as Json;
  } catch {
    return undefined;
  }
}

function base64ByteLen(data: string): number {
  const trimmed = data.trimEnd();
  let pad = 0;
  for (let i = trimmed.length - 1; i >= 0 && trimmed[i] === '='; i--) pad++;
  return Math.max(0, Math.floor((trimmed.length * 3) / 4) - pad);
}

function imagePartFromUri(uri: string): ContentPart {
  const m = /^data:([^,]*),(.*)$/s.exec(uri);
  if (m) {
    const head = m[1] ?? '';
    const isBase64 = head.endsWith(';base64');
    const mime = isBase64 ? head.slice(0, -';base64'.length) : (head.split(';')[0] ?? '');
    return {
      kind: 'image',
      mediaType: mime || null,
      bytes: isBase64 ? base64ByteLen(m[2] ?? '') : (m[2]?.length ?? 0),
    };
  }
  return { kind: 'image', mediaType: null, bytes: null };
}

function normalizeArgs(v: Json): string {
  if (typeof v === 'string') return v.trim() === '' ? '{}' : v;
  if (v === undefined) return '{}';
  try {
    return JSON.stringify(v, null, 2);
  } catch {
    return String(v);
  }
}

function textFromContent(v: Json): string {
  if (typeof v === 'string') return v;
  if (Array.isArray(v)) {
    return v
      .map((item) => {
        if (typeof item === 'string') return item;
        return str(item, 'text') ?? str(item, 'output_text') ?? str(item, 'input_text') ?? '';
      })
      .filter(Boolean)
      .join('\n');
  }
  if (isObj(v)) {
    return str(v, 'text') ?? JSON.stringify(v, null, 2);
  }
  return '';
}

function pushText(out: ContentPart[], value: string | undefined) {
  if (value && value !== '') out.push({ kind: 'text', text: value });
}

function pushThinking(out: ContentPart[], value: string | undefined, redacted = false) {
  if (value && value !== '') out.push({ kind: 'thinking', text: value, redacted });
}

function looksTruncated(raw: string, reportedBytes: number | null, status: string | null): boolean {
  if (status === 'truncated') return true;
  if (reportedBytes != null && raw.length < reportedBytes) return true;
  const trimmed = raw.trimEnd();
  return trimmed.endsWith('…') || trimmed.endsWith('...[truncated]');
}

/** 基于请求/响应 JSON 特征自动识别客户端协议方言。 */
export function detectDialect(reqJson: Json | undefined, respJson: Json | undefined): ClientDialect | null {
  if (isObj(respJson)) {
    if (str(respJson, 'type') === 'message' && Array.isArray(respJson.content)) return 'anthropic';
    if (str(respJson, 'object') === 'response' || Array.isArray(respJson.output)) return 'openai-responses';
    if (Array.isArray(respJson.candidates)) return 'gemini';
    if (str(respJson, 'object') === 'chat.completion' || Array.isArray(respJson.choices)) return 'openai-chat';
  }
  if (isObj(reqJson)) {
    if (Array.isArray(reqJson.contents) || get(reqJson, 'systemInstruction') || get(reqJson, 'system_instruction')) {
      return 'gemini';
    }
    if (get(reqJson, 'input') !== undefined && !Array.isArray(reqJson.messages)) {
      return 'openai-responses';
    }
    if (get(reqJson, 'system') !== undefined || get(reqJson, 'anthropic_version') !== undefined) {
      return 'anthropic';
    }
    if (Array.isArray(reqJson.messages)) {
      const hasAnthropicBlock = reqJson.messages.some((m) =>
        arr(m, 'content').some((b) => {
          const bt = str(b, 'type');
          return bt === 'tool_use' || bt === 'tool_result' || bt === 'thinking' || bt === 'redacted_thinking';
        }),
      );
      return hasAnthropicBlock ? 'anthropic' : 'openai-chat';
    }
  }
  return null;
}

function extractParams(req: Obj): { label: string; value: string }[] {
  const params: { label: string; value: string }[] = [];
  const temp = num(req, 'temperature') ?? num(get(req, 'generationConfig'), 'temperature');
  if (temp !== undefined) params.push({ label: 'temperature', value: String(temp) });

  const maxTokens =
    num(req, 'max_completion_tokens') ??
    num(req, 'max_output_tokens') ??
    num(req, 'max_tokens') ??
    num(get(req, 'generationConfig'), 'maxOutputTokens');
  if (maxTokens !== undefined) params.push({ label: 'max_tokens', value: String(maxTokens) });

  const effort = str(req, 'reasoning_effort') ?? str(get(req, 'reasoning'), 'effort');
  if (effort) params.push({ label: 'reasoning', value: effort });

  const thinking = get(req, 'thinking');
  if (isObj(thinking)) {
    const budget = num(thinking, 'budget_tokens');
    const mode = str(thinking, 'type');
    if (mode || budget !== undefined) {
      params.push({
        label: 'thinking',
        value: budget !== undefined ? `${mode ?? 'enabled'} (${budget})` : (mode ?? 'enabled'),
      });
    }
  }

  if (typeof req.stream === 'boolean') {
    params.push({ label: 'stream', value: req.stream ? 'true' : 'false' });
  }
  return params;
}

// ---------------------------------------------------------------------------
// 请求解析（4 协议）
// ---------------------------------------------------------------------------

function parseChatParts(content: Json): ContentPart[] {
  if (typeof content === 'string') {
    return content ? [{ kind: 'text', text: content }] : [];
  }
  if (!Array.isArray(content)) return [];
  const parts: ContentPart[] = [];
  for (const item of content) {
    if (typeof item === 'string') {
      pushText(parts, item);
      continue;
    }
    if (!isObj(item)) continue;
    const type = str(item, 'type');
    if (type === 'text' || type === 'input_text' || type === 'output_text') {
      pushText(parts, str(item, 'text'));
    } else if (type === 'image_url' || type === 'input_image') {
      const url = typeof item.image_url === 'string'
        ? item.image_url
        : str(item.image_url, 'url') ?? str(item, 'image_url');
      parts.push(url ? imagePartFromUri(url) : { kind: 'image', mediaType: null, bytes: null });
    } else if (type === 'refusal') {
      pushText(parts, str(item, 'refusal'));
    } else if (type) {
      parts.push({ kind: 'other', label: type });
    }
  }
  return parts;
}

function parseOpenAiChatRequest(req: Obj): ParsedRequest {
  const system: string[] = [];
  const messages: ParsedMessage[] = [];
  const tools: ParsedToolDef[] = [];

  for (const t of arr(req, 'tools')) {
    if (!isObj(t)) continue;
    const fn = isObj(t.function) ? t.function : t;
    const name = str(fn, 'name') ?? str(t, 'type') ?? 'tool';
    tools.push({
      name,
      description: str(fn, 'description'),
      schema: get(fn, 'parameters'),
    });
  }

  for (const m of arr(req, 'messages')) {
    if (!isObj(m)) continue;
    const role = str(m, 'role') ?? 'user';
    if (role === 'system' || role === 'developer') {
      const text = textFromContent(m.content);
      if (text) system.push(text);
      continue;
    }
    if (role === 'tool' || role === 'function') {
      messages.push({
        role: 'tool',
        parts: [
          {
            kind: 'tool_result',
            id: str(m, 'tool_call_id'),
            name: str(m, 'name'),
            text: textFromContent(m.content),
          },
        ],
      });
      continue;
    }
    const parts: ContentPart[] = [];
    const reasoning = str(m, 'reasoning_content') ?? str(m, 'reasoning');
    pushThinking(parts, reasoning);
    parts.push(...parseChatParts(m.content));
    for (const tc of arr(m, 'tool_calls')) {
      if (!isObj(tc)) continue;
      const fn = isObj(tc.function) ? tc.function : tc;
      parts.push({
        kind: 'tool_call',
        id: str(tc, 'id'),
        name: str(fn, 'name') ?? 'tool',
        args: normalizeArgs(get(fn, 'arguments')),
      });
    }
    if (parts.length > 0) {
      messages.push({ role: role === 'assistant' ? 'assistant' : 'user', parts });
    }
  }

  return { dialect: 'openai-chat', system, tools, messages, params: extractParams(req) };
}

function parseOpenAiResponsesRequest(req: Obj): ParsedRequest {
  const system: string[] = [];
  const messages: ParsedMessage[] = [];
  const tools: ParsedToolDef[] = [];

  const instructions = str(req, 'instructions');
  if (instructions) system.push(instructions);

  for (const t of arr(req, 'tools')) {
    if (!isObj(t)) continue;
    const name = str(t, 'name') ?? str(t, 'type') ?? 'tool';
    tools.push({
      name,
      description: str(t, 'description'),
      schema: get(t, 'parameters'),
    });
  }

  const input = req.input;
  if (typeof input === 'string') {
    if (input) messages.push({ role: 'user', parts: [{ kind: 'text', text: input }] });
  } else if (Array.isArray(input)) {
    for (const item of input) {
      if (typeof item === 'string') {
        if (item) messages.push({ role: 'user', parts: [{ kind: 'text', text: item }] });
        continue;
      }
      if (!isObj(item)) continue;
      const itemType = str(item, 'type');
      if (itemType === 'function_call') {
        messages.push({
          role: 'assistant',
          parts: [
            {
              kind: 'tool_call',
              id: str(item, 'call_id') ?? str(item, 'id'),
              name: str(item, 'name') ?? 'function',
              args: normalizeArgs(item.arguments),
            },
          ],
        });
        continue;
      }
      if (itemType === 'function_call_output') {
        messages.push({
          role: 'tool',
          parts: [
            {
              kind: 'tool_result',
              id: str(item, 'call_id'),
              text: textFromContent(item.output),
            },
          ],
        });
        continue;
      }
      if (itemType === 'reasoning') {
        const summaryText = arr(item, 'summary')
          .map((s) => str(s, 'text') ?? '')
          .filter(Boolean)
          .join('\n');
        if (summaryText) {
          messages.push({ role: 'assistant', parts: [{ kind: 'thinking', text: summaryText }] });
        }
        continue;
      }
      const role = str(item, 'role') ?? 'user';
      if (role === 'system' || role === 'developer') {
        const text = textFromContent(item.content);
        if (text) system.push(text);
        continue;
      }
      const parts = parseChatParts(item.content);
      if (parts.length > 0) {
        messages.push({ role: role === 'assistant' ? 'assistant' : 'user', parts });
      }
    }
  }

  return { dialect: 'openai-responses', system, tools, messages, params: extractParams(req) };
}

function parseAnthropicBlocks(content: Json): ContentPart[] {
  if (typeof content === 'string') {
    return content ? [{ kind: 'text', text: content }] : [];
  }
  if (!Array.isArray(content)) return [];
  const parts: ContentPart[] = [];
  for (const b of content) {
    if (!isObj(b)) continue;
    const type = str(b, 'type');
    if (type === 'text') {
      pushText(parts, str(b, 'text'));
    } else if (type === 'thinking') {
      pushThinking(parts, str(b, 'thinking'));
    } else if (type === 'redacted_thinking') {
      parts.push({ kind: 'thinking', text: '', redacted: true });
    } else if (type === 'tool_use') {
      parts.push({
        kind: 'tool_call',
        id: str(b, 'id'),
        name: str(b, 'name') ?? 'tool',
        args: normalizeArgs(b.input),
      });
    } else if (type === 'tool_result') {
      parts.push({
        kind: 'tool_result',
        id: str(b, 'tool_use_id'),
        text: textFromContent(b.content),
        isError: b.is_error === true,
      });
    } else if (type === 'image') {
      const src = get(b, 'source');
      const data = str(src, 'data');
      parts.push({
        kind: 'image',
        mediaType: str(src, 'media_type') ?? null,
        bytes: data ? base64ByteLen(data) : null,
      });
    } else if (type) {
      parts.push({ kind: 'other', label: type });
    }
  }
  return parts;
}

function parseAnthropicRequest(req: Obj): ParsedRequest {
  const system: string[] = [];
  const messages: ParsedMessage[] = [];
  const tools: ParsedToolDef[] = [];

  const sysText = textFromContent(req.system);
  if (sysText) system.push(sysText);

  for (const t of arr(req, 'tools')) {
    if (!isObj(t)) continue;
    tools.push({
      name: str(t, 'name') ?? str(t, 'type') ?? 'tool',
      description: str(t, 'description'),
      schema: get(t, 'input_schema'),
    });
  }

  for (const m of arr(req, 'messages')) {
    if (!isObj(m)) continue;
    const role = str(m, 'role') ?? 'user';
    const parts = parseAnthropicBlocks(m.content);
    if (parts.length === 0) continue;
    const onlyToolResults = parts.every((p) => p.kind === 'tool_result');
    messages.push({
      role: onlyToolResults ? 'tool' : role === 'assistant' ? 'assistant' : 'user',
      parts,
    });
  }

  return { dialect: 'anthropic', system, tools, messages, params: extractParams(req) };
}

function parseGeminiParts(rawParts: Json[]): ContentPart[] {
  const parts: ContentPart[] = [];
  for (const p of rawParts) {
    if (!isObj(p)) continue;
    if (typeof p.text === 'string') {
      if (p.thought === true) {
        pushThinking(parts, p.text);
      } else {
        pushText(parts, p.text);
      }
    } else if (isObj(p.functionCall)) {
      parts.push({
        kind: 'tool_call',
        name: str(p.functionCall, 'name') ?? 'function',
        args: normalizeArgs(p.functionCall.args),
      });
    } else if (isObj(p.functionResponse)) {
      parts.push({
        kind: 'tool_result',
        name: str(p.functionResponse, 'name'),
        text: normalizeArgs(p.functionResponse.response),
      });
    } else if (isObj(p.inlineData)) {
      const data = str(p.inlineData, 'data');
      parts.push({
        kind: 'image',
        mediaType: str(p.inlineData, 'mimeType') ?? null,
        bytes: data ? base64ByteLen(data) : null,
      });
    }
  }
  return parts;
}

function parseGeminiRequest(req: Obj): ParsedRequest {
  const system: string[] = [];
  const messages: ParsedMessage[] = [];
  const tools: ParsedToolDef[] = [];

  const sysObj = get(req, 'systemInstruction') ?? get(req, 'system_instruction');
  if (isObj(sysObj)) {
    const sysText = arr(sysObj, 'parts')
      .map((p) => str(p, 'text') ?? '')
      .filter(Boolean)
      .join('\n');
    if (sysText) system.push(sysText);
  }

  for (const t of arr(req, 'tools')) {
    for (const decl of arr(t, 'functionDeclarations')) {
      if (!isObj(decl)) continue;
      tools.push({
        name: str(decl, 'name') ?? 'function',
        description: str(decl, 'description'),
        schema: get(decl, 'parameters'),
      });
    }
  }

  for (const c of arr(req, 'contents')) {
    if (!isObj(c)) continue;
    const role = str(c, 'role') ?? 'user';
    const parts = parseGeminiParts(arr(c, 'parts'));
    if (parts.length === 0) continue;
    const onlyToolResults = parts.every((p) => p.kind === 'tool_result');
    messages.push({
      role: onlyToolResults ? 'tool' : role === 'model' ? 'assistant' : 'user',
      parts,
    });
  }

  return { dialect: 'gemini', system, tools, messages, params: extractParams(req) };
}

// ---------------------------------------------------------------------------
// 响应解析（完整 JSON + 原始 SSE 帧兜底）
// ---------------------------------------------------------------------------

function extractError(obj: Obj): { type?: string; message: string } | undefined {
  const err = get(obj, 'error');
  if (isObj(err)) {
    const message = str(err, 'message') ?? JSON.stringify(err);
    return { type: str(err, 'type') ?? str(err, 'code'), message };
  }
  if (typeof err === 'string' && err) {
    return { message: err };
  }
  return undefined;
}

function parseOpenAiChatResponse(resp: Obj): ParsedResponse {
  const error = extractError(resp);
  if (error) return { dialect: 'openai-chat', parts: [], error };

  const parts: ContentPart[] = [];
  const choice = arr(resp, 'choices')[0];
  const msg = get(choice, 'message');
  if (isObj(msg)) {
    const reasoning = str(msg, 'reasoning_content') ?? str(msg, 'reasoning');
    pushThinking(parts, reasoning);
    parts.push(...parseChatParts(msg.content));
    for (const tc of arr(msg, 'tool_calls')) {
      if (!isObj(tc)) continue;
      const fn = isObj(tc.function) ? tc.function : tc;
      parts.push({
        kind: 'tool_call',
        id: str(tc, 'id'),
        name: str(fn, 'name') ?? 'tool',
        args: normalizeArgs(get(fn, 'arguments')),
      });
    }
  }
  const reasoningTokens =
    num(get(get(resp, 'usage'), 'completion_tokens_details'), 'reasoning_tokens') ?? 0;
  const hasVisibleThinking = parts.some((p) => p.kind === 'thinking' && p.text.length > 0);
  return {
    dialect: 'openai-chat',
    parts,
    stopReason: str(choice, 'finish_reason'),
    hasHiddenThinking: !hasVisibleThinking && reasoningTokens > 0,
  };
}

function parseOpenAiResponsesResponse(resp: Obj): ParsedResponse {
  const error = extractError(resp);
  if (error) return { dialect: 'openai-responses', parts: [], error };

  const parts: ContentPart[] = [];
  let sawEmptyReasoningBlock = false;
  for (const item of arr(resp, 'output')) {
    if (!isObj(item)) continue;
    const itemType = str(item, 'type');
    if (itemType === 'reasoning') {
      const summary = arr(item, 'summary')
        .map((s) => str(s, 'text') ?? '')
        .filter(Boolean)
        .join('\n');
      if (summary) {
        pushThinking(parts, summary);
      } else {
        sawEmptyReasoningBlock = true;
      }
    } else if (itemType === 'message') {
      parts.push(...parseChatParts(item.content));
    } else if (itemType === 'function_call') {
      parts.push({
        kind: 'tool_call',
        id: str(item, 'call_id') ?? str(item, 'id'),
        name: str(item, 'name') ?? 'function',
        args: normalizeArgs(item.arguments),
      });
    } else if (itemType === 'web_search_call') {
      parts.push({ kind: 'other', label: 'web_search' });
    } else if (itemType) {
      parts.push({ kind: 'other', label: itemType });
    }
  }
  const outputText = str(resp, 'output_text');
  if (outputText && !parts.some((p) => p.kind === 'text')) {
    pushText(parts, outputText);
  }
  const reasoningTokens =
    num(get(get(resp, 'usage'), 'output_tokens_details'), 'reasoning_tokens') ?? 0;
  const hasVisibleThinking = parts.some((p) => p.kind === 'thinking' && p.text.length > 0);
  return {
    dialect: 'openai-responses',
    parts,
    stopReason: str(resp, 'status'),
    hasHiddenThinking: !hasVisibleThinking && (sawEmptyReasoningBlock || reasoningTokens > 0),
  };
}

function parseAnthropicResponse(resp: Obj): ParsedResponse {
  const error = extractError(resp);
  if (error) return { dialect: 'anthropic', parts: [], error };

  const rawParts = parseAnthropicBlocks(resp.content);
  const hasRedacted = rawParts.some((p) => p.kind === 'thinking' && p.redacted);
  const parts = rawParts.filter((p) => !(p.kind === 'thinking' && p.redacted && !p.text));
  const hasVisibleThinking = parts.some((p) => p.kind === 'thinking' && p.text.length > 0);
  return {
    dialect: 'anthropic',
    parts,
    stopReason: str(resp, 'stop_reason'),
    hasHiddenThinking: !hasVisibleThinking && hasRedacted,
  };
}

function parseGeminiResponse(resp: Obj): ParsedResponse {
  const error = extractError(resp);
  if (error) return { dialect: 'gemini', parts: [], error };

  const cand = arr(resp, 'candidates')[0];
  const parts = parseGeminiParts(arr(get(cand, 'content'), 'parts'));
  const thoughtsTokens = num(get(resp, 'usageMetadata'), 'thoughtsTokenCount') ?? 0;
  const hasVisibleThinking = parts.some((p) => p.kind === 'thinking' && p.text.length > 0);
  return {
    dialect: 'gemini',
    parts,
    stopReason: str(cand, 'finishReason'),
    hasHiddenThinking: !hasVisibleThinking && thoughtsTokens > 0,
  };
}

/** 原始 SSE 流文本兜底解析（兼容历史或未拼装完成的流式响应）。 */
function parseSseResponse(raw: string, fallbackDialect: ClientDialect | null): ParsedResponse | null {
  const dataPayloads: Json[] = [];
  for (const line of raw.split(/\r?\n/)) {
    const trimmed = line.trim();
    if (!trimmed.startsWith('data:')) continue;
    const payload = trimmed.slice(5).trim();
    if (!payload || payload === '[DONE]') continue;
    const parsed = tryParseJson(payload);
    if (parsed !== undefined) dataPayloads.push(parsed);
  }
  if (dataPayloads.length === 0) return null;

  let textBuf = '';
  let thinkingBuf = '';
  let stopReason: string | undefined;
  let detected: ClientDialect | null = fallbackDialect;
  let sawEmptyReasoning = false;
  const toolMap = new Map<string, { id?: string; name: string; args: string }>();

  for (const frame of dataPayloads) {
    if (!isObj(frame)) continue;
    const type = str(frame, 'type');

    // OpenAI Responses SSE
    if (type === 'response.completed' && isObj(frame.response)) {
      return parseOpenAiResponsesResponse(frame.response);
    }
    if (type === 'response.output_text.delta') {
      detected = 'openai-responses';
      textBuf += str(frame, 'delta') ?? '';
      continue;
    }
    if (type === 'response.reasoning_summary_text.delta') {
      detected = 'openai-responses';
      thinkingBuf += str(frame, 'delta') ?? '';
      continue;
    }
    if (type === 'response.output_item.added' && str(get(frame, 'item'), 'type') === 'reasoning') {
      detected = 'openai-responses';
      sawEmptyReasoning = true;
      continue;
    }

    // Anthropic SSE
    if (type === 'content_block_delta' && isObj(frame.delta)) {
      detected = 'anthropic';
      const dt = str(frame.delta, 'type');
      if (dt === 'text_delta') textBuf += str(frame.delta, 'text') ?? '';
      if (dt === 'thinking_delta') thinkingBuf += str(frame.delta, 'thinking') ?? '';
      continue;
    }
    if (type === 'message_delta' && isObj(frame.delta)) {
      detected = 'anthropic';
      stopReason = str(frame.delta, 'stop_reason') ?? stopReason;
      continue;
    }

    // OpenAI Chat Completions SSE
    if (Array.isArray(frame.choices)) {
      detected = 'openai-chat';
      const c = frame.choices[0];
      if (isObj(c)) {
        stopReason = str(c, 'finish_reason') ?? stopReason;
        const delta = get(c, 'delta');
        if (isObj(delta)) {
          textBuf += str(delta, 'content') ?? '';
          thinkingBuf += str(delta, 'reasoning_content') ?? str(delta, 'reasoning') ?? '';
          for (const tc of arr(delta, 'tool_calls')) {
            if (!isObj(tc)) continue;
            const key = String(num(tc, 'index') ?? str(tc, 'id') ?? 0);
            const cur = toolMap.get(key) ?? { id: str(tc, 'id'), name: '', args: '' };
            const fn = get(tc, 'function');
            if (str(tc, 'id')) cur.id = str(tc, 'id');
            if (str(fn, 'name')) cur.name += str(fn, 'name')!;
            if (str(fn, 'arguments')) cur.args += str(fn, 'arguments')!;
            toolMap.set(key, cur);
          }
        }
      }
      continue;
    }

    // Gemini SSE
    if (Array.isArray(frame.candidates)) {
      detected = 'gemini';
      const cand = frame.candidates[0];
      stopReason = str(cand, 'finishReason') ?? stopReason;
      for (const p of parseGeminiParts(arr(get(cand, 'content'), 'parts'))) {
        if (p.kind === 'text') textBuf += p.text;
        else if (p.kind === 'thinking') thinkingBuf += p.text;
      }
    }
  }

  const parts: ContentPart[] = [];
  if (thinkingBuf) parts.push({ kind: 'thinking', text: thinkingBuf });
  if (textBuf) parts.push({ kind: 'text', text: textBuf });
  for (const tc of toolMap.values()) {
    parts.push({ kind: 'tool_call', id: tc.id, name: tc.name || 'tool', args: normalizeArgs(tc.args) });
  }
  if (parts.length === 0 && !sawEmptyReasoning) return null;

  return {
    dialect: detected ?? 'openai-chat',
    parts,
    stopReason,
    hasHiddenThinking: !thinkingBuf && sawEmptyReasoning,
  };
}

/** 联合解析一次网关请求的 request_body 与 response_body（两翼相互独立容错）。 */
export function parseGatewayBodies(input: {
  requestBody: string | null;
  responseBody: string | null;
  requestBytes: number | null;
  responseBytes: number | null;
  captureStatus: string | null;
}): {
  dialect: ClientDialect | null;
  request: RequestParseResult;
  response: ResponseParseResult;
} {
  const reqRaw = input.requestBody;
  const respRaw = input.responseBody;
  const reqJson = reqRaw ? tryParseJson(reqRaw) : undefined;
  const respJson = respRaw ? tryParseJson(respRaw) : undefined;
  let dialect = detectDialect(reqJson, respJson);

  let request: RequestParseResult;
  if (!reqRaw || !reqRaw.trim()) {
    request = { kind: 'empty' };
  } else if (!isObj(reqJson)) {
    request = looksTruncated(reqRaw, input.requestBytes, input.captureStatus)
      ? { kind: 'truncated' }
      : { kind: 'unparseable' };
  } else {
    const reqDialect = detectDialect(reqJson, respJson) ?? 'openai-chat';
    dialect = dialect ?? reqDialect;
    const data =
      reqDialect === 'anthropic'
        ? parseAnthropicRequest(reqJson)
        : reqDialect === 'openai-responses'
          ? parseOpenAiResponsesRequest(reqJson)
          : reqDialect === 'gemini'
            ? parseGeminiRequest(reqJson)
            : parseOpenAiChatRequest(reqJson);
    request = { kind: 'parsed', data };
  }

  let response: ResponseParseResult;
  if (!respRaw || !respRaw.trim()) {
    response = { kind: 'empty' };
  } else if (isObj(respJson)) {
    const respDialect = detectDialect(reqJson, respJson) ?? dialect ?? 'openai-chat';
    dialect = dialect ?? respDialect;
    const data =
      respDialect === 'anthropic'
        ? parseAnthropicResponse(respJson)
        : respDialect === 'openai-responses'
          ? parseOpenAiResponsesResponse(respJson)
          : respDialect === 'gemini'
            ? parseGeminiResponse(respJson)
            : parseOpenAiChatResponse(respJson);
    response = { kind: 'parsed', data };
  } else {
    const sse = parseSseResponse(respRaw, dialect);
    if (sse) {
      dialect = dialect ?? sse.dialect;
      response = { kind: 'parsed', data: sse };
    } else {
      response = looksTruncated(respRaw, input.responseBytes, input.captureStatus)
        ? { kind: 'truncated' }
        : { kind: 'unparseable' };
    }
  }

  return { dialect, request, response };
}
