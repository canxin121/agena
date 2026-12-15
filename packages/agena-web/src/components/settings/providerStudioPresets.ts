import { settingsText as st } from '@/i18n/settingsText'
import type { ProviderProtocolPaths } from './providerAuthStudio'

export type ProtocolPathKey = keyof ProviderProtocolPaths

export interface AdapterCatalogEntry {
  id: string
  label: string
  badge: string
  description: string
  protocolPathKey: ProtocolPathKey | null
  endpointSuffix: string
}

export interface ProviderQuickPreset {
  id: string
  label: string
  providerId: string
  baseUrl: string
  authMethod: string
  adapters: string[]
  protocolPaths?: Partial<ProviderProtocolPaths>
}

export const DEFAULT_PROTOCOL_PATHS: ProviderProtocolPaths = {
  openai: '/v1',
  anthropic: '/v1',
  gemini: '/v1beta',
}

const PREFERRED_ADAPTER_ORDER = [
  'openai_chat_completions',
  'openai_responses',
  'anthropic',
  'gemini',
  'gemini_interactions',
  'ollama',
  'amazon_bedrock',
  'google_vertex_ai',
  'gitlab',
  'sap_ai_core',
]

export function adapterDescriptor(adapterId: string): AdapterCatalogEntry {
  switch (adapterId) {
    case 'openai_chat_completions':
      return {
        id: adapterId,
        label: st('OpenAI Chat Completions'),
        badge: '/chat/completions',
        description: st('Standard OpenAI-compatible API used by most relays and third-party services.'),
        protocolPathKey: 'openai',
        endpointSuffix: '/chat/completions',
      }
    case 'openai_responses':
      return {
        id: adapterId,
        label: st('OpenAI Responses'),
        badge: '/responses',
        description: st('OpenAI Responses API for modern reasoning and tool workflows.'),
        protocolPathKey: 'openai',
        endpointSuffix: '/responses',
      }
    case 'anthropic':
      return {
        id: adapterId,
        label: st('Anthropic Messages'),
        badge: '/messages',
        description: st('Claude and Anthropic-compatible Messages API.'),
        protocolPathKey: 'anthropic',
        endpointSuffix: '/messages',
      }
    case 'gemini':
      return {
        id: adapterId,
        label: st('Google Gemini'),
        badge: 'generateContent',
        description: st('Google Gemini REST API.'),
        protocolPathKey: 'gemini',
        endpointSuffix: '/models',
      }
    case 'gemini_interactions':
      return {
        id: adapterId,
        label: st('Gemini Interactions'),
        badge: '/interactions',
        description: st('Google Gemini Interactions API.'),
        protocolPathKey: 'gemini',
        endpointSuffix: '/interactions',
      }
    case 'ollama':
      return {
        id: adapterId,
        label: st('Ollama'),
        badge: '/api/chat',
        description: st('Local or self-hosted Ollama server.'),
        protocolPathKey: null,
        endpointSuffix: '/api/chat',
      }
    case 'amazon_bedrock':
      return {
        id: adapterId,
        label: st('Amazon Bedrock'),
        badge: 'Converse',
        description: st('AWS Bedrock Converse runtime.'),
        protocolPathKey: null,
        endpointSuffix: '',
      }
    case 'google_vertex_ai':
      return {
        id: adapterId,
        label: st('Google Vertex AI'),
        badge: 'Vertex',
        description: st('Google Cloud Vertex AI endpoint.'),
        protocolPathKey: null,
        endpointSuffix: '',
      }
    case 'gitlab':
      return {
        id: adapterId,
        label: st('GitLab Duo'),
        badge: 'Gateway',
        description: st('GitLab Duo AI Gateway.'),
        protocolPathKey: null,
        endpointSuffix: '',
      }
    case 'sap_ai_core':
      return {
        id: adapterId,
        label: st('SAP AI Core'),
        badge: 'SAP',
        description: st('SAP AI Core orchestration.'),
        protocolPathKey: null,
        endpointSuffix: '',
      }
    default:
      return {
        id: adapterId,
        label: adapterId,
        badge: adapterId,
        description: '',
        protocolPathKey: null,
        endpointSuffix: '',
      }
  }
}

