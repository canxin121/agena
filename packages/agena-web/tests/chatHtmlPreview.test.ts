import { describe, expect, test } from 'bun:test'
import {
  INLINE_HTML_IFRAME_SANDBOX,
  MAX_INLINE_PREVIEW_HEIGHT,
  MIN_INLINE_PREVIEW_HEIGHT,
  NEW_TAB_IFRAME_SANDBOX,
  STORAGE_SHIM_TAG,
  buildSandboxedNewTabHtml,
  injectStorageShim,
  isFenceClosed,
  parseHtmlPreviewDirective,
  resolveStaticPreviewTarget,
  splitHtmlPreviewSegments,
} from '../src/components/markdown/htmlInlinePreview'

describe('parseHtmlPreviewDirective', () => {
  test('parses JSON directive with all fields', () => {
    const parsed = parseHtmlPreviewDirective(
      JSON.stringify({
        path: './dist/index.html',
        rootDir: '/workspace/demo/',
        title: 'Landing Page',
        height: 520,
      }),
    )
    expect(parsed).toEqual({
      path: 'dist/index.html',
      rootDir: '/workspace/demo',
      title: 'Landing Page',
      height: 520,
    })
  })

  test('parses YAML-like key: value lines with quotes and comments', () => {
    const parsed = parseHtmlPreviewDirective(`
      # Preview config
      path: "site/app.html"
      title: 'Interactive Chart'
      height: 480px
    `)
    expect(parsed).toEqual({
      path: 'site/app.html',
      title: 'Interactive Chart',
      height: 480,
    })
  })

  test('parses single-line bare html path and clamps height bounds', () => {
    expect(parseHtmlPreviewDirective('public/demo.htm')).toEqual({
      path: 'public/demo.htm',
    })
    expect(parseHtmlPreviewDirective('path: index.html\nheight: 50')?.height).toBe(MIN_INLINE_PREVIEW_HEIGHT)
    expect(parseHtmlPreviewDirective('path: index.html\nheight: 5000')?.height).toBe(MAX_INLINE_PREVIEW_HEIGHT)
  })

  test('parses url/target directives in JSON, key-value, and bare http(s) forms', () => {
    expect(
      parseHtmlPreviewDirective(
        JSON.stringify({
          url: 'http://127.0.0.1:5173/dashboard',
          title: 'Local Dev App',
          height: 540,
        }),
      ),
    ).toEqual({
      url: 'http://127.0.0.1:5173/dashboard',
      title: 'Local Dev App',
      height: 540,
    })

    expect(
      parseHtmlPreviewDirective(
        JSON.stringify({
          target: 'https://192.168.1.50:8080/metrics?tab=live',
        }),
      ),
    ).toEqual({
      url: 'https://192.168.1.50:8080/metrics?tab=live',
    })

    expect(
      parseHtmlPreviewDirective(`
        # Live server preview
        url: http://127.0.0.1:5173/dashboard
        title: "Vite Dashboard"
        height: 460px
      `),
    ).toEqual({
      url: 'http://127.0.0.1:5173/dashboard',
      title: 'Vite Dashboard',
      height: 460,
    })

    expect(
      parseHtmlPreviewDirective(`
        target: 'http://192.168.1.50:8080'
        title: LAN Service
      `),
    ).toEqual({
      url: 'http://192.168.1.50:8080/',
      title: 'LAN Service',
    })

    expect(parseHtmlPreviewDirective('http://127.0.0.1:5173')).toEqual({
      url: 'http://127.0.0.1:5173/',
    })

    expect(parseHtmlPreviewDirective('"https://192.168.1.50:8080/app"')).toEqual({
      url: 'https://192.168.1.50:8080/app',
    })

    // Bare host:port without scheme normalizes to http:// and preserves fragments
    expect(parseHtmlPreviewDirective('127.0.0.1:8080')).toEqual({
      url: 'http://127.0.0.1:8080/',
    })
    expect(parseHtmlPreviewDirective('0.0.0.0:8000/docs')).toEqual({
      url: 'http://0.0.0.0:8000/docs',
    })
    expect(parseHtmlPreviewDirective('[::1]:3000/app')).toEqual({
      url: 'http://[::1]:3000/app',
    })
    expect(parseHtmlPreviewDirective('grafana:3000/d/main')).toEqual({
      url: 'http://grafana:3000/d/main',
    })
    expect(parseHtmlPreviewDirective('url: localhost:5173/dashboard?tab=1#/panel')).toEqual({
      url: 'http://localhost:5173/dashboard?tab=1#/panel',
    })
    expect(parseHtmlPreviewDirective('target: 192.168.1.50:3000/metrics')).toEqual({
      url: 'http://192.168.1.50:3000/metrics',
    })
    expect(
      parseHtmlPreviewDirective(`
        ---
        host: 192.168.1.50
        port: 8080
        path: /dashboard?tab=2
        title: Structured Host+Port
        ---
      `),
    ).toEqual({
      url: 'http://192.168.1.50:8080/dashboard?tab=2',
      title: 'Structured Host+Port',
    })
    expect(parseHtmlPreviewDirective('port: 5173\ntitle: Vite Dev')).toEqual({
      url: 'http://127.0.0.1:5173/',
      title: 'Vite Dev',
    })
  })

  test('rejects invalid, empty, traversal, or disallowed URL-scheme directives', () => {
    expect(parseHtmlPreviewDirective('')).toBeNull()
    expect(parseHtmlPreviewDirective('{ bad json')).toBeNull()
    expect(parseHtmlPreviewDirective('{"title": "Missing path"}')).toBeNull()
    expect(parseHtmlPreviewDirective('height:500')).toBeNull()
    expect(parseHtmlPreviewDirective('port: 99999')).toBeNull()
    expect(parseHtmlPreviewDirective('path: ../secret.html')).toBeNull()
    expect(parseHtmlPreviewDirective('path: javascript:alert(1)')).toBeNull()
    expect(parseHtmlPreviewDirective('path: https://evil.example/index.html')).toBeNull()
    expect(parseHtmlPreviewDirective('not-an-html-file.txt')).toBeNull()
    expect(parseHtmlPreviewDirective('url: javascript:alert(1)')).toBeNull()
    expect(parseHtmlPreviewDirective('target: file:///etc/passwd')).toBeNull()
    expect(parseHtmlPreviewDirective('url: data:text/html,<h1>x</h1>')).toBeNull()
    expect(parseHtmlPreviewDirective('url: ftp://127.0.0.1:21')).toBeNull()
    expect(parseHtmlPreviewDirective('{"url": "javascript:alert(1)"}')).toBeNull()
    expect(parseHtmlPreviewDirective('{"target": "file:///etc/passwd"}')).toBeNull()
    expect(parseHtmlPreviewDirective('javascript:alert(1)')).toBeNull()
    expect(parseHtmlPreviewDirective('file:///etc/passwd')).toBeNull()
    expect(parseHtmlPreviewDirective('url: not-a-valid-url')).toBeNull()
  })
})

