// @vitest-environment node
import { describe, expect, it } from 'vitest';
import { parseQuery, removeFilterToken } from './query-parser';

const id = '11111111-2222-3333-4444-555555555555';

describe('parseQuery', () => {
  it('distinguishes empty input from free text', () => {
    expect(parseQuery('')).toEqual({ params: {}, excludes: [] });
    expect(parseQuery('connection refused')).toEqual({ params: { q: 'connection refused' }, excludes: [] });
  });

  it('keeps the last value per key and joins text around filters', () => {
    expect(parseQuery(`hello level:info path:"/admin users" api_key_id:${id} level:error there`)).toEqual({
      params: { level: 'error', path: '/admin users', api_key_id: id, q: 'hello there' },
      excludes: [],
    });
  });

  it('keeps exclusions out of free text and quotes backend delimiters', () => {
    expect(parseQuery(`before -level:debug -api_key_id:${id} -tag:"a,b" -path:"with space" after`)).toEqual({
      params: { q: 'before after' },
      excludes: ['level:debug', `api_key_id:${id}`, 'tag:"a,b"', 'path:"with space"'],
    });
    expect(parseQuery('-path:/health')).toEqual({ params: {}, excludes: ['path:/health'] });
  });
});

describe('removeFilterToken', () => {
  it('removes only the selected sign of a filter', () => {
    const query = 'level:error -level:debug target:auth';
    expect(removeFilterToken(query, 'level', false)).toBe('-level:debug target:auth');
    expect(removeFilterToken(query, 'level', true)).toBe('level:error target:auth');
    expect(removeFilterToken(query, 'path', false)).toBe(query);
  });

  it('removes whole quoted values and audit IDs without leaving whitespace', () => {
    const query = `hello path:"/api/v1 admin" world api_key_id:${id}`;
    const withoutPath = removeFilterToken(query, 'path', false);
    expect(withoutPath).toBe(`hello world api_key_id:${id}`);
    expect(removeFilterToken(withoutPath, 'api_key_id', false)).toBe('hello world');
  });
});