export function providerQuickPresets(): ProviderQuickPreset[] {
  return [
    {
      id: 'custom-openai',
      label: st('Custom API'),
      providerId: '',
      baseUrl: '',
      authMethod: 'core.api_key',
      adapters: ['openai_chat_completions'],
    },
    {
      id: 'openai',
      label: st('OpenAI'),
      providerId: 'openai',
      baseUrl: 'https://api.openai.com',
      authMethod: 'core.api_key',
      adapters: ['openai_responses', 'openai_chat_completions'],
    },
    {
      id: 'anthropic',
      label: st('Anthropic'),
      providerId: 'anthropic',
      baseUrl: 'https://api.anthropic.com',
      authMethod: 'core.api_key',
      adapters: ['anthropic'],
    },
    {
      id: 'gemini',
      label: st('Google Gemini'),
      providerId: 'gemini',
      baseUrl: 'https://generativelanguage.googleapis.com',
      authMethod: 'core.api_key',
      adapters: ['gemini'],
    },
    {
      id: 'openrouter',
      label: st('OpenRouter'),
      providerId: 'openrouter',
      baseUrl: 'https://openrouter.ai/api/v1',
      authMethod: 'core.api_key',
      adapters: ['openai_chat_completions'],
    },
    {
      id: 'deepseek',
      label: st('DeepSeek'),
      providerId: 'deepseek',
      baseUrl: 'https://api.deepseek.com',
      authMethod: 'core.api_key',
      adapters: ['openai_chat_completions'],
    },
    {
      id: 'ollama',
      label: st('Ollama'),
      providerId: 'ollama',
      baseUrl: 'http://127.0.0.1:11434',
      authMethod: 'core.none',
      adapters: ['ollama'],
    },
  ]
}

export function sortAdapterIds(ids: Iterable<string>): string[] {
  const rank = new Map(PREFERRED_ADAPTER_ORDER.map((id, index) => [id, index]))
  return [...new Set(ids)].sort((a, b) => {
    const ra = rank.get(a) ?? Number.MAX_SAFE_INTEGER
    const rb = rank.get(b) ?? Number.MAX_SAFE_INTEGER
    if (ra !== rb) return ra - rb
    return a.localeCompare(b)
  })
}

const COMPOUND_SECOND_LEVEL_TLDS = new Set(['co', 'com', 'net', 'org', 'gov', 'edu', 'ac'])

export function suggestProviderIdFromUrl(rawUrl: string): string {
  const trimmed = rawUrl.trim()
  if (!trimmed) return ''
  try {
    const parsed = new URL(trimmed)
    const host = parsed.hostname.toLowerCase()
    if (!host) return ''
    if (host === 'localhost' || host === '127.0.0.1' || host === '::1') {
      return parsed.port === '11434' ? 'ollama' : 'local-api'
    }
    const labels = host.split('.').filter(Boolean)
    const filtered = labels.filter((segment) => !['www', 'api', 'llm', 'ai', 'gateway', 'v1', 'v2'].includes(segment))
    let candidate = filtered[0] || labels[0] || ''
    if (filtered.length >= 3 && COMPOUND_SECOND_LEVEL_TLDS.has(filtered[filtered.length - 2])) {
      candidate = filtered[filtered.length - 3]
    } else if (filtered.length >= 2) {
      candidate = filtered[filtered.length - 2]
    }
    const slug = candidate.replace(/[^a-z0-9-]+/g, '-').replace(/^-+|-+$/g, '')
    if (!slug || slug === 'default_selection') return ''
    return slug
  } catch {
    return ''
  }
}

function joinProtocolPath(rootUrl: string, protocolPath: string, siblingPaths: string[] = []): string | null {
  const trimmed = rootUrl.trim()
  if (!trimmed) return null
  try {
    const url = new URL(trimmed)
    if (url.protocol !== 'http:' && url.protocol !== 'https:') return null
    url.hash = ''
    let basePath = url.pathname === '/' ? '' : url.pathname.replace(/\/+$/, '')
    const prefix = protocolPath.trim().replace(/^\/+|\/+$/g, '')
    if (prefix) {
      const suffix = `/${prefix}`
      if (!basePath.endsWith(suffix)) {
        const matchedSibling = siblingPaths
          .map((candidate) => candidate.trim().replace(/^\/+|\/+$/g, ''))
          .filter((candidate) => Boolean(candidate) && basePath.endsWith(`/${candidate}`))
          .sort((left, right) => right.length - left.length)[0]
        if (matchedSibling) {
          basePath = basePath.slice(0, basePath.length - `/${matchedSibling}`.length)
        }
        basePath = `${basePath}${suffix}`
      }
    }
    url.pathname = basePath || '/'
    return url.toString().replace(/\/$/, '')
  } catch {
    return null
  }
}

export function previewAdapterRequestUrl(
  baseUrl: string | null | undefined,
  protocolPaths: ProviderProtocolPaths,
  adapterId: string,
): string | null {
  const trimmed = String(baseUrl || '').trim()
  if (!trimmed) return null
  const entry = adapterDescriptor(adapterId)
  if (!entry.endpointSuffix) return null
  const prefix = entry.protocolPathKey ? protocolPaths[entry.protocolPathKey] || '' : ''
  const siblings = entry.protocolPathKey ? [protocolPaths.openai, protocolPaths.anthropic, protocolPaths.gemini] : []
  const routed = joinProtocolPath(trimmed, prefix, siblings)
  if (!routed) return null
  return `${routed}${entry.endpointSuffix}`
}
