import { describe, expect, test } from 'bun:test'
import { inlineMarkdownReferences } from '../src/features/inlineUi/references'
import { renderMarkdown, validateMarkdownLink } from '../src/lib/markdown'
import { extractFileUriPath, resolveWorkspaceFileLink } from '../src/lib/workspaceLinks'

describe('markdown resource hydration', () => {
  test('images never issue an unauthenticated request before Vue hydration', () => {
    const rendered = renderMarkdown('![generated](/api/v1/sessions/46/media?path=generated.png)')
    expect(rendered).toContain('data-oc-md-raw-src="/api/v1/sessions/46/media?path=generated.png"')
    expect(rendered).toContain('src="data:image/gif;base64,')
    expect(rendered).not.toContain('<img src="/api/')
  })
  test('audio and video URLs are also deferred until authenticated hydration', () => {
    for (const [tag, path] of [
      ['audio', '/state/clip.wav'],
      ['video', '/state/clip.webm'],
    ] as const) {
      const rendered = renderMarkdown(`![clip](${path})`)
      expect(rendered).toContain(`<${tag} `)
      expect(rendered).toContain(`<source data-oc-md-raw-src="${path}"`)
      expect(rendered).not.toContain(`<source src="${path}"`)
    }
  })
  test('file:// links and images render as links/media instead of raw text', () => {
    const rendered = renderMarkdown(
      'See [routes/acp.rs](file:///repo/crates/agena-api-server/src/routes/acp.rs) and [ChatPage.vue](file:///repo/packages/agena-web/src/pages/ChatPage.vue#L2966-L2969).',
    )
    expect(rendered).toContain(
      '<a href="file:///repo/crates/agena-api-server/src/routes/acp.rs" tabindex="0" target="_blank" rel="noreferrer noopener">routes/acp.rs</a>',
    )
    expect(rendered).toContain(
      '<a href="file:///repo/packages/agena-web/src/pages/ChatPage.vue#L2966-L2969" tabindex="0" target="_blank" rel="noreferrer noopener">ChatPage.vue</a>',
    )
    expect(rendered).not.toContain('[routes/acp.rs](file:///')

    const renderedImage = renderMarkdown('![diagram](file:///repo/docs/diagram.png)')
    expect(renderedImage).toContain('data-oc-md-raw-src="file:///repo/docs/diagram.png"')
    expect(renderedImage).not.toContain('![diagram](file:///')
  })
  test('reference-style file:// links resolve both directly and across inline-ui boundaries', () => {
    const doc = 'Read [acp][ref].\n\n[ref]: file:///repo/crates/agena-api-server/src/routes/acp.rs\n'
    expect(renderMarkdown(doc)).toContain('<a href="file:///repo/crates/agena-api-server/src/routes/acp.rs"')
    const refs = inlineMarkdownReferences(doc)
    expect(refs.REF?.href).toBe('file:///repo/crates/agena-api-server/src/routes/acp.rs')
    expect(renderMarkdown('Read [acp][ref].', undefined, refs)).toContain(
      '<a href="file:///repo/crates/agena-api-server/src/routes/acp.rs"',
    )
  })
  test('dangerous URL schemes and malformed file: links remain blocked', () => {
    for (const url of [
      'javascript:alert(1)',
      'vbscript:msgbox(1)',
      'data:text/html,<script>alert(1)</script>',
      'data:image/svg+xml;base64,PHN2Zz48L3N2Zz4=',
      'file:relative.txt',
      'file://',
    ]) {
      expect(validateMarkdownLink(url)).toBe(false)
      expect(renderMarkdown(`[x](${url})`)).not.toContain('<a ')
    }
    expect(validateMarkdownLink('file:///repo/src/main.rs')).toBe(true)
    expect(validateMarkdownLink('FILE:///repo/src/main.rs#L10-L20')).toBe(true)
    expect(validateMarkdownLink('data:image/png;base64,AAA=')).toBe(true)
  })
  test('file:// workspace links resolve paths, localhost hostnames, and line ranges', () => {
    expect(
      resolveWorkspaceFileLink('file:///repo/packages/agena-web/src/pages/ChatPage.vue#L2966-L2969', {
        workspaceRoot: '/repo',
      }),
    ).toEqual({
      path: '/repo/packages/agena-web/src/pages/ChatPage.vue',
      line: 2966,
    })
    expect(extractFileUriPath('file://localhost/tmp/my%20file.md#L10-L20')).toBe('/tmp/my file.md')
    expect(extractFileUriPath('file:///C:/repo/notes.md#L5')).toBe('C:/repo/notes.md')
  })
  test('file:// links with spaces or inner parentheses render as links outside code', () => {
    const rendered = renderMarkdown(
      'See [a.rs](file:///tmp/my dir/a.rs#L1) and [b.rs](file:///tmp/my (dir)/b.rs#L2 "Note") and `[c.rs](file:///tmp/my dir/c.rs)`.',
    )
    expect(rendered).toContain('<a href="file:///tmp/my%20dir/a.rs#L1"')
    expect(rendered).toContain('<a href="file:///tmp/my%20(dir)/b.rs#L2" title="Note"')
    expect(rendered).toContain('<code>[c.rs](file:///tmp/my dir/c.rs)</code>')
    expect(rendered).not.toContain('>[a.rs](file:///')

    const refDoc = 'Open [doc][ref].\n\n[ref]: file:///tmp/my dir/doc.md\n'
    expect(renderMarkdown(refDoc)).toContain('<a href="file:///tmp/my%20dir/doc.md"')
    expect(inlineMarkdownReferences(refDoc).REF?.href).toBe('file:///tmp/my%20dir/doc.md')
  })
  test('bare filenames are not turned into fake http:// links while explicit URLs still linkify', () => {
    const rendered = renderMarkdown(
      'Check stdio.rs, README.md, script.py, run.sh, lsp_config.rs and http://127.0.0.1:3210 or https://example.com/a(b).',
    )
    expect(rendered).not.toContain('href="http://stdio.rs"')
    expect(rendered).not.toContain('href="http://README.md"')
    expect(rendered).not.toContain('href="http://script.py"')
    expect(rendered).not.toContain('href="http://run.sh"')
    expect(rendered).toContain('<a href="http://127.0.0.1:3210"')
    expect(rendered).toContain('<a href="https://example.com/a(b)"')
  })
  test('CJK-friendly emphasis renders bold and italic next to CJK punctuation while keeping snake_case intact', () => {
    const cases: Array<[string, string]> = [
      ['**中文（括号）**测试', '<strong>中文（括号）</strong>测试'],
      ['**「引号」**测试', '<strong>「引号」</strong>测试'],
      ['**错误：**内容', '<strong>错误：</strong>内容'],
      ['这是**（括号）**和**「引号」**和**《书名》**测试', '这是<strong>（括号）</strong>和<strong>「引号」</strong>和<strong>《书名》</strong>测试'],
      ['**`foo`（说明）**测试', '<strong><code>foo</code>（说明）</strong>测试'],
      ['**说明：`foo`**测试', '<strong>说明：<code>foo</code></strong>测试'],
      ['**中文（括号）**API 和 API**（说明）**', '<strong>中文（括号）</strong>API 和 API<strong>（说明）</strong>'],
      ['**foo(bar)**测试', '<strong>foo(bar)</strong>测试'],
      ['*中文（斜体）*测试', '<em>中文（斜体）</em>测试'],
      ['***中文（加粗斜体）***测试', '<em><strong>中文（加粗斜体）</strong></em>测试'],
    ]
    for (const [input, expected] of cases) {
      const rendered = renderMarkdown(input)
      expect(rendered).toContain(expected)
      expect(rendered).not.toContain('**')
    }
    const snake = renderMarkdown('foo_bar_baz 和 _italic_ 和 __bold__')
    expect(snake).toContain('foo_bar_baz')
    expect(snake).toContain('<em>italic</em>')
    expect(snake).toContain('<strong>bold</strong>')
  })
  test('inline math pipes inside tables do not split cells and dollar env vars stay literal', () => {
    const table = renderMarkdown('| Expr | Value |\n| --- | --- |\n| $|x| + |y|$ | 1 |')
    expect(table).toContain('<annotation encoding="application/x-tex">|x| + |y|</annotation>')
    expect(table).toContain('<td>1</td>')

    const prose = renderMarkdown('路径$HOME/bin和$PATH/bin，价格 $100 到 $200，成本 $a 和 $b')
    expect(prose).not.toContain('class="katex"')
    expect(prose).toContain('$HOME/bin和$PATH/bin')

    const validMath = renderMarkdown('当$x=1$时，值为$y=2$。')
    expect(validMath).toContain('class="katex"')
    expect(validMath).toContain('<annotation encoding="application/x-tex">x=1</annotation>')
    expect(validMath).toContain('<annotation encoding="application/x-tex">y=2</annotation>')
  })
  test('GFM task lists and alerts render structured HTML', () => {
    const tasks = renderMarkdown('- [x] done\n- [ ] todo')
    expect(tasks).toContain('<ul class="oc-md-task-list">')
    expect(tasks).toContain('class="oc-md-task-checkbox" type="checkbox" disabled checked')
    expect(tasks).toContain('class="oc-md-task-checkbox" type="checkbox" disabled aria-label="Incomplete task"')
    expect(tasks).not.toContain('[x] done')

    const alert = renderMarkdown('> [!NOTE]\n> **提示：**支持告警块。')
    expect(alert).toContain('class="oc-md-alert oc-md-alert--note"')
    expect(alert).toContain('<p class="oc-md-alert__title" data-oc-alert-title="note">Note</p>')
    expect(alert).toContain('<strong>提示：</strong>支持告警块。')
  })
})
