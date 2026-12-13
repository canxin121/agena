import { describe, expect, test } from 'bun:test'
import { detectPreviewMode, isHtmlPath } from '../src/pages/files/fileKinds'
import {
  appendCacheBustParam,
  buildDraftHtmlSrcdoc,
  buildSafeNewTabHtml,
  HTML_PREVIEW_ERROR_MESSAGE_TYPE,
} from '../src/features/htmlPreview/sandboxHtml'
import {
  buildIsolatedPreviewFrameSrc,
  normalizePreviewAccess,
} from '../src/features/workspacePreview/model/previewAccess'

const now = 1_700_000_000_000
const origins = {
  backendOrigin: 'https://api.example.com',
  workbenchOrigin: 'https://agena.example.com',
}

describe('HTML file detection', () => {
  test('isHtmlPath matches .html and .htm case-insensitively', () => {
    expect(isHtmlPath('index.html')).toBe(true)
    expect(isHtmlPath('docs/PAGE.HTM')).toBe(true)
    expect(isHtmlPath('/workspace/a/b/demo.Html')).toBe(true)
    expect(isHtmlPath('app.xhtml')).toBe(false)
    expect(isHtmlPath('README.md')).toBe(false)
    expect(isHtmlPath('script.ts')).toBe(false)
    expect(isHtmlPath('html')).toBe(false)
  })

  test('detectPreviewMode returns html for .html and .htm files', () => {
    expect(detectPreviewMode('index.html')).toBe('html')
    expect(detectPreviewMode('nested/report.htm')).toBe('html')
    expect(detectPreviewMode('notes.md')).toBe('markdown')
    expect(detectPreviewMode('main.ts')).toBe('text')
  })
})

describe('buildDraftHtmlSrcdoc', () => {
  test('injects <base href> and storage/error shim into <head>', () => {
    const html = '<!DOCTYPE html><html><head><title>Demo</title></head><body><h1>Hi</h1></body></html>'
    const out = buildDraftHtmlSrcdoc(html, '/_preview/static/abc123/')

    expect(out).toContain('<head><base href="/_preview/static/abc123/"><script data-agena-html-preview-shim="1">')
    expect(out).toContain('localStorage')
    expect(out).toContain('sessionStorage')
    expect(out).toContain(HTML_PREVIEW_ERROR_MESSAGE_TYPE)
    expect(out).toContain('<title>Demo</title>')
  })

  test('does not inject duplicate <base> when HTML already contains one', () => {
    const html = '<html><head><base href="/custom/"></head><body>ok</body></html>'
    const out = buildDraftHtmlSrcdoc(html, '/_preview/static/abc123/')

    expect(out).toContain('<base href="/custom/">')
    expect(out).not.toContain('/_preview/static/abc123/')
    expect(out).toContain('data-agena-html-preview-shim="1"')
  })

  test('is idempotent across repeated invocations', () => {
    const html = '<!doctype html><html><body><p>Fragment</p></body></html>'
    const once = buildDraftHtmlSrcdoc(html, '/_preview/static/tok/')
    const twice = buildDraftHtmlSrcdoc(once, '/_preview/static/tok/')
    expect(twice).toBe(once)
  })

  test('escapes special characters in baseUrl attribute', () => {
    const out = buildDraftHtmlSrcdoc('<div>hi</div>', '/_preview/static/a&b"c/')
    expect(out).toContain('<base href="/_preview/static/a&amp;b&quot;c/">')
  })

  test('handles raw HTML fragments without head or html tags', () => {
    const out = buildDraftHtmlSrcdoc('<h1>Hello</h1>', '/_preview/static/tok/')
    expect(out).toStartWith('<base href="/_preview/static/tok/"><script data-agena-html-preview-shim="1">')
    expect(out).toEndWith('<h1>Hello</h1>')
  })
})

describe('buildSafeNewTabHtml & appendCacheBustParam', () => {
  test('wraps raw HTML fragments in a complete UTF-8 document', () => {
    const out = buildSafeNewTabHtml('<p>Hello</p>')
    expect(out).toContain('<!DOCTYPE html>')
    expect(out).toContain('<meta charset="utf-8">')
    expect(out).toContain('<p>Hello</p>')
  })

  test('preserves complete HTML documents with charset', () => {
    const doc = '<!DOCTYPE html><html><head><meta charset="utf-8"></head><body>ok</body></html>'
    expect(buildSafeNewTabHtml(doc)).toBe(doc)
  })

  test('appends cache-busting v query param cleanly for relative and absolute URLs', () => {
    expect(appendCacheBustParam('/_preview/static/tok/index.html', 0)).toBe('/_preview/static/tok/index.html')
    expect(appendCacheBustParam('/_preview/static/tok/index.html', 2)).toBe('/_preview/static/tok/index.html?v=2')
    expect(appendCacheBustParam('/_preview/static/tok/index.html?a=1#top', 3)).toBe(
      '/_preview/static/tok/index.html?a=1&v=3#top',
    )
  })
})

describe('previewAccess proxy-path mode support', () => {
  test('accepts relative /_preview/ URLs in proxy-path mode without throwing', () => {
    const access = normalizePreviewAccess(
      {
        url: '/_preview/s/token-123/',
        expiresAt: now + 30 * 60_000,
        generation: 'run-2',
        mode: 'proxy-path',
      },
      origins,
      now,
    )

    expect(access).toEqual({
      url: '/_preview/s/token-123/',
      expiresAt: now + 30 * 60_000,
      generation: 'run-2',
      mode: 'proxy-path',
    })

    expect(buildIsolatedPreviewFrameSrc(access, 4)).toBe('/_preview/s/token-123/?__oc_preview_refresh=4')
    expect(buildIsolatedPreviewFrameSrc(access, -1)).toBe('/_preview/s/token-123/?__oc_preview_refresh=0')
  })

  test('accepts relative /_preview/ URLs even when mode is omitted', () => {
    const access = normalizePreviewAccess(
      {
        url: '/_preview/s/token-abc/index.html',
        expiresAt: now + 30 * 60_000,
        generation: 'run-3',
      },
      origins,
      now,
    )
    expect(access.mode).toBe('proxy-path')
    expect(access.url).toBe('/_preview/s/token-abc/index.html')
  })

  test('rejects path traversal and non-/_preview/ URLs in proxy-path mode', () => {
    for (const badUrl of [
      '/api/v1/workbench/preview/s/demo/',
      '/_preview/../../api/v1/sessions',
      '//evil.example.com/_preview/x',
      'https://evil.example.com/_preview/x',
    ]) {
      expect(() =>
        normalizePreviewAccess(
          {
            url: badUrl,
            expiresAt: now + 30 * 60_000,
            generation: 'run-bad',
            mode: 'proxy-path',
          },
          origins,
          now,
        ),
      ).toThrow()
    }
  })

  test('preserves isolated-origin mode on absolute isolated URLs', () => {
    const access = normalizePreviewAccess(
      {
        url: 'https://p-random.preview.example.com/',
        expiresAt: now + 30 * 60_000,
        generation: 'run-iso',
        mode: 'isolated-origin',
      },
      origins,
      now,
    )
    expect(access.mode).toBe('isolated-origin')
    expect(buildIsolatedPreviewFrameSrc(access, 1)).toBe(
      'https://p-random.preview.example.com/?__oc_preview_refresh=1',
    )
  })
})