describe('resolveStaticPreviewTarget', () => {
  test('resolves relative path against active workspace directory', () => {
    expect(resolveStaticPreviewTarget({ path: 'dist/index.html' }, '/repo/app/')).toEqual({
      rootDir: '/repo/app',
      entryPath: 'dist/index.html',
    })
    expect(resolveStaticPreviewTarget({ path: 'dist/index.html' }, null)).toBeNull()
  })

  test('resolves explicit rootDir and absolute paths safely', () => {
    expect(
      resolveStaticPreviewTarget({ path: '/repo/app/out/demo.html', rootDir: '/repo/app' }, null),
    ).toEqual({
      rootDir: '/repo/app',
      entryPath: 'out/demo.html',
    })
    expect(resolveStaticPreviewTarget({ path: '/repo/app/out/demo.html' }, '/repo/app')).toEqual({
      rootDir: '/repo/app',
      entryPath: 'out/demo.html',
    })
    expect(resolveStaticPreviewTarget({ path: '/other/dir/demo.html' }, '/repo/app')).toEqual({
      rootDir: '/other/dir',
      entryPath: 'demo.html',
    })
    expect(
      resolveStaticPreviewTarget({ path: '/etc/passwd', rootDir: '/repo/app' }, '/repo/app'),
    ).toBeNull()
    expect(resolveStaticPreviewTarget({ url: 'http://127.0.0.1:5173/' }, '/repo/app')).toBeNull()
  })
})

