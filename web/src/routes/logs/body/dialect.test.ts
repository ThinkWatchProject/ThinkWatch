// @vitest-environment node
import { describe, expect, it } from 'vitest';
import { parseGatewayBodies } from './dialect';

describe('parseGatewayBodies 多协议解析与单侧截断降级', () => {
  it('解析 OpenAI Chat Completions 请求与带思考/工具调用的响应', () => {
    const req = JSON.stringify({
      model: 'gpt-5',
      temperature: 0.2,
      messages: [
        { role: 'system', content: 'You are helpful.' },
        { role: 'user', content: 'First question' },
        { role: 'assistant', content: 'First answer' },
        { role: 'user', content: 'Run search' },
      ],
      tools: [
        { type: 'function', function: { name: 'web_search', description: 'Search web' } },
      ],
    });
    const resp = JSON.stringify({
      object: 'chat.completion',
      choices: [
        {
          finish_reason: 'tool_calls',
          message: {
            role: 'assistant',
            reasoning_content: 'Need to call search first.',
            content: 'Searching now.',
            tool_calls: [
              { id: 'call_1', type: 'function', function: { name: 'web_search', arguments: '{"q":"thinkwatch"}' } },
            ],
          },
        },
      ],
    });

    const out = parseGatewayBodies({
      requestBody: req,
      responseBody: resp,
      requestBytes: req.length,
      responseBytes: resp.length,
      captureStatus: 'captured',
    });

    expect(out.dialect).toBe('openai-chat');
    expect(out.request.kind).toBe('parsed');
    if (out.request.kind === 'parsed') {
      expect(out.request.data.system).toEqual(['You are helpful.']);
      expect(out.request.data.tools.map((t) => t.name)).toEqual(['web_search']);
      expect(out.request.data.messages).toHaveLength(3);
    }
    expect(out.response.kind).toBe('parsed');
    if (out.response.kind === 'parsed') {
      expect(out.response.data.parts.map((p) => p.kind)).toEqual(['thinking', 'text', 'tool_call']);
      expect(out.response.data.stopReason).toBe('tool_calls');
    }
  });

  it('请求超大截断无法解析时独立降级，但 Responses 回答仍可完整解析并识别未返回思考', () => {
    const truncatedReq = '{"model":"gpt-6.2-sol","input":[{"role":"user","content":"huge payload...';
    const resp = JSON.stringify({
      object: 'response',
      status: 'completed',
      output: [
        { type: 'reasoning', summary: [] },
        {
          type: 'message',
          role: 'assistant',
          content: [{ type: 'output_text', text: '| 曲目 | 结果 |\n| --- | --- |\n| 18 | ok |' }],
        },
      ],
      usage: { output_tokens_details: { reasoning_tokens: 120 } },
    });

    const out = parseGatewayBodies({
      requestBody: truncatedReq,
      responseBody: resp,
      requestBytes: 8 * 1024 * 1024,
      responseBytes: resp.length,
      captureStatus: 'truncated',
    });

    expect(out.dialect).toBe('openai-responses');
    expect(out.request.kind).toBe('truncated');
    expect(out.response.kind).toBe('parsed');
    if (out.response.kind === 'parsed') {
      expect(out.response.data.hasHiddenThinking).toBe(true);
      expect(out.response.data.parts).toEqual([
        { kind: 'text', text: '| 曲目 | 结果 |\n| --- | --- |\n| 18 | ok |' },
      ]);
    }
  });

  it('支持 Anthropic Messages 与 redacted_thinking 及 Gemini 协议', () => {
    const anthResp = JSON.stringify({
      type: 'message',
      stop_reason: 'end_turn',
      content: [
        { type: 'redacted_thinking', data: 'opaque' },
        { type: 'text', text: 'Done.' },
      ],
    });
    const anth = parseGatewayBodies({
      requestBody: JSON.stringify({
        system: 'Sys',
        messages: [{ role: 'user', content: [{ type: 'text', text: 'Hi' }] }],
      }),
      responseBody: anthResp,
      requestBytes: 80,
      responseBytes: anthResp.length,
      captureStatus: 'captured',
    });
    expect(anth.dialect).toBe('anthropic');
    expect(anth.response.kind).toBe('parsed');
    if (anth.response.kind === 'parsed') {
      expect(anth.response.data.hasHiddenThinking).toBe(true);
      expect(anth.response.data.parts).toEqual([{ kind: 'text', text: 'Done.' }]);
    }

    const gemResp = JSON.stringify({
      candidates: [
        {
          finishReason: 'STOP',
          content: { parts: [{ thought: true, text: 'plan' }, { text: 'answer' }] },
        },
      ],
    });
    const gem = parseGatewayBodies({
      requestBody: JSON.stringify({ contents: [{ role: 'user', parts: [{ text: 'hello' }] }] }),
      responseBody: gemResp,
      requestBytes: 64,
      responseBytes: gemResp.length,
      captureStatus: 'captured',
    });
    expect(gem.dialect).toBe('gemini');
    expect(gem.response.kind).toBe('parsed');
    if (gem.response.kind === 'parsed') {
      expect(gem.response.data.parts).toEqual([
        { kind: 'thinking', text: 'plan', redacted: false },
        { kind: 'text', text: 'answer' },
      ]);
    }
  });

  it('兼容原始 SSE 响应文本兜底拼接', () => {
    const sse = [
      'data: {"choices":[{"delta":{"reasoning_content":"step 1"}}]}',
      'data: {"choices":[{"delta":{"content":"Hello "}}]}',
      'data: {"choices":[{"delta":{"content":"world"},"finish_reason":"stop"}]}',
      'data: [DONE]',
    ].join('\n');

    const out = parseGatewayBodies({
      requestBody: null,
      responseBody: sse,
      requestBytes: null,
      responseBytes: sse.length,
      captureStatus: 'captured',
    });
    expect(out.response.kind).toBe('parsed');
    if (out.response.kind === 'parsed') {
      expect(out.response.data.parts).toEqual([
        { kind: 'thinking', text: 'step 1' },
        { kind: 'text', text: 'Hello world' },
      ]);
      expect(out.response.data.stopReason).toBe('stop');
    }
  });
});
