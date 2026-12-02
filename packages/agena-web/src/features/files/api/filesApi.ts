import { apiJson, apiText } from '../../../lib/api'
import type { GitBlameResponse, GitDiffResponse } from '@/types/git'

export type FsListEntry = {
  name: string
  path: string
  isDirectory: boolean
  isFile: boolean
  isSymbolicLink: boolean
}

export type FsListResponse = {
  path: string
  entries: FsListEntry[]
  offset?: number
  limit?: number
  total?: number
  hasMore?: boolean
  nextOffset?: number
}

export type FsSearchResponse = {
  root: string
  count: number
  files: Array<{ name: string; path: string; relative_path?: string }>
  truncated: boolean
}

export type FsUploadResponse = { success: boolean; path: string; bytes: number }

export type FsReadChunkResponse = {
  path: string
  content: string
  offset: number
  limit: number
  loadedBytes: number
  totalBytes: number
  hasMore: boolean
  nextOffset?: number
}

export type FsContentSearchMatch = {
  line: number
  startColumn: number
  endColumn: number
  startOffset: number
  endOffset: number
  before: string
  matched: string
  matchedTruncated?: boolean
  matchedDigest?: string
  after: string
}

export type FsContentSearchFileResult = {
  path: string
  relativePath: string
  revision: string
  matchCount: number
  matches: FsContentSearchMatch[]
}

export type FsContentSearchResponse = {
  root: string
  query: string
  fileCount: number
  matchCount: number
  files: FsContentSearchFileResult[]
  truncated: boolean
}

export type FsContentReplaceResponse = {
  root: string
  fileCount: number
  replacementCount: number
  skipped: number
  truncated: boolean
  files: Array<{ path: string; relativePath: string; replacements: number }>
}

export async function listDirectory(input: {
  signal?: AbortSignal
  path: string
  respectGitignore: boolean
  offset: number
  limit: number
}): Promise<FsListResponse> {
  const { path, respectGitignore, offset, limit } = input
  return apiJson<FsListResponse>(
    `/api/v1/workbench/fs/list?path=${encodeURIComponent(path)}&respectGitignore=${respectGitignore ? 'true' : 'false'}&offset=${encodeURIComponent(String(offset))}&limit=${encodeURIComponent(String(limit))}`,
    { signal: input.signal },
  )
}

export async function searchFiles(input: {
  root: string
  query: string
  limit: number
  respectGitignore: boolean
}): Promise<FsSearchResponse> {
  const { root, query, limit, respectGitignore } = input
  return apiJson<FsSearchResponse>(
    `/api/v1/workbench/fs/search?root=${encodeURIComponent(root)}&q=${encodeURIComponent(query)}&limit=${encodeURIComponent(String(limit))}&respectGitignore=${respectGitignore ? 'true' : 'false'}`,
  )
}

export async function searchFileContent(input: {
  directory: string
  query: string
  paths?: string[]
  includeHidden: boolean
  respectGitignore: boolean
  isRegex: boolean
  caseSensitive: boolean
  wholeWord: boolean
  maxResults?: number
  maxMatchesPerFile?: number
  contextChars?: number
}): Promise<FsContentSearchResponse> {
  return apiJson<FsContentSearchResponse>(
    `/api/v1/workbench/fs/search-content?directory=${encodeURIComponent(input.directory)}`,
    {
      method: 'POST',
      headers: { 'content-type': 'application/json' },
      body: JSON.stringify({
        query: input.query,
        paths: input.paths,
        includeHidden: input.includeHidden,
        respectGitignore: input.respectGitignore,
        isRegex: input.isRegex,
        caseSensitive: input.caseSensitive,
        wholeWord: input.wholeWord,
        maxResults: input.maxResults,
        maxMatchesPerFile: input.maxMatchesPerFile,
        contextChars: input.contextChars,
      }),
    },
  )
}

export async function replaceFileContent(input: {
  directory: string
  replace: string
  query?: string
  includeHidden?: boolean
  respectGitignore?: boolean
  isRegex?: boolean
  caseSensitive?: boolean
  wholeWord?: boolean
  paths?: string[]
  expectedRevisions?: Record<string, string>
  match?: {
    path: string
    startOffset: number
    endOffset: number
    expected?: string
    expectedDigest?: string
    expectedRevision?: string
  }
}): Promise<FsContentReplaceResponse> {
  return apiJson<FsContentReplaceResponse>(
    `/api/v1/workbench/fs/replace-content?directory=${encodeURIComponent(input.directory)}`,
    {
      method: 'POST',
      headers: { 'content-type': 'application/json' },
      body: JSON.stringify({
        query: input.query,
        replace: input.replace,
        includeHidden: input.includeHidden,
        respectGitignore: input.respectGitignore,
        isRegex: input.isRegex,
        caseSensitive: input.caseSensitive,
        wholeWord: input.wholeWord,
        paths: input.paths,
        expectedRevisions: input.expectedRevisions,
        match: input.match,
      }),
    },
  )
}

