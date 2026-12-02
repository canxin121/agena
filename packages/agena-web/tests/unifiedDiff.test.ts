import { describe, expect, test } from 'bun:test'
import {
  buildUnifiedDiffModel,
  buildUnifiedMonacoDiffModel,
  resolveInitialTopLineFromParsedDiff,
  resolveInitialTopLineFromTextPair,
  resolveInitialTopLineFromUnifiedDiff,
} from '../src/features/git/diff/unifiedDiff'
import type { GitDiffMeta } from '../src/types/git'

const singleFileDiff = [
  'diff --git a/src/app.ts b/src/app.ts',
  'index 1111111..2222222 100644',
  '--- a/src/app.ts',
  '+++ b/src/app.ts',
  '@@ -1,4 +1,5 @@',
  ' export function greet(name: string) {',
  '-  return `hello ${name}`',
  '+  const greeting = `hello ${name}`',
  '+  return greeting',
  ' }',
  '',
].join('\n')

const twoHunkDiff = [
  '--- a/src/two.ts',
  '+++ b/src/two.ts',
  '@@ -1,2 +1,2 @@',
  '-alpha',
  '+ALPHA',
  ' beta',
  '@@ -10,2 +10,2 @@',
  '-gamma',
  '+GAMMA',
  ' delta',
  '',
].join('\n')

describe('unified diff parsing', () => {
  test('parses file header, hunk metadata, and summary from a patch', () => {
    const parsed = buildUnifiedDiffModel(singleFileDiff)

    expect(parsed.fileHeader).toEqual([
      'diff --git a/src/app.ts b/src/app.ts',
      'index 1111111..2222222 100644',
      '--- a/src/app.ts',
      '+++ b/src/app.ts',
    ])
    expect(parsed.hasPatchHeader).toBe(true)
    expect(parsed.summary).toEqual({ files: 1, hunks: 1, changedLines: 3 })
    expect(parsed.hunks).toHaveLength(1)
    expect(parsed.hunks[0]).toMatchObject({
      id: '1',
      header: '@@ -1,4 +1,5 @@',
      range: '-1,4 +1,5',
      oldStart: 1,
      oldCount: 4,
      newStart: 1,
      newCount: 5,
      additions: 2,
      deletions: 1,
      anchorLine: 2,
      patchReady: true,
    })
    expect(parsed.hunks[0]!.patch.startsWith('diff --git a/src/app.ts b/src/app.ts\n')).toBe(true)
  })

  test('keeps multiple hunks independent', () => {
    const parsed = buildUnifiedDiffModel(twoHunkDiff)

    expect(
      parsed.hunks.map((hunk) => [hunk.id, hunk.range, hunk.oldStart, hunk.newStart, hunk.additions, hunk.deletions]),
    ).toEqual([
      ['1', '-1,2 +1,2', 1, 1, 1, 1],
      ['2', '-10,2 +10,2', 10, 10, 1, 1],
    ])
    expect(parsed.summary).toEqual({ files: 1, hunks: 2, changedLines: 4 })
  })

  test('normalizes CRLF patch input', () => {
    const parsed = buildUnifiedDiffModel(singleFileDiff.replace(/\n/g, '\r\n'))

    expect(parsed.hunks).toHaveLength(1)
    expect(parsed.hunks[0]!.additions).toBe(2)
    expect(parsed.hunks[0]!.lines.some((line) => line.includes('\r'))).toBe(false)
  })

  test('honors precomputed hunk metadata', () => {
    const meta: GitDiffMeta = {
      fileHeader: ['--- a/docs/notes.md', '+++ b/docs/notes.md'],
      hasPatchHeader: true,
      hunks: [
        {
          id: '1',
          header: '@@ -1,1 +1,2 @@',
          range: '-1,1 +1,2',
          oldStart: 1,
          oldCount: 1,
          newStart: 1,
          newCount: 2,
          additions: 1,
          deletions: 0,
          anchorLine: 2,
          lines: [' keep', '+added'],
          patch: '--- a/docs/notes.md\n+++ b/docs/notes.md\n@@ -1,1 +1,2 @@\n keep\n+added\n',
          patchReady: true,
        },
      ],
      summary: { files: 1, hunks: 1, changedLines: 1 },
    }

    const parsed = buildUnifiedDiffModel('', meta)

    expect(parsed.summary).toEqual({ files: 1, hunks: 1, changedLines: 1 })
    expect(parsed.hunks[0]).toMatchObject({ anchorLine: 2, patchReady: true })
    expect(parsed.hunks[0]!.patch).toBe(meta.hunks[0]!.patch)
    expect(buildUnifiedMonacoDiffModel('', meta).path).toBe('docs/notes.md')
  })
})

