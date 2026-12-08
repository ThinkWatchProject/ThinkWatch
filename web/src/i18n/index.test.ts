import { describe, expect, it } from 'vitest';
import { SUPPORTED_LANGUAGES, bcp47Locale, isSupportedLang, preferredLanguage } from './index';
import { guardAboutLocalized } from '@/routes/gateway/security/names';

describe('i18n 6 语言配置与语言探测', () => {
  it('暴露全部 6 种控制台语言', () => {
    expect(SUPPORTED_LANGUAGES.map((item) => item.code)).toEqual([
      'en',
      'zh',
      'zh-TW',
      'ja',
      'ko',
      'es',
    ]);
    expect(isSupportedLang('zh-TW')).toBe(true);
    expect(isSupportedLang('ja')).toBe(true);
    expect(isSupportedLang('fr')).toBe(false);
  });

  it('按浏览器语言列表准确识别繁体中文、简体中文、日、韩、西、英', () => {
    expect(preferredLanguage(['zh-TW', 'en-US'])).toBe('zh-TW');
    expect(preferredLanguage(['zh-HK'])).toBe('zh-TW');
    expect(preferredLanguage(['zh-MO'])).toBe('zh-TW');
    expect(preferredLanguage(['zh-Hant-TW'])).toBe('zh-TW');
    expect(preferredLanguage(['zh-CN'])).toBe('zh');
    expect(preferredLanguage(['zh-Hans'])).toBe('zh');
    expect(preferredLanguage(['ja-JP'])).toBe('ja');
    expect(preferredLanguage(['ko-KR'])).toBe('ko');
    expect(preferredLanguage(['es-MX'])).toBe('es');
    expect(preferredLanguage(['fr-FR', 'de-DE'])).toBe('en');
    expect(preferredLanguage(['fr-FR', 'ja'])).toBe('ja');
  });

  it('将内部语言代码映射为标准 BCP 47 Locale', () => {
    expect(bcp47Locale('en')).toBe('en-US');
    expect(bcp47Locale('zh')).toBe('zh-CN');
    expect(bcp47Locale('zh-TW')).toBe('zh-TW');
    expect(bcp47Locale('ja')).toBe('ja-JP');
    expect(bcp47Locale('ko')).toBe('ko-KR');
    expect(bcp47Locale('es')).toBe('es-ES');
  });

  it('为 5 种非英文语言渲染安全规则前缀说明', () => {
    const matcher = { kind: 'prefix' as const, prefix: 'sk-', min_tail: 20 };
    expect(guardAboutLocalized('en', matcher)).toBeUndefined();
    expect(guardAboutLocalized('zh', matcher)).toContain('`sk-`');
    expect(guardAboutLocalized('zh-TW', matcher)).toContain('開頭');
    expect(guardAboutLocalized('ja', matcher)).toContain('で始まり');
    expect(guardAboutLocalized('ko', matcher)).toContain('시작');
    expect(guardAboutLocalized('es', matcher)).toContain('Comienza con');
  });
});