describe('injectStorageShim', () => {
  test('injects storage shim after <head> and is idempotent', () => {
    const input = '<!doctype html><html><head><title>Test</title></head><body><script>localStorage.setItem("a","1")</script></body></html>'
    const output = injectStorageShim(input)
    expect(output).toContain(STORAGE_SHIM_TAG)
    expect(output.indexOf(STORAGE_SHIM_TAG)).toBeGreaterThan(output.indexOf('<head>'))
    expect(output.indexOf(STORAGE_SHIM_TAG)).toBeLessThan(output.indexOf('<title>'))
    expect(injectStorageShim(output)).toBe(output)
  })

  test('prepends storage shim for HTML fragments without <head>', () => {
    const fragment = '<div id="app">Hello</div><script>sessionStorage.setItem("k","v")</script>'
    const output = injectStorageShim(fragment)
    expect(output.startsWith(`${STORAGE_SHIM_TAG}\n`)).toBe(true)
    expect(output).toContain(fragment)
  })
})

describe('safe sandboxed new-tab shell', () => {
  test('never enables allow-same-origin and escapes srcdoc + title safely', () => {
    expect(INLINE_HTML_IFRAME_SANDBOX).not.toContain('allow-same-origin')
    expect(NEW_TAB_IFRAME_SANDBOX).not.toContain('allow-same-origin')

    const maliciousHtml = '<h1>Hi</h1></iframe><script>alert("xss")</script><img src="x" onerror=\'1\'>'
    const maliciousTitle = '</title><script>alert(1)</script>'
    const shell = buildSandboxedNewTabHtml(maliciousHtml, maliciousTitle)

    expect(shell).toContain(`sandbox="${NEW_TAB_IFRAME_SANDBOX}"`)
    expect(shell).not.toContain('allow-same-origin')
    // Title must be escaped so it cannot close </title>
    expect(shell).toContain('<title>&lt;/title&gt;&lt;script&gt;alert(1)&lt;/script&gt;</title>')
    // Only one <iframe> and one </iframe> exist in the outer shell
    expect(shell.match(/<iframe\b/g)?.length).toBe(1)
    expect(shell.match(/<\/iframe>/g)?.length).toBe(1)
    // Inner HTML breakout characters are escaped inside srcdoc="..."
    expect(shell).toContain('&lt;/iframe&gt;&lt;script&gt;alert(&quot;xss&quot;)&lt;/script&gt;')
    // Storage shim is also present (escaped) inside the nested srcdoc
    expect(shell).toContain('data-agena-storage-shim')
  })
})