describe('Monaco diff models', () => {
  test('rebuilds original and modified text from a patch', () => {
    const model = buildUnifiedMonacoDiffModel(singleFileDiff)

    expect(model.modelId).toBe('diff:src/app.ts')
    expect(model.path).toBe('src/app.ts')
    expect(model.original.split('\n')).toEqual([
      '@@ -1,4 +1,5 @@',
      'export function greet(name: string) {',
      '  return `hello ${name}`',
      '}',
    ])
    expect(model.modified.split('\n')).toEqual([
      '@@ -1,4 +1,5 @@',
      'export function greet(name: string) {',
      '  const greeting = `hello ${name}`',
      '  return greeting',
      '}',
    ])
    expect(model.hasChanges).toBe(true)
    expect(model.initialTopLine).toBe(2)
    expect(model.originalLineNumbers).toEqual([null, 1, 2, 3])
    expect(model.modifiedLineNumbers).toEqual([null, 1, 2, 3, 4])
  })

  test('combines every file of a multi-file patch', () => {
    const multi = [
      singleFileDiff,
      'diff --git a/src/other.ts b/src/other.ts',
      '--- a/src/other.ts',
      '+++ b/src/other.ts',
      '@@ -1,1 +1,1 @@',
      '-old',
      '+new',
      '',
    ].join('\n')

    const model = buildUnifiedMonacoDiffModel(multi)

    expect(model.original).toContain('diff --git a/src/app.ts b/src/app.ts')
    expect(model.original).toContain('diff --git a/src/other.ts b/src/other.ts')
    expect(model.modified.split('\n')).toContain('new')
  })

  test('preserves header-like source lines and keeps following lines aligned', () => {
    const fileDiff = [
      'diff --git a/patch.txt b/patch.txt',
      '--- a/patch.txt',
      '+++ b/patch.txt',
      '@@ -10,3 +20,3 @@',
      '---',
      '--- old',
      '+++',
      '+++ new',
      ' context',
      '',
    ].join('\n')
    const parsed = buildUnifiedDiffModel(fileDiff)
    expect(parsed.hunks[0]).toMatchObject({
      additions: 2,
      deletions: 2,
      lines: ['---', '--- old', '+++', '+++ new', ' context'],
    })
    const meta: GitDiffMeta = {
      ...parsed,
      hunks: parsed.hunks.map((hunk) => ({ ...hunk, additions: 0, deletions: 0 })),
      summary: { files: 1, hunks: 1, changedLines: 0 },
    }
    expect(buildUnifiedDiffModel(fileDiff, meta).summary.changedLines).toBe(4)

    const model = buildUnifiedMonacoDiffModel(fileDiff, meta)
    expect(model.original.split('\n').slice(1)).toEqual(['--', '-- old', 'context'])
    expect(model.modified.split('\n').slice(1)).toEqual(['++', '++ new', 'context'])
    expect(model.originalLineNumbers).toEqual([null, 10, 11, 12])
    expect(model.modifiedLineNumbers).toEqual([null, 20, 21, 22])

    const multi = buildUnifiedMonacoDiffModel(fileDiff + singleFileDiff)
    expect(multi.original).toContain('--\n-- old\ncontext\ndiff --git a/src/app.ts')
    expect(multi.modified).toContain('++\n++ new\ncontext\ndiff --git a/src/app.ts')
  })
})

describe('initial line resolution', () => {
  test('uses the first parsed hunk anchor', () => {
    const parsed = buildUnifiedDiffModel(singleFileDiff)

    expect(resolveInitialTopLineFromParsedDiff(parsed)).toBe(2)
    expect(resolveInitialTopLineFromUnifiedDiff(singleFileDiff)).toBe(2)
  })

  test('returns null when nothing changed', () => {
    expect(resolveInitialTopLineFromParsedDiff(null)).toBeNull()
    expect(resolveInitialTopLineFromParsedDiff(buildUnifiedDiffModel(''))).toBeNull()
    expect(resolveInitialTopLineFromTextPair('same', 'same')).toBeNull()
    expect(resolveInitialTopLineFromTextPair('a\nb', 'a\nc')).toBe(2)
  })
})