export async function readFileText(input: { directory: string; path: string }): Promise<string> {
  return apiText(
    `/api/v1/workbench/fs/read?directory=${encodeURIComponent(input.directory)}&path=${encodeURIComponent(input.path)}`,
  )
}

export async function readFileChunk(input: {
  directory: string
  path: string
  offset?: number
  limit?: number
}): Promise<FsReadChunkResponse> {
  const params = [
    `directory=${encodeURIComponent(input.directory)}`,
    `path=${encodeURIComponent(input.path)}`,
    `offset=${encodeURIComponent(String(Math.max(0, Math.floor(input.offset ?? 0))))}`,
  ]
  if (typeof input.limit === 'number' && Number.isFinite(input.limit)) {
    params.push(`limit=${encodeURIComponent(String(Math.max(0, Math.floor(input.limit))))}`)
  }
  return apiJson<FsReadChunkResponse>(`/api/v1/workbench/fs/read-chunk?${params.join('&')}`, {
    signal: AbortSignal.timeout(30_000),
  })
}

export async function writeFile(input: {
  directory: string
  path: string
  content: string
}): Promise<{ success: boolean }> {
  return apiJson<{ success: boolean }>(`/api/v1/workbench/fs/write?directory=${encodeURIComponent(input.directory)}`, {
    method: 'POST',
    headers: { 'content-type': 'application/json' },
    body: JSON.stringify({ path: input.path, content: input.content }),
    signal: AbortSignal.timeout(60_000),
  })
}

export async function uploadFile(input: { directory: string; path: string; file: Blob }): Promise<FsUploadResponse> {
  return apiJson<FsUploadResponse>(
    `/api/v1/workbench/fs/upload?directory=${encodeURIComponent(input.directory)}&path=${encodeURIComponent(input.path)}&overwrite=true`,
    { method: 'POST', body: input.file },
  )
}

export async function makeDirectory(input: { directory: string; path: string }): Promise<{ success: boolean }> {
  return apiJson<{ success: boolean }>(`/api/v1/workbench/fs/mkdir?directory=${encodeURIComponent(input.directory)}`, {
    method: 'POST',
    headers: { 'content-type': 'application/json' },
    body: JSON.stringify({ path: input.path }),
  })
}

export async function renamePath(input: {
  directory: string
  oldPath: string
  newPath: string
}): Promise<{ success: boolean }> {
  return apiJson<{ success: boolean }>(`/api/v1/workbench/fs/rename?directory=${encodeURIComponent(input.directory)}`, {
    method: 'POST',
    headers: { 'content-type': 'application/json' },
    body: JSON.stringify({ oldPath: input.oldPath, newPath: input.newPath }),
  })
}

export async function deletePath(input: { directory: string; path: string }): Promise<{ success: boolean }> {
  return apiJson<{ success: boolean }>(`/api/v1/workbench/fs/delete?directory=${encodeURIComponent(input.directory)}`, {
    method: 'POST',
    headers: { 'content-type': 'application/json' },
    body: JSON.stringify({ path: input.path }),
  })
}

export async function getGitBlame(input: { directory: string; path: string }): Promise<GitBlameResponse> {
  return apiJson<GitBlameResponse>(
    `/api/v1/workbench/git/blame?directory=${encodeURIComponent(input.directory)}&path=${encodeURIComponent(input.path)}`,
  )
}

export async function getGitDiff(input: {
  directory: string
  path: string
  staged: boolean
  contextLines?: number
  includeMeta?: boolean
}): Promise<GitDiffResponse> {
  const contextLines = input.contextLines ?? 3
  const includeMeta = input.includeMeta ? '&includeMeta=true' : ''
  return apiJson<GitDiffResponse>(
    `/api/v1/workbench/git/diff?directory=${encodeURIComponent(input.directory)}&path=${encodeURIComponent(input.path)}&staged=${input.staged ? 'true' : 'false'}&contextLines=${encodeURIComponent(String(contextLines))}${includeMeta}`,
  )
}

export async function applyGitPatch(input: {
  directory: string
  patch: string
  mode: 'stage' | 'unstage' | 'discard'
}): Promise<{ success: boolean }> {
  return apiJson<{ success: boolean }>(`/api/v1/workbench/git/patch?directory=${encodeURIComponent(input.directory)}`, {
    method: 'POST',
    headers: { 'content-type': 'application/json' },
    body: JSON.stringify({ patch: input.patch, mode: input.mode }),
  })
}
