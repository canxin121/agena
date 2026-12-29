import { describe, expect, test } from 'bun:test'
import { MarkdownStreamRenderer, renderMarkdown, stripMarkdownToText } from '@/lib/markdown'
import { repairNestedCodeFences } from '@/lib/markdownPlugins'
import { splitHtmlPreviewSegments } from '@/components/markdown/htmlInlinePreview'
import { splitInlineReferences } from '@/features/inlineUi/references'

const SESSION_4541904972677147_SAMPLE = [
  '可以直接把下面这段提示词发给下一个接手的 AI：',
  '',
  '```markdown',
  '请接手 `/home/canxin/Git/sim_research`（`main` 分支，最新已推送 commit `aad8a1c`，工作区干净）的后续仿真一致性提升与维护工作。',
  '',
  '### 一、当前状态（`main @ aad8a1c`，已推送 `origin/main`）',
  '- `aad8a1c` `docs`: 同步更新 `README.md` 与 `docs/conformance.md`。',
  '',
  '### 二、环境与红线约束',
  '- **快速构建 release `conformance_sweeper`**：',
  '  ```bash',
  '  RUSTC_WRAPPER="" CARGO_PROFILE_RELEASE_LTO=false cargo build --release',
  '  ```',
  '- **单文件快速复现**：',
  '  ```bash',
  '  FAYA_CONFORMANCE_ROOT=third_party/conformance target/release/examples/conformance_sweeper \\',
  '    --root third_party/conformance --file <suite相对路径>',
  '  ```',
  '- **全量扫测**：',
  '  ```bash',
  '  for s in sv-tests-full ghdl nvc iverilog verilator; do',
  '    echo "$s"',
  '  done',
  '  ```',
  '- **严禁削弱断言、严禁硬编码测试文件名、严禁添加不公平 exclusion**。',
  '',
  '### 三、已知历史遗留与建议下一步',
  '1. **单测清理**：',
  '   - `faya-vhdl --lib`：213/213 全过。',
  '```',
].join('\n')

