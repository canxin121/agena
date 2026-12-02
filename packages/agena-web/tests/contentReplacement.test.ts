import { expect, test } from 'bun:test'
import { contentReplacementTargets } from '../src/features/files/contentReplacement'

const first = { path: '/workspace/visible-one.txt', revision: 'a'.repeat(64) }
const second = { path: '/workspace/visible-two.txt', revision: 'b'.repeat(64) }

test('replacement targets carry exactly the shown paths and their matching revisions', () => {
  expect(contentReplacementTargets([first, second])).toEqual({
    paths: [first.path, second.path],
    expectedRevisions: { [first.path]: first.revision, [second.path]: second.revision },
  })
})

test('an empty or invalid search subset cannot fall back to broad replacement', () => {
  expect(contentReplacementTargets([])).toBeNull()
  expect(contentReplacementTargets([first, { ...second, path: '' }])).toBeNull()
  expect(contentReplacementTargets([first, { ...second, revision: 'missing' }])).toBeNull()
  expect(contentReplacementTargets([first, first])).toBeNull()
})
