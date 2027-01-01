// @vitest-environment node
import { expect, it } from 'vitest';
import { resolveCollision, sanitizePrefixInput, slugifyPrefix } from './prefix-utils';

it('generates a valid MCP prefix or leaves it empty for manual entry', () => {
  expect(slugifyPrefix('--My  GitHub/api_v2--')).toBe('my_github_api_v2');
  expect(slugifyPrefix('a'.repeat(50))).toBe('a'.repeat(32));
  expect(slugifyPrefix('!!___')).toBe('');
});

it('preserves cursor positions while typing, including consecutive separators', () => {
  expect(sanitizePrefixInput('@Foo  Bar@')).toBe('_foo__bar_');
});

it('finds the first suffix available for both the display name and the namespace', () => {
  const names = new Set<string>();
  const prefixes = new Set<string>();
  const resolve = () => resolveCollision('GitHub', 'github', names, prefixes);
  expect(resolve()).toEqual({ name: 'GitHub', prefix: 'github' });
  names.add('GitHub');
  expect(resolve()).toEqual({ name: 'GitHub #2', prefix: 'github_2' });
  prefixes.add('github_2');
  expect(resolve()).toEqual({ name: 'GitHub #3', prefix: 'github_3' });
  for (let i = 3; i < 100; i++) names.add(`GitHub #${i}`);
  expect(resolve()).toBeNull();
});