describe('repairNestedCodeFences', () => {
  test('repairs nested 3-backtick bash fences inside a 3-backtick markdown block (session 4541904972677147)', () => {
    const repaired = repairNestedCodeFences(SESSION_4541904972677147_SAMPLE)
    expect(repaired.split('\n')[2]).toBe('````markdown')
    expect(repaired.split('\n').at(-1)).toBe('````')
    // Idempotent once upgraded.
    expect(repairNestedCodeFences(repaired)).toBe(repaired)

    const html = renderMarkdown(SESSION_4541904972677147_SAMPLE)
    const codeBlocks = html.match(/data-oc-codeblock="1"/g) || []
    expect(codeBlocks.length).toBe(1)
    expect(html).toContain('data-oc-lang="markdown"')
    expect(html).not.toContain('data-oc-lang="bash"')
    expect(html).not.toContain('data-oc-lang="text"')
    expect(html).not.toContain('<h3')
    expect(html).toContain('单文件快速复现')
    expect(html).toContain('已知历史遗留与建议下一步')

    // stripMarkdownToText drops the single fenced block and keeps only the intro sentence.
    expect(stripMarkdownToText(SESSION_4541904972677147_SAMPLE)).toBe(
      '可以直接把下面这段提示词发给下一个接手的 AI：',
    )
  })

  test('preserves trailing prose and subsequent code blocks after a repaired nested markdown block', () => {
    const src = [
      '```markdown',
      'Example:',
      '```bash',
      'echo hello',
      '```',
      'Done.',
      '```',
      '',
      'Trailing paragraph.',
      '',
      '```python',
      'print(42)',
      '```',
    ].join('\n')

    const html = renderMarkdown(src)
    const codeBlocks = html.match(/data-oc-codeblock="1"/g) || []
    expect(codeBlocks.length).toBe(2)
    expect(html).toContain('data-oc-lang="markdown"')
    expect(html).toContain('data-oc-lang="python"')
    expect(html).toContain('<p>Trailing paragraph.</p>')
  })

  test('keeps outer markdown block intact during incremental streaming before final closing fence arrives', () => {
    const renderer = new MarkdownStreamRenderer()
    const lines = SESSION_4541904972677147_SAMPLE.split('\n')

    // Mid-stream right after the first inner ```bash ... ``` closes, before final ``` arrives.
    const partial = lines.slice(0, 15).join('\n')
    const partialHtml = renderer.render(partial).join('')
    expect((partialHtml.match(/data-oc-codeblock="1"/g) || []).length).toBe(1)
    expect(partialHtml).toContain('data-oc-lang="markdown"')
    expect(partialHtml).not.toContain('data-oc-lang="bash"')

    // Full message arrives with the final closing ```.
    const fullHtml = renderer.render(SESSION_4541904972677147_SAMPLE).join('')
    expect((fullHtml.match(/data-oc-codeblock="1"/g) || []).length).toBe(1)
    expect(fullHtml).toContain('data-oc-lang="markdown"')
    expect(fullHtml).not.toContain('data-oc-lang="text"')
    expect(fullHtml).not.toContain('<h3')
  })

  test('prevents nested html and inline-ui fences inside ```markdown from being extracted as previews', () => {
    const htmlNested = [
      '```markdown',
      'Demo:',
      '```html',
      '<div>Hello</div>',
      '```',
      'End.',
      '```',
    ].join('\n')
    const htmlSegs = splitHtmlPreviewSegments(htmlNested, false)
    expect(htmlSegs.length).toBe(1)
    expect(htmlSegs[0]!.kind).toBe('markdown')

    const uiNested = [
      '```markdown',
      'Demo:',
      '```inline-ui',
      'ui_1_0123456789abcdef0123456789abcdef',
      '```',
      'End.',
      '```',
    ].join('\n')
    const uiSegs = splitInlineReferences(uiNested, false)
    expect(uiSegs.length).toBe(1)
    expect(uiSegs[0]!.kind).toBe('markdown')
  })

  test('leaves valid 4-backtick fences, consecutive code blocks, and non-container code blocks untouched', () => {
    const fourBackticks = ['````markdown', '```bash', 'echo hi', '```', '````'].join('\n')
    expect(repairNestedCodeFences(fourBackticks)).toBe(fourBackticks)

    const consecutive = ['```markdown', '# Title', '```', '', '```bash', 'echo hi', '```'].join('\n')
    expect(repairNestedCodeFences(consecutive)).toBe(consecutive)

    const tsWithStrayFence = [
      '```ts',
      'const s = `',
      '```bash',
      '`',
      '```',
      '',
      'Normal paragraph.',
    ].join('\n')
    expect(repairNestedCodeFences(tsWithStrayFence)).toBe(tsWithStrayFence)
    const tsHtml = renderMarkdown(tsWithStrayFence)
    expect(tsHtml).toContain('<p>Normal paragraph.</p>')

    const unclosedStrayInCompletedMarkdown = [
      '```markdown',
      'Example opener:',
      '```bash',
      '```',
      '',
      'Normal paragraph after.',
    ].join('\n')
    expect(repairNestedCodeFences(unclosedStrayInCompletedMarkdown)).toBe(unclosedStrayInCompletedMarkdown)
    expect(renderMarkdown(unclosedStrayInCompletedMarkdown)).toContain('<p>Normal paragraph after.</p>')
  })

  test('handles bare outer fences safely and supports tilde and blockquoted nested fences', () => {
    const bareNested = ['```', 'Prompt:', '```bash', 'ls -la', '```', 'End.', '```'].join('\n')
    const bareRepaired = repairNestedCodeFences(bareNested)
    expect(bareRepaired.startsWith('````\n')).toBe(true)
    expect(bareRepaired.endsWith('\n````')).toBe(true)

    // Guard: bare outer block with a stray ```bash followed by a separate balanced bare block.
    const bareBalancedSeparate = [
      '```',
      '```bash',
      '```',
      '',
      'Prose',
      '',
      '```',
      'second block',
      '```',
    ].join('\n')
    expect(repairNestedCodeFences(bareBalancedSeparate)).toBe(bareBalancedSeparate)

    const tildeNested = ['~~~markdown', '~~~bash', 'echo hi', '~~~', '~~~'].join('\n')
    expect(repairNestedCodeFences(tildeNested)).toBe(
      ['~~~~markdown', '~~~bash', 'echo hi', '~~~', '~~~~'].join('\n'),
    )

    const quotedNested = ['> ```markdown', '> ```bash', '> echo hi', '> ```', '> ```'].join('\n')
    expect(repairNestedCodeFences(quotedNested)).toBe(
      ['> ````markdown', '> ```bash', '> echo hi', '> ```', '> ````'].join('\n'),
    )
  })
})
