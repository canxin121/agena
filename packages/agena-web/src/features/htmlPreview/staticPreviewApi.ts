import { apiJson } from '@/lib/api'

export type StaticHtmlPreviewMode = 'static-path'

export type StaticHtmlPreviewLease = {
  url: string
  baseUrl: string
  token: string
  expiresAt: number
  mode: StaticHtmlPreviewMode
}

export type CreateStaticHtmlPreviewInput = {
  rootDir: string
  entryPath: string
  workbenchOrigin?: string
}

export type RenewStaticHtmlPreviewResponse = {
  expiresAt: number
}

export type ReleaseStaticHtmlPreviewResponse = {
  ok: boolean
}

export async function createStaticHtmlPreview(
  input: CreateStaticHtmlPreviewInput,
  signal?: AbortSignal,
): Promise<StaticHtmlPreviewLease> {
  const rootDir = String(input.rootDir || '').trim()
  const entryPath = String(input.entryPath || '').trim()
  if (!rootDir || !entryPath) {
    throw new Error('Static HTML preview requires rootDir and entryPath.')
  }
  const workbenchOrigin = (
    input.workbenchOrigin || (typeof window !== 'undefined' ? window.location.origin : '')
  ).trim()

  return await apiJson<StaticHtmlPreviewLease>('/api/v1/workbench/preview/static/access', {
    method: 'POST',
    headers: { 'content-type': 'application/json' },
    body: JSON.stringify({
      rootDir,
      entryPath,
      workbenchOrigin,
    }),
    signal,
  })
}

export async function renewStaticHtmlPreview(
  token: string,
  signal?: AbortSignal,
): Promise<RenewStaticHtmlPreviewResponse> {
  const cleaned = String(token || '').trim()
  if (!cleaned) {
    throw new Error('Static HTML preview token is required.')
  }
  return await apiJson<RenewStaticHtmlPreviewResponse>(
    `/api/v1/workbench/preview/static/${encodeURIComponent(cleaned)}/renew`,
    {
      method: 'POST',
      signal,
    },
  )
}

export async function releaseStaticHtmlPreview(
  token: string,
  signal?: AbortSignal,
): Promise<ReleaseStaticHtmlPreviewResponse> {
  const cleaned = String(token || '').trim()
  if (!cleaned) return { ok: true }
  return await apiJson<ReleaseStaticHtmlPreviewResponse>(
    `/api/v1/workbench/preview/static/${encodeURIComponent(cleaned)}`,
    {
      method: 'DELETE',
      signal,
    },
  )
}