describe('splitHtmlPreviewSegments and streaming guard', () => {
  test('splits complete html/htm and agena-preview/html-preview fences while preserving prose', () => {
    const md = [
      'Here is a snippet:',
      '',
      '```html',
      '<h1>Hello</h1>',
      '```',
      '',
      'And a workspace preview:',
      '',
      '```agena-preview',
      'path: dist/index.html',
      'title: Dashboard',
      'height: 460',
      '```',
      '',
      'Done.',
    ].join('\n')

    const segments = splitHtmlPreviewSegments(md, false)
    expect(segments.map((s) => s.kind)).toEqual([
      'markdown',
      'html-snippet',
      'markdown',
      'workspace-preview',
      'markdown',
    ])

    const snippet = segments[1]
    expect(snippet?.kind).toBe('html-snippet')
    if (snippet?.kind === 'html-snippet') {
      expect(snippet.lang).toBe('html')
      expect(snippet.code).toBe('<h1>Hello</h1>\n')
    }

    const ws = segments[3]
    expect(ws?.kind).toBe('workspace-preview')
    if (ws?.kind === 'workspace-preview') {
      expect(ws.directive).toEqual({
        path: 'dist/index.html',
        title: 'Dashboard',
        height: 460,
      })
    }
  })

  test('supports htm and html-preview aliases', () => {
    const md = '```htm\n<p>ok</p>\n```\n\n```html-preview\n{"path":"demo.html"}\n```\n'
    const segments = splitHtmlPreviewSegments(md, false)
    expect(segments.filter((s) => s.kind === 'html-snippet')).toHaveLength(1)
    expect(segments.filter((s) => s.kind === 'workspace-preview')).toHaveLength(1)
  })

  test('splits agena-preview and html-preview blocks with url/target/bare HTTP(S) directives', () => {
    const md = [
      'Live dev server:',
      '',
      '```agena-preview',
      'url: http://127.0.0.1:5173/dashboard',
      'title: Dev Dashboard',
      'height: 500',
      '```',
      '',
      'Bare URL block:',
      '',
      '```html-preview',
      'http://192.168.1.50:8080',
      '```',
      '',
      'Invalid scheme stays markdown:',
      '',
      '```agena-preview',
      'url: javascript:alert(1)',
      '```',
    ].join('\n')

    const segments = splitHtmlPreviewSegments(md, false)
    const previews = segments.filter((s) => s.kind === 'workspace-preview')
    expect(previews).toHaveLength(2)

    if (previews[0]?.kind === 'workspace-preview') {
      expect(previews[0].directive).toEqual({
        url: 'http://127.0.0.1:5173/dashboard',
        title: 'Dev Dashboard',
        height: 500,
      })
    }
    if (previews[1]?.kind === 'workspace-preview') {
      expect(previews[1].directive).toEqual({
        url: 'http://192.168.1.50:8080/',
      })
    }
  })

  test('streaming guard keeps unclosed mid-stream fences as plain markdown until closed', () => {
    const streamingPartial = 'Building page...\n\n```html\n<!doctype html>\n<h1>Streaming'
    const partialSegments = splitHtmlPreviewSegments(streamingPartial, true)
    expect(partialSegments).toHaveLength(1)
    expect(partialSegments[0]?.kind).toBe('markdown')
    expect(partialSegments[0]?.kind === 'markdown' ? partialSegments[0].content : '').toBe(streamingPartial)

    // Once the closing fence arrives, even if still streaming trailing text, it upgrades to preview
    const closedWhileStreaming = `${streamingPartial}</h1>\n\`\`\`\n\nMore explanation...`
    const closedSegments = splitHtmlPreviewSegments(closedWhileStreaming, true)
    expect(closedSegments.map((s) => s.kind)).toEqual(['markdown', 'html-snippet', 'markdown'])
  })

  test('keeps nested or quoted code examples literal', () => {
    const nested = '````markdown\n```html\n<h1>Example</h1>\n```\n````\n'
    const segments = splitHtmlPreviewSegments(nested, false)
    expect(segments).toHaveLength(1)
    expect(segments[0]?.kind).toBe('markdown')
  })

  test('isFenceClosed validates matching fence char and length', () => {
    expect(isFenceClosed(['```html', '<p>a</p>', '```'], 0, 3, '```')).toBe(true)
    expect(isFenceClosed(['````html', '<p>a</p>', '```'], 0, 3, '````')).toBe(false)
    expect(isFenceClosed(['~~~html', '<p>a</p>', '~~~'], 0, 3, '~~~')).toBe(true)
    expect(isFenceClosed(['```html', '<p>a</p>'], 0, 2, '```')).toBe(false)
  })
})
